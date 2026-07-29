// Live session state: workspaces, tabs, typed panes, and per-tab layouts —
// fetched as one snapshot from the bridge (which owns the model) and kept
// fresh by a debounced refetch on every `state_changed` event from the forge
// event socket (/api/ws; auto-reconnecting, works through Cloudflare tunnels).

import { createStore, reconcile } from 'solid-js/store';
import type { ForgeSocket } from '@forge/client';

import {
  api,
  closePane,
  closeTab,
  closeWorkspace,
  createTab,
  createWorkspace,
  fetchState,
  forceUnauthorized,
  health,
  movePane,
  openPane,
  renamePane,
  renameTab,
  renameWorkspace,
  setPaneUrl,
  setSplitRatio,
  tokenExpired,
} from '../api/client';
import type {
  AgentState,
  LayoutNode,
  Pane,
  PaneKind,
  SplitDir,
  SplitPosition,
  Tab,
  Workspace,
} from '../api/types';
import { layoutLeaves, withRatio } from './layout';
import { taskman } from './taskman';
import { testsStore } from './tests';

export interface SessionState {
  connected: boolean;
  loading: boolean;
  error: string | null;
  workspaces: Workspace[];
  tabs: Tab[];
  panes: Pane[];
  layouts: Record<string, LayoutNode>;
  activeWorkspaceId: string | null;
  activeTabId: string | null;
  // The pane the user last clicked/focused (paste target + focus ring).
  activePaneId: string | null;
  highlightPaneId: string | null;
  // External url an agent asked to open when window.open was popup-blocked;
  // rendered as a clickable banner (a real click is never blocked).
  externalUrl: string | null;
  // Live agent state per agent pane, fed by `agent_state` events and seeded
  // from the snapshot (late joiners converge on refetch).
  agentStates: Record<string, AgentState>;
  // How each agent pane is being shown. Client-side only, and absent means
  // 'chat' — the transcript reads better than the raw TUI, especially on a
  // phone, and the terminal is one toggle away.
  agentViews: Record<string, 'chat' | 'terminal'>;
  features: { desktop: boolean; preview: boolean };
  // Whether the bridge enforces agent API grant scopes (false in open mode).
  apiGrantsEnforced: boolean;
  previewDefaultUrl: string;
  // Public Cloudflare tunnel URL from /api/health ('' → no tunnel).
  tunnelUrl: string;
}

// Badge label + @forge/ui tone for an agent state.
export type BadgeTone = 'neutral' | 'success' | 'warning' | 'danger' | 'info' | 'accent';
export function agentBadge(state: AgentState): { label: string; tone: BadgeTone } {
  switch (state) {
    case 'idle':
      return { label: 'idle', tone: 'success' };
    case 'working':
      return { label: 'working', tone: 'info' };
    case 'blocked':
      return { label: 'blocked', tone: 'warning' };
    case 'waiting_subagents':
      return { label: 'subagents', tone: 'neutral' };
    case 'error':
      return { label: 'error', tone: 'danger' };
    case 'auth':
      return { label: 'login required', tone: 'danger' };
  }
}

// Display title for a pane: its server title, else the tail of its id.
export function paneTitle(state: SessionState, paneId: string): string {
  const p = state.panes.find((pp) => pp.id === paneId);
  return p?.title || paneId;
}

export function paneById(state: SessionState, paneId: string | null): Pane | undefined {
  return paneId ? state.panes.find((p) => p.id === paneId) : undefined;
}

// The active tab's panes in layout order.
export function tabPanes(state: SessionState, tabId: string | null): Pane[] {
  if (!tabId) return [];
  return layoutLeaves(state.layouts[tabId])
    .map((id) => state.panes.find((p) => p.id === id))
    .filter((p): p is Pane => !!p);
}

