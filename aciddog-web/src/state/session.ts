// Live herdr session state: workspaces, tabs, panes, agents, plus the active
// workspace/tab selection and the active tab's split layout. Populated by list
// calls and kept fresh by a debounced refresh on every SSE event.

import { createStore } from 'solid-js/store';

import {
  closePane,
  closeTab,
  closeWorkspace,
  createTab,
  createWorkspace,
  forceUnauthorized,
  health,
  tokenExpired,
  listAgents,
  listPanes,
  listTabs,
  listWorkspaces,
  paneLayout,
  renamePane,
  renameTab,
  renameWorkspace,
  splitPane,
} from '../api/client';
import { connectEvents, type BridgeEvent, type EventConnection } from '../api/events';
import type { Agent, Pane, PaneLayout, Tab, Workspace } from '../api/types';

// Client-side tabs (a Desktop/VNC view or a web-page preview) that live in a
// workspace's tab strip alongside herdr's own tabs. Not herdr entities.
export interface ExtraTab {
  id: string;
  kind: 'desktop' | 'web' | 'files';
  title: string;
  url?: string;
  dir?: string;
}

export interface SessionState {
  connected: boolean;
  // Whether herdr itself is reachable behind the bridge (from /api/health).
  herdr: 'connected' | 'down' | 'unknown';
  loading: boolean;
  error: string | null;
  workspaces: Workspace[];
  tabs: Tab[];
  panes: Pane[];
  agents: Agent[];
  activeWorkspaceId: string | null;
  activeTabId: string | null;
  layout: PaneLayout | null;
  highlightPaneId: string | null;
  features: { desktop: boolean; preview: boolean };
  previewDefaultUrl: string;
  // Public Cloudflare tunnel URL from /api/health ('' → no tunnel).
  tunnelUrl: string;
  // Extra tabs keyed by workspace id, and the active one (null → herdr panes).
  extraTabs: Record<string, ExtraTab[]>;
  activeExtraTabId: string | null;
  // The pane the user last clicked/focused (paste target + focus ring).
  activePaneId: string | null;
}

// Display label for a pane: its explicit label, else its agent name, else the
// short tail of its id.
export function paneLabel(state: SessionState, paneId: string): string {
  const p = state.panes.find((pp) => pp.pane_id === paneId);
  return p?.label ?? p?.agent ?? paneId.split(':').pop() ?? paneId;
}

// The pane shown on mobile (single-pane view): the web-selected pane if it's
// still in the current layout, else herdr's focused pane, else the first.
export function displayPaneId(state: SessionState): string | null {
  const panes = state.layout?.panes ?? [];
  if (state.activePaneId && panes.some((p) => p.pane_id === state.activePaneId)) {
    return state.activePaneId;
  }
  return state.layout?.focused_pane_id ?? panes[0]?.pane_id ?? null;
}

