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
  health,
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

export interface SessionState {
  connected: boolean;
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
}

export function createSessionStore() {
  const [state, setState] = createStore<SessionState>({
    connected: false,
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
  });

  let conn: EventConnection | null = null;
  let refreshTimer: number | undefined;
  let inFlight = false;
  let pending = false;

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
        const tabValid =
          state.activeTabId && tabs.some((t) => t.tab_id === state.activeTabId);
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
      void doRefresh();
      return;
    }
    if (ev.type === 'bridge_disconnected') {
      setState('connected', false);
      return;
    }
    scheduleRefresh();
  }

  // --- selection ----------------------------------------------------------

  function selectWorkspace(workspaceId: string) {
    setState('activeWorkspaceId', workspaceId);
    setState('highlightPaneId', null);
    setState('activeTabId', firstTabId(workspaceId));
    void fetchLayout(state.activeTabId);
  }

  function selectTab(tabId: string) {
    setState('activeTabId', tabId);
    setState('highlightPaneId', null);
    void fetchLayout(tabId);
  }

  function jumpToAgent(agent: Agent) {
    setState('activeWorkspaceId', agent.workspace_id);
    setState('activeTabId', agent.tab_id);
    setState('highlightPaneId', agent.pane_id);
    void fetchLayout(agent.tab_id);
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

  async function loadFeatures() {
    try {
      const h = await health();
      setState('features', {
        desktop: !!h.features?.desktop,
        preview: !!h.features?.preview,
      });
      setState('previewDefaultUrl', h.previewDefaultUrl ?? '');
    } catch {
      /* features stay off */
    }
  }

  function start(token: string) {
    setState('connected', true);
    void loadFeatures();
    void refresh();
    conn = connectEvents(token, handleEvent, () => setState('connected', true));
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
  };
}

export type SessionStore = ReturnType<typeof createSessionStore>;