// The pane treated as "current" (mobile single-pane view + split target): the
// user's selection if it's still in the active tab, else the server's focus
// hint, else the first pane.
export function displayPaneId(state: SessionState): string | null {
  const tabId = state.activeTabId;
  if (!tabId) return null;
  const leaves = layoutLeaves(state.layouts[tabId]);
  if (state.activePaneId && leaves.includes(state.activePaneId)) return state.activePaneId;
  const hint = state.tabs.find((t) => t.id === tabId)?.focused_pane_id;
  if (hint && leaves.includes(hint)) return hint;
  return leaves[0] ?? null;
}

export function createSessionStore() {
  const [state, setState] = createStore<SessionState>({
    connected: false,
    loading: false,
    error: null,
    workspaces: [],
    tabs: [],
    panes: [],
    layouts: {},
    activeWorkspaceId: null,
    activeTabId: null,
    activePaneId: null,
    highlightPaneId: null,
    externalUrl: null,
    agentStates: {},
    agentViews: {},
    features: { desktop: false, preview: false },
    // Assume enforced until the bridge says otherwise — the warning must not
    // flash on every load.
    apiGrantsEnforced: true,
    previewDefaultUrl: '',
    tunnelUrl: '',
  });

  let socket: ForgeSocket | null = null;
  let refreshTimer: number | undefined;
  let inFlight = false;
  let pending = false;
  // Remember each workspace's last-selected tab across workspace switches.
  const lastTabByWorkspace: Record<string, string> = {};

  function firstTabId(workspaceId: string | null): string | null {
    if (!workspaceId) return null;
    const remembered = lastTabByWorkspace[workspaceId];
    if (remembered && state.tabs.some((t) => t.id === remembered)) return remembered;
    return state.tabs.find((t) => t.workspace_id === workspaceId)?.id ?? null;
  }

  async function doRefresh() {
    if (inFlight) {
      pending = true;
      return;
    }
    inFlight = true;
    try {
      const snap = await fetchState();
      // Seed agent states from the snapshot so late joiners/reconnects
      // converge even when they missed the live events.
      const agentStates: Record<string, AgentState> = {};
      for (const p of snap.panes) {
        if (p.agent && p.agent_state) agentStates[p.id] = p.agent_state;
      }
      // Reconcile instead of replacing wholesale. This runs on every
      // background `state_changed` event, and a plain setState hands out fresh
      // proxies even for a byte-identical payload — every memo derived from
      // the snapshot (e.g. WorkspaceSettings' `workspaces.find(...)`) would
      // then re-notify on each refresh and re-run effects that reset open
      // editors. Keyed by `id`, which layout split nodes carry too, so
      // unchanged entities keep their identity and changed ones are patched
      // in place (no pane/tab remounts, stable split ids for divider drags).
      setState('workspaces', reconcile(snap.workspaces, { key: 'id' }));
      setState('tabs', reconcile(snap.tabs, { key: 'id' }));
      setState('panes', reconcile(snap.panes, { key: 'id' }));
      setState('layouts', reconcile(snap.layouts, { key: 'id' }));
      setState('agentStates', reconcile(agentStates, { key: 'id' }));
      setState('error', null);

      // Keep the selection valid; default to the first workspace/tab.
      let wsId = state.activeWorkspaceId;
      if (!wsId || !snap.workspaces.some((w) => w.id === wsId)) {
        wsId = snap.workspaces[0]?.id ?? null;
        setState('activeWorkspaceId', wsId);
        setState('activeTabId', firstTabId(wsId));
      } else {
        const tab = snap.tabs.find((t) => t.id === state.activeTabId);
        if (!tab || tab.workspace_id !== wsId) setState('activeTabId', firstTabId(wsId));
      }
      // A vanished pane selection falls back via displayPaneId(); just clear it.
      if (state.activePaneId && !snap.panes.some((p) => p.id === state.activePaneId)) {
        setState('activePaneId', null);
      }
    } catch (err) {
      setState('error', err instanceof Error ? err.message : String(err));
    } finally {
      inFlight = false;
      if (pending) {
        pending = false;
        void doRefresh();
      }
    }
  }

  async function refresh() {
    setState('loading', true);
    // Health too: a quick tunnel's URL is written a few seconds after start,
    // so the Refresh button picks it up if login beat cloudflared to it.
    void loadHealth();
    await doRefresh();
    setState('loading', false);
  }

  function scheduleRefresh() {
    if (refreshTimer != null) return;
    refreshTimer = window.setTimeout(() => {
      refreshTimer = undefined;
      void doRefresh();
    }, 500);
  }

  // Agent-driven reveals: the bridge already created/reused the pane (every
  // browser gets this broadcast — creating panes here would duplicate them);
  // we just select what it names.
  function revealFromHint(data: unknown) {
    const ev = (data ?? {}) as Record<string, unknown>;
    const wsId = typeof ev.workspace_id === 'string' ? ev.workspace_id : '';
    const tabId = typeof ev.tab_id === 'string' ? ev.tab_id : '';
    const paneId = typeof ev.pane_id === 'string' ? ev.pane_id : '';
    void doRefresh().then(() => {
      if (wsId && state.workspaces.some((w) => w.id === wsId)) {
        setState('activeWorkspaceId', wsId);
      }
      if (tabId && state.tabs.some((t) => t.id === tabId)) selectTab(tabId);
      if (paneId && state.panes.some((p) => p.id === paneId)) {
        setState('activePaneId', paneId);
        setState('highlightPaneId', paneId);
      }
    });
  }

  function setActivePane(paneId: string | null) {
    setState('activePaneId', paneId);
  }

  function setAgentView(paneId: string, view: 'chat' | 'terminal') {
    setState('agentViews', paneId, view);
  }

  function clearError() {
    setState('error', null);
  }

  // For failures that happen outside guard()ed mutations (e.g. image paste).
  function reportError(message: string) {
    setState('error', message);
  }

  function dismissExternalUrl() {
    setState('externalUrl', null);
  }

  // --- selection ----------------------------------------------------------

  function selectWorkspace(workspaceId: string) {
    setState('activeWorkspaceId', workspaceId);
    setState('highlightPaneId', null);
    setState('activePaneId', null);
    setState('activeTabId', firstTabId(workspaceId));
  }

  function selectTab(tabId: string) {
    setState('activeTabId', tabId);
    setState('highlightPaneId', null);
    setState('activePaneId', null);
    const tab = state.tabs.find((t) => t.id === tabId);
    if (tab) lastTabByWorkspace[tab.workspace_id] = tabId;
  }

  // --- mutations ----------------------------------------------------------

  async function guard<T>(fn: () => Promise<T>): Promise<T | undefined> {
    try {
      return await fn();
    } catch (err) {
      setState('error', err instanceof Error ? err.message : String(err));
      return undefined;
    }
  }

  async function addWorkspace(opts?: { name?: string }) {
    const wsId = await guard(() => createWorkspace(opts?.name));
    await doRefresh();
    if (wsId) selectWorkspace(wsId);
  }

  async function addTab() {
    const wsId = state.activeWorkspaceId;
    if (!wsId) return;
    const tabId = await guard(() => createTab(wsId));
    await doRefresh();
    if (tabId) selectTab(tabId);
  }

  // Open a pane in the active tab, splitting the current display pane.
  async function addPane(
    kind: PaneKind,
    opts?: {
      url?: string;
      cwd?: string;
      agent?: string;
      // Interactive subscription login (`aciddog-subman login <provider>`).
      submanLogin?: { provider: string; name: string };
    },
  ) {
    const tabId = state.activeTabId;
    if (!tabId) return;
    const target = displayPaneId(state);
    const pane = await guard(() =>
      openPane({
        tab_id: tabId,
        kind,
        url: kind === 'web' ? (opts?.url ?? state.previewDefaultUrl ?? '') : undefined,
        // Agent panes always start in the workspace root (server default).
        cwd: opts?.agent ? undefined : (opts?.cwd ?? (kind === 'files' ? currentDir() : undefined)),
        target: target ? { pane_id: target, dir: 'row' } : undefined,
        agent: opts?.agent,
        subman_login: opts?.submanLogin,
      }),
    );
    await doRefresh();
    if (pane) setState('activePaneId', pane.id);
  }

  // Best-guess directory for a new files pane: the display pane's cwd.
  function currentDir(): string | undefined {
    return paneById(state, displayPaneId(state))?.cwd;
  }

  async function split(paneId: string, dir: SplitDir) {
    const pane = state.panes.find((p) => p.id === paneId);
    if (!pane) return;
    const opened = await guard(() =>
      openPane({
        tab_id: pane.tab_id,
        kind: 'terminal',
        cwd: pane.cwd,
        target: { pane_id: paneId, dir },
      }),
    );
    await doRefresh();
    if (opened) setState('activePaneId', opened.id);
  }

  // Move a pane within its tab or to another/new tab (drag-and-drop). No
  // optimistic tree surgery — the server owns the placement rules and the
  // immediate doRefresh() lands in tens of ms. Note: a cross-tab move remounts
  // the pane (one PaneGrid per tab) — xterm reconnects via the idempotent
  // replay; web iframes reload.
  async function movePaneTo(
    paneId: string,
    dest: {
      toTabId?: string; // omitted → new tab
      target?: { paneId: string; dir: SplitDir; position: SplitPosition };
    },
  ) {
    const res = await guard(() =>
      movePane({
        pane_id: paneId,
        to_tab_id: dest.toTabId,
        target: dest.target
          ? { pane_id: dest.target.paneId, dir: dest.target.dir, position: dest.target.position }
          : undefined,
      }),
    );
    await doRefresh();
    if (res && res.tab_id !== state.activeTabId) selectTab(res.tab_id);
    // After selectTab, which clears the pane selection.
    setState('activePaneId', paneId);
  }

  async function removePane(paneId: string) {
    await guard(() => closePane(paneId));
    await doRefresh();
  }

  async function removeTab(tabId: string) {
    await guard(() => closeTab(tabId));
    if (state.activeTabId === tabId) setState('activeTabId', null);
    await doRefresh();
  }

  async function removeWorkspace(workspaceId: string) {
    await guard(() => closeWorkspace(workspaceId));
    if (state.activeWorkspaceId === workspaceId) setState('activeWorkspaceId', null);
    await doRefresh();
  }

  async function renameWorkspaceAction(id: string, name: string) {
    await guard(() => renameWorkspace(id, name));
    await doRefresh();
  }
  async function renameTabAction(id: string, name: string) {
    await guard(() => renameTab(id, name));
    await doRefresh();
  }
  async function renamePaneAction(id: string, title: string) {
    await guard(() => renamePane(id, title));
    await doRefresh();
  }

  // Optimistic ratio update while dragging a divider; commit on pointer-up
  // (the resulting state_changed refetch reconciles all browsers).
  function previewRatio(tabId: string, splitId: number, ratio: number) {
    const tree = state.layouts[tabId];
    if (tree) setState('layouts', tabId, withRatio(tree, splitId, ratio));
  }

  async function commitRatio(tabId: string, splitId: number, ratio: number) {
    await guard(() => setSplitRatio(tabId, splitId, ratio));
  }

  // Web pane navigations: reflect locally at once, debounce the server write
  // (in-page navigation can fire often).
  const urlTimers: Record<string, number> = {};
  function updatePaneUrl(paneId: string, url: string) {
    const idx = state.panes.findIndex((p) => p.id === paneId);
    if (idx >= 0) setState('panes', idx, 'url', url);
    if (urlTimers[paneId]) clearTimeout(urlTimers[paneId]);
    urlTimers[paneId] = window.setTimeout(() => {
      delete urlTimers[paneId];
      void setPaneUrl(paneId, url).catch(() => {});
    }, 500);
  }

  // --- lifecycle ----------------------------------------------------------

  async function loadHealth() {
    try {
      const h = await health();
      setState('features', {
        desktop: !!h.features?.desktop,
        preview: !!h.features?.preview,
      });
      setState('apiGrantsEnforced', h.apiGrantsEnforced !== false);
      setState('previewDefaultUrl', h.previewDefaultUrl ?? '');
      setState('tunnelUrl', h.tunnelUrl ?? '');
    } catch {
      /* bridge unreachable; features stay off */
    }
  }

  function start(_token: string) {
    setState('connected', true);
    void loadHealth();
    void refresh();
    // Forge event socket: auto-reconnects with backoff, re-reading the stored
    // token on each attempt. No subscribe() call = all topics.
    socket = api.ws.connect();
    socket.on('open', () => {
      setState('connected', true);
      void loadHealth();
      void doRefresh();
      // The bridge only publishes taskd availability *transitions*; after a
      // disconnect (bridge restart, sleep) this client may have missed one.
      void taskman.recheck();
      // Test runs converge via events too — close the missed-event window.
      testsStore.refetch();
    });
    socket.on('close', () => {
      // Connection dropped (or never opened). Show it — and if the token has
      // expired, stop the socket from retrying a dead token forever.
      setState('connected', false);
      if (tokenExpired()) {
        socket?.close();
        socket = null;
        forceUnauthorized();
      }
    });
    // state_changed / pane_exited → converge via debounced refetch.
    socket.onEvent('state_changed', () => scheduleRefresh());
    socket.onEvent('pane_exited', (data) => {
      const ev = (data ?? {}) as Record<string, unknown>;
      if (typeof ev.pane_id === 'string') {
        setState('agentStates', ev.pane_id, undefined!);
      }
      scheduleRefresh();
    });
    // Live agent badges: low-latency, no snapshot refetch (the snapshot's
    // agent_state field reconciles on the next refresh anyway).
    socket.onEvent('agent_state', (data) => {
      const ev = (data ?? {}) as Record<string, unknown>;
      if (typeof ev.pane_id === 'string' && typeof ev.state === 'string') {
        setState('agentStates', ev.pane_id, ev.state as AgentState);
      }
    });
    // Task-manager changes (kanban/mailboxes/agents): the taskman store owns
    // the debounced, kind-scoped refetch.
    socket.onEvent('task_changed', (data) => taskman.notifyTaskChanged(data));
    // Test-runner changes: status transitions + live output chunks.
    socket.onEvent('test_changed', (data) => testsStore.notifyTestChanged(data));
    socket.onEvent('test_output', (data) => testsStore.notifyTestOutput(data));
    socket.onEvent('ui.open_url', revealFromHint);
    socket.onEvent('ui.open_desktop', revealFromHint);
    // Non-loopback urls: the bridge opens no pane — hand them to this
    // browser as a new tab. window.open outside a user gesture is usually
    // popup-blocked, so fall back to a clickable banner. NOTE: passing
    // 'noopener' in the features makes window.open return null even on
    // success, so sever the opener manually to keep block-detection honest.
    socket.onEvent('ui.open_external', (data) => {
      const ev = (data ?? {}) as Record<string, unknown>;
      const url = typeof ev.url === 'string' ? ev.url : '';
      if (!/^https?:\/\//i.test(url)) return;
      const w = window.open(url, '_blank');
      if (w) w.opener = null;
      else setState('externalUrl', url);
    });
  }

  function stop() {
    socket?.close();
    socket = null;
    if (refreshTimer != null) {
      clearTimeout(refreshTimer);
      refreshTimer = undefined;
    }
  }

  return {
    state,
    refresh,
    start,
    stop,
    selectWorkspace,
    selectTab,
    addWorkspace,
    addTab,
    addPane,
    split,
    movePaneTo,
    removePane,
    removeTab,
    removeWorkspace,
    renameWorkspace: renameWorkspaceAction,
    renameTab: renameTabAction,
    renamePane: renamePaneAction,
    previewRatio,
    commitRatio,
    updatePaneUrl,
    setActivePane,
    setAgentView,
    clearError,
    reportError,
    dismissExternalUrl,
  };
}

export type SessionStore = ReturnType<typeof createSessionStore>;