export function createSessionStore() {
  const [state, setState] = createStore<SessionState>({
    connected: false,
    herdr: 'unknown',
    loading: false,
    error: null,
    workspaces: [],
    tabs: [],
    panes: [],
    agents: [],
    activeWorkspaceId: null,
    activeTabId: null,
    layout: null,
    highlightPaneId: null,
    features: { desktop: false, preview: false },
    previewDefaultUrl: '',
    tunnelUrl: '',
    extraTabs: {},
    activeExtraTabId: null,
    activePaneId: null,
  });

  let conn: EventConnection | null = null;
  let refreshTimer: number | undefined;
  let inFlight = false;
  let pending = false;
  let extraCounter = 0;
  const nextExtraId = () => `x${++extraCounter}`;

  function firstTabId(workspaceId: string | null): string | null {
    if (!workspaceId) return null;
    const ws = state.workspaces.find((w) => w.workspace_id === workspaceId);
    if (ws?.active_tab_id) return ws.active_tab_id;
    return state.tabs.find((t) => t.workspace_id === workspaceId)?.tab_id ?? null;
  }

  // Fetch the split layout for a tab (needs any pane in that tab). Guards
  // against a stale write if the active tab changed while awaiting.
  async function fetchLayout(tabId: string | null) {
    if (!tabId) {
      setState('layout', null);
      return;
    }
    const pane = state.panes.find((p) => p.tab_id === tabId);
    if (!pane) {
      setState('layout', null);
      return;
    }
    try {
      const layout = await paneLayout(pane.pane_id);
      if (state.activeTabId === tabId) setState('layout', layout);
    } catch {
      /* transient; next refresh retries */
    }
  }

  async function doRefresh() {
    if (inFlight) {
      pending = true;
      return;
    }
    inFlight = true;
    try {
      const [workspaces, panes, agents] = await Promise.all([
        listWorkspaces(),
        listPanes(),
        listAgents(),
      ]);
      const tabLists = await Promise.all(
        workspaces.map((w) => listTabs(w.workspace_id).catch(() => [] as Tab[])),
      );
      const tabs = tabLists.flat();
      setState({ workspaces, panes, agents, tabs, error: null });

      // Keep the active selection valid; default to the focused/first workspace.
      let wsId = state.activeWorkspaceId;
      if (!wsId || !workspaces.some((w) => w.workspace_id === wsId)) {
        const def = workspaces.find((w) => w.focused) ?? workspaces[0];
        wsId = def?.workspace_id ?? null;
        setState('activeWorkspaceId', wsId);
        setState('activeTabId', def?.active_tab_id ?? firstTabId(wsId));
      } else {
        // Active workspace still exists; ensure the active tab is still in it.
        const tabValid = state.activeTabId && tabs.some((t) => t.tab_id === state.activeTabId);
        if (!tabValid) setState('activeTabId', firstTabId(wsId));
      }

      await fetchLayout(state.activeTabId);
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

  function handleEvent(ev: BridgeEvent) {
    if (ev.type === 'bridge_connected') {
      setState('connected', true);
      void loadHealth();
      void doRefresh();
      return;
    }
    if (ev.type === 'bridge_disconnected') {
      // The bridge is up but its herdr event stream ended — check which half
      // is down so the status dot can say "herdr down" vs "disconnected".
      setState('connected', false);
      void loadHealth();
      return;
    }
    // Agent-driven UI command: open a URL as a web tab in its workspace.
    if (ev.type === 'ui.open_url') {
      const url = typeof ev.url === 'string' ? ev.url : '';
      const wsId = typeof ev.workspace_id === 'string' ? ev.workspace_id : '';
      if (url) {
        if (wsId && state.workspaces.some((w) => w.workspace_id === wsId)) {
          selectWorkspace(wsId);
        }
        openExtraTab('web', url);
      }
      return;
    }
    // A GUI app opened on a workspace's desktop: reveal it (open/focus the tab).
    if (ev.type === 'ui.open_desktop') {
      const wsId = typeof ev.workspace_id === 'string' ? ev.workspace_id : '';
      if (wsId && state.workspaces.some((w) => w.workspace_id === wsId)) {
        selectWorkspace(wsId);
        const existing = (state.extraTabs[wsId] ?? []).find((t) => t.kind === 'desktop');
        if (existing) selectExtraTab(existing.id);
        else openExtraTab('desktop');
      }
      return;
    }
    scheduleRefresh();
  }

  function setActivePane(paneId: string | null) {
    setState('activePaneId', paneId);
  }

  function clearError() {
    setState('error', null);
  }

  // --- selection ----------------------------------------------------------

  function selectWorkspace(workspaceId: string) {
    setState('activeWorkspaceId', workspaceId);
    setState('highlightPaneId', null);
    setState('activeExtraTabId', null);
    setState('activeTabId', firstTabId(workspaceId));
    void fetchLayout(state.activeTabId);
  }

  function selectTab(tabId: string) {
    setState('activeTabId', tabId);
    setState('highlightPaneId', null);
    setState('activeExtraTabId', null);
    void fetchLayout(tabId);
  }

  function jumpToAgent(agent: Agent) {
    setState('activeWorkspaceId', agent.workspace_id);
    setState('activeTabId', agent.tab_id);
    setState('highlightPaneId', agent.pane_id);
    setState('activeExtraTabId', null);
    void fetchLayout(agent.tab_id);
  }

  // --- extra tabs (desktop / web preview) ---------------------------------

  function openExtraTab(kind: 'desktop' | 'web' | 'files', url?: string) {
    const wsId = state.activeWorkspaceId;
    if (!wsId) return;
    const title = kind === 'desktop' ? 'Desktop' : kind === 'web' ? 'Web' : 'Files';
    const tab: ExtraTab = {
      id: nextExtraId(),
      kind,
      title,
      url: kind === 'web' ? url || state.previewDefaultUrl || '' : undefined,
      dir: kind === 'files' ? workspaceDir(wsId) : undefined,
    };
    setState('extraTabs', wsId, (prev) => [...(prev ?? []), tab]);
    setState('activeExtraTabId', tab.id);
  }

  // Best-guess directory for a workspace's Files tab: the active pane's cwd,
  // else the first pane's, else home.
  function workspaceDir(workspaceId: string): string {
    const panes = state.panes.filter((p) => p.workspace_id === workspaceId);
    const active = panes.find((p) => p.pane_id === state.activePaneId);
    return active?.cwd ?? panes[0]?.cwd ?? '~';
  }

  function selectExtraTab(id: string) {
    setState('activeExtraTabId', id);
  }

  function closeExtraTab(id: string) {
    const wsId = state.activeWorkspaceId;
    if (wsId) setState('extraTabs', wsId, (prev) => (prev ?? []).filter((t) => t.id !== id));
    if (state.activeExtraTabId === id) setState('activeExtraTabId', null);
  }

  function renameExtraTab(id: string, title: string) {
    const wsId = state.activeWorkspaceId;
    if (!wsId) return;
    setState('extraTabs', wsId, (prev) =>
      (prev ?? []).map((t) => (t.id === id ? { ...t, title } : t)),
    );
  }

  function setExtraTabUrl(id: string, url: string) {
    const wsId = state.activeWorkspaceId;
    if (!wsId) return;
    setState('extraTabs', wsId, (prev) =>
      (prev ?? []).map((t) => (t.id === id ? { ...t, url } : t)),
    );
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

  async function addWorkspace() {
    const ws = await guard(() => createWorkspace());
    await doRefresh();
    if (ws) selectWorkspace(ws.workspace_id);
  }

  async function addTab() {
    const wsId = state.activeWorkspaceId;
    if (!wsId) return;
    const tab = await guard(() => createTab(wsId));
    await doRefresh();
    if (tab) selectTab(tab.tab_id);
  }

  async function split(paneId: string, direction: 'right' | 'down') {
    await guard(() => splitPane(paneId, direction));
    await doRefresh();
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

  async function renameWorkspaceAction(id: string, label: string) {
    await guard(() => renameWorkspace(id, label));
    await doRefresh();
  }
  async function renameTabAction(id: string, label: string) {
    await guard(() => renameTab(id, label));
    await doRefresh();
  }
  async function renamePaneAction(id: string, label: string) {
    await guard(() => renamePane(id, label));
    await doRefresh();
  }

  // --- lifecycle ----------------------------------------------------------

  async function loadHealth() {
    try {
      const h = await health();
      setState('herdr', h.herdr === 'connected' ? 'connected' : 'down');
      setState('features', {
        desktop: !!h.features?.desktop,
        preview: !!h.features?.preview,
      });
      setState('previewDefaultUrl', h.previewDefaultUrl ?? '');
      setState('tunnelUrl', h.tunnelUrl ?? '');
    } catch {
      /* bridge unreachable; features stay off, herdr status unknown */
    }
  }

  function start(token: string) {
    setState('connected', true);
    void loadHealth();
    void refresh();
    conn = connectEvents(
      token,
      handleEvent,
      () => setState('connected', true),
      () => {
        // Connection dropped (or never opened). Show it — and if the token has
        // expired, stop the event stream from retrying a dead token forever.
        setState('connected', false);
        if (tokenExpired()) {
          conn?.close();
          conn = null;
          forceUnauthorized();
        }
      },
    );
  }

  function stop() {
    conn?.close();
    conn = null;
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
    jumpToAgent,
    addWorkspace,
    addTab,
    split,
    removePane,
    removeTab,
    removeWorkspace,
    renameWorkspace: renameWorkspaceAction,
    renameTab: renameTabAction,
    renamePane: renamePaneAction,
    openExtraTab,
    selectExtraTab,
    closeExtraTab,
    renameExtraTab,
    setExtraTabUrl,
    setActivePane,
    clearError,
  };
}

export type SessionStore = ReturnType<typeof createSessionStore>;
