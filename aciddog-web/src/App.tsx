import { createEffect, createMemo, For, onCleanup, onMount, Show } from 'solid-js';
import {
  SquareTerminal,
  RefreshCw,
  LogOut,
  Sun,
  Moon,
  Menu,
  X,
  Globe,
  Copy,
  Check,
  Plus,
  Settings as SettingsIcon,
} from 'lucide-solid';
import { createSignal } from 'solid-js';

import { StatusDot } from '@forge/ui';
import { AuthProvider, useAuth } from './auth/AuthProvider';
import {
  attachWorkspaceAgent,
  sendImageToPane,
  spawnWorkspaceAgent,
  workspaceAgents,
} from './api/client';
import { createSessionStore, paneById, tabPanes } from './state/session';
import { useIsCompact, useIsMobile } from './state/mobile';
import Login from './components/Login';
import Dashboard from './components/Dashboard';
import Sidebar from './components/Sidebar';
import type { WorkspaceView } from './components/Sidebar';
import TabStrip from './components/TabStrip';
import PaneTabs from './components/PaneTabs';
import PaneGrid from './components/PaneGrid';
import Settings from './components/Settings';
import type { SettingsPage } from './components/Settings';
import WorkspaceBoard from './components/taskman/WorkspaceBoard';
import WorkspaceMail from './components/taskman/WorkspaceMail';
import WorkspaceChats from './components/taskman/WorkspaceChats';
import NotificationBell from './components/NotificationBell';
import WorkspaceSettings from './components/WorkspaceSettings';
import type { WorkspaceSettingsPage } from './components/WorkspaceSettings';
import { taskman } from './state/taskman';
import UsagePill from './components/subman/UsagePill';
import Consoles from './components/Consoles';
import WorkspaceAgents from './components/WorkspaceAgents';
import RepoView from './components/RepoView';
import FileBrowser from './components/FileBrowser';
import WorkspaceChatLogs from './components/WorkspaceChatLogs';
import WorkspaceTests from './components/tests/WorkspaceTests';
import VaultGraphView from './components/memory/VaultGraphView';
import type { VaultViewerTarget } from './components/memory/VaultGraphView';
import type { MemoryVault } from './api/types';
import { testsStore } from './state/tests';

function externalHost(url: string): string {
  try {
    return new URL(url).host;
  } catch {
    return url;
  }
}

export default function App() {
  return (
    <AuthProvider>
      <Root />
    </AuthProvider>
  );
}

function Root() {
  const auth = useAuth();
  return (
    <Show when={auth.token()} fallback={<Login />}>
      <Shell />
    </Show>
  );
}

function Shell() {
  const auth = useAuth();
  const session = createSessionStore();
  const state = session.state;
  const isMobile = useIsMobile();
  // Wider than isMobile: the sidebar is already a drawer at <=1024px.
  const isCompact = useIsCompact();
  const [drawerOpen, setDrawerOpen] = createSignal(false);
  // Full-screen Settings (container-global; replaces the workspace view).
  const [settingsOpen, setSettingsOpen] = createSignal(false);
  const [settingsPage, setSettingsPage] = createSignal<SettingsPage>('packages');
  const [workspaceView, setWorkspaceView] = createSignal<WorkspaceView>('workspace');
  // App-level scope. The dashboard is container-global (not a workspace
  // sub-page), and it is the screen every app load opens to. Both scopes stay
  // mounted — the tab strip and per-tab PaneGrids are hidden with display:none
  // so terminal WebSockets, VNC and iframes survive the visit, the same trick
  // the Settings overlay relies on.
  const [appView, setAppView] = createSignal<'dashboard' | 'workspace'>('dashboard');
  // The repo shown when workspaceView is 'repo' (a name from workspace.repos).
  const [activeRepo, setActiveRepo] = createSignal<string | null>(null);
  const [activeChatLog, setActiveChatLog] = createSignal<string | null>(null);
  // The section shown by the workspace settings view (deep-linkable).
  const [wsSettingsPage, setWsSettingsPage] = createSignal<WorkspaceSettingsPage>('general');
  // Every workspace navigation funnels through here, so leaving the dashboard
  // scope is handled in one place instead of at each call site.
  const selectView = (view: WorkspaceView, repo?: string) => {
    setActiveRepo(view === 'repo' ? (repo ?? null) : null);
    // Navigating anywhere dismisses the global Settings overlay — it must
    // never stay stacked above the view the user just selected.
    setSettingsOpen(false);
    setAppView('workspace');
    setWorkspaceView(view);
  };
  const openWsSettings = (page: WorkspaceSettingsPage) => {
    setWsSettingsPage(page);
    selectView('settings');
  };
  // A leader sidebar entry opens the agent's running instance: reuse the
  // existing instance when one is up, else spawn one, then attach it as a
  // terminal pane and focus it.
  const openLeader = async (workspaceId: string, name: string) => {
    try {
      const current = await workspaceAgents(workspaceId);
      let pid = current.sessions.find((s) => s.agent_name === name)?.pid;
      if (pid === undefined) {
        pid = (await spawnWorkspaceAgent(workspaceId, name)).pid;
      }
      const pane = await attachWorkspaceAgent(workspaceId, pid);
      await session.refresh();
      session.selectTab(pane.tab_id);
      session.setActivePane(pane.id);
      selectView('workspace');
    } catch (e) {
      window.alert(`Open ${name}: ${e instanceof Error ? e.message : String(e)}`);
    }
  };
  const openSettings = (page: SettingsPage) => {
    setSettingsPage(page);
    setSettingsOpen(true);
  };
  // The memory vault being viewed, or null when the viewer is closed. One
  // signal serves both entry points (Settings → Global vaults, Workspace
  // Settings → Vaults), which sit at *different* layers: the first is itself
  // an overlay, the second is a workspaceView inside `.app-workspace`. So the
  // viewer renders above <Settings> and closing it only clears this signal —
  // routing the close through selectView() would force-close Settings and
  // strand a user who came from the global list.
  const [vaultView, setVaultView] = createSignal<VaultViewerTarget | null>(null);
  const openVault = (vault: MemoryVault) =>
    setVaultView({
      vault: `${vault.scope}/${vault.name}`,
      name: vault.name,
      scope: vault.scope,
      ...(vault.scope === 'workspace' && state.activeWorkspaceId
        ? { workspaceId: state.activeWorkspaceId }
        : {}),
    });
  // What puts `display: none` on `.app-workspace` so terminal/VNC/iframe state
  // survives underneath. The vault viewer must be in here too, or the
  // workspace view renders behind it.
  const overlayOpen = () => settingsOpen() || vaultView() !== null;
  // Keep the taskman store live for the sidebar unread badges + board views,
  // and point it at the active workspace's board.
  onMount(() => void taskman.start());
  createEffect(() => taskman.setWorkspace(state.activeWorkspaceId ?? null));
  // Same for the test-runner store (Tests view + sidebar running badge).
  createEffect(() => testsStore.setWorkspace(state.activeWorkspaceId ?? null));

  const [dark, setDark] = createSignal(true);
  const toggleTheme = () => {
    const next = !dark();
    setDark(next);
    document.documentElement.setAttribute('data-theme', next ? 'dark' : 'light');
  };

  onMount(() => {
    const token = auth.token();
    if (token) session.start(token);
  });
  onCleanup(() => session.stop());

  // Paste an image over an active terminal → send it to that pane's agent.
  // Capture phase so we see it even though xterm handles paste on its textarea.
  const onPaste = (e: ClipboardEvent) => {
    const paneId = state.activePaneId;
    if (!paneId || !e.clipboardData) return;
    if (paneById(state, paneId)?.kind !== 'terminal') return;
    for (const item of e.clipboardData.items) {
      if (item.type.startsWith('image/')) {
        const blob = item.getAsFile();
        if (blob) {
          e.preventDefault();
          void sendImageToPane(paneId, blob).catch((err) =>
            session.reportError(
              `Image paste failed: ${err instanceof Error ? err.message : String(err)}`,
            ),
          );
          return;
        }
      }
    }
  };
  onMount(() => document.addEventListener('paste', onPaste, true));
  onCleanup(() => document.removeEventListener('paste', onPaste, true));

  const logout = () => {
    session.stop();
    auth.logout();
  };

  const activeWorkspace = createMemo(() =>
    state.workspaces.find((w) => w.id === state.activeWorkspaceId),
  );
  // Leave the repo view when its repo disappears (removed, or the active
  // workspace changed to one without it).
  createEffect(() => {
    const repo = activeRepo();
    if (workspaceView() !== 'repo' || !repo) return;
    const ws = activeWorkspace();
    if (ws && !ws.repos.some((r) => r.name === repo)) selectView('workspace');
  });
  // The active workspace's root as a plain string. Keying the Files sub-page
  // on the root itself gives it value equality, so a background /api/state
  // refetch can never re-root it — only a real workspace change can. (Don't
  // key on `activeWorkspace()`: that leans on doRefresh's reconcile() keeping
  // the proxy identity stable, and a re-root drops the tree and open file.)
  const activeWorkspaceRoot = createMemo(() => activeWorkspace()?.root ?? null);
  // The workspace sub-page actually on screen — null while the app-global
  // dashboard owns the body. Everything else stays mounted behind it.
  const bodyView = createMemo(() => (appView() === 'dashboard' ? null : workspaceView()));
  const activeTab = createMemo(() => state.tabs.find((t) => t.id === state.activeTabId));
  const workspaceTabs = createMemo(() =>
    state.tabs.filter((t) => t.workspace_id === state.activeWorkspaceId),
  );
  const crumbTail = createMemo(() => {
    if (appView() === 'dashboard') return 'Dashboard';
    if (workspaceView() === 'workspace') return activeTab()?.name;
    if (workspaceView() === 'repo') return activeRepo() ?? 'repo';
    return workspaceView();
  });

  const connTone = () => (state.connected ? 'success' : 'danger');
  const connLabel = () => (state.connected ? 'connected' : 'disconnected');
  const connTitle = () => (state.connected ? 'Connected to the bridge' : 'Bridge unreachable');

  // Public Cloudflare tunnel link (shown only when the container runs one).
  const tunnelHost = createMemo(() => {
    try {
      return new URL(state.tunnelUrl).host;
    } catch {
      return state.tunnelUrl;
    }
  });
  const [copied, setCopied] = createSignal(false);
  const copyTunnelUrl = () => {
    void navigator.clipboard.writeText(state.tunnelUrl).then(() => {
      setCopied(true);
      window.setTimeout(() => setCopied(false), 1500);
    });
  };

  return (
    <div class="app-shell">
      <header class="ftopbar app-topbar">
        <button
          class="ftopbar-icon-btn ftopbar-hamburger"
          title="Menu"
          aria-label="Menu"
          onClick={() => setDrawerOpen((v) => !v)}
        >
          <Menu size={18} strokeWidth={1.5} />
        </button>
        <div class="ftopbar-brand">
          <SquareTerminal size={18} strokeWidth={1.5} />
          <span>aciddog</span>
        </div>
        <div class="ftopbar-crumbs app-crumbs">
          <span>aciddog</span>
          {/* The dashboard is app-global: no workspace/tab crumbs there. */}
          <Show when={appView() === 'workspace' && activeWorkspace()}>
            <span class="sep">/</span>
            <span class="crumb-name" title={activeWorkspace()!.name}>
              {activeWorkspace()!.name}
            </span>
          </Show>
          <Show when={crumbTail()}>
            <span class="sep">/</span>
            <span class="crumb-name" title={crumbTail()}>
              {crumbTail()}
            </span>
          </Show>
        </div>
        <div
          style={{
            'margin-left': 'auto',
            display: 'flex',
            'align-items': 'center',
            gap: 'var(--sp-3)',
          }}
        >
          <Show when={state.tunnelUrl}>
            <a
              class="conn-status tunnel-link"
              href={state.tunnelUrl}
              target="_blank"
              rel="noreferrer"
              title={`Public URL: ${state.tunnelUrl}`}
            >
              <Globe size={16} strokeWidth={1.5} />
              <span class="tunnel-host">{tunnelHost()}</span>
            </a>
            <button
              class="ftopbar-icon-btn"
              onClick={copyTunnelUrl}
              title="Copy public URL"
              aria-label="Copy public URL"
            >
              <Show when={copied()} fallback={<Copy size={16} strokeWidth={1.5} />}>
                <Check size={16} strokeWidth={1.5} />
              </Show>
            </button>
          </Show>
          <UsagePill onOpen={() => openSettings('subscriptions')} />
          <span class="conn-status" title={connTitle()}>
            <StatusDot tone={connTone()} />
            <span class="conn-label">{connLabel()}</span>
          </span>
          {/* On mobile these move into the drawer footer (see Sidebar). */}
          <Show when={!isMobile()}>
            <button
              class="ftopbar-icon-btn"
              classList={{ 'is-active': settingsOpen() }}
              onClick={() => (settingsOpen() ? setSettingsOpen(false) : openSettings('packages'))}
              title="Settings"
              aria-label="Settings"
            >
              <SettingsIcon size={16} strokeWidth={1.5} />
            </button>
            <button
              class="ftopbar-icon-btn"
              classList={{ 'is-loading': state.loading }}
              onClick={() => void session.refresh()}
              title="Refresh"
              aria-label="Refresh"
            >
              <RefreshCw size={16} strokeWidth={1.5} />
            </button>
            <button
              class="ftopbar-icon-btn"
              onClick={toggleTheme}
              title="Toggle theme"
              aria-label="Toggle theme"
            >
              <Show when={dark()} fallback={<Sun size={16} strokeWidth={1.5} />}>
                <Moon size={16} strokeWidth={1.5} />
              </Show>
            </button>
            <NotificationBell
              onOpenMail={(ws) => {
                if (ws) session.selectWorkspace(ws);
                selectView('mail');
              }}
              onOpenAgents={(ws) => {
                if (ws) session.selectWorkspace(ws);
                selectView('agents');
              }}
              onOpenTask={(taskId) => {
                selectView('board');
                void taskman.openTask(taskId);
              }}
            />
            <button
              class="ftopbar-icon-btn"
              onClick={logout}
              title="Sign out"
              aria-label="Sign out"
            >
              <LogOut size={16} strokeWidth={1.5} />
            </button>
          </Show>
        </div>
      </header>

      {/* activeView is the sub-page actually on screen, not the remembered
          one: in dashboard scope no subnav entry is highlighted. The workspace
          row itself stays active — that selection really is still live. */}
      <Sidebar
        session={session}
        open={drawerOpen()}
        onClose={() => setDrawerOpen(false)}
        dark={dark}
        onRefresh={() => void session.refresh()}
        onToggleTheme={toggleTheme}
        onLogout={logout}
        onOpenSettings={() => setSettingsOpen(true)}
        activeView={bodyView() ?? undefined}
        activeRepo={activeRepo()}
        onView={selectView}
        onLeader={(workspaceId, name) => void openLeader(workspaceId, name)}
        dashboardActive={appView() === 'dashboard'}
        onDashboard={() => {
          setSettingsOpen(false);
          setAppView('dashboard');
        }}
      />
      {/* isCompact, not isMobile: the drawer opens from 1024px down, and
          without a backdrop a tap outside it would not close it. */}
      <Show when={isCompact() && drawerOpen()}>
        <div class="app-backdrop" onClick={() => setDrawerOpen(false)} />
      </Show>

      <main class="app-main">
        <Show when={settingsOpen()}>
          <Settings
            session={session}
            onClose={() => setSettingsOpen(false)}
            initialPage={settingsPage()}
            onOpenVault={openVault}
          />
        </Show>
        {/* Above <Settings>, and keyed on the vault so switching vaults
            remounts with a fresh graph instead of reusing the old layout. */}
        <Show when={vaultView()} keyed>
          {(target) => <VaultGraphView target={target} onClose={() => setVaultView(null)} />}
        </Show>
        {/* The workspace view stays mounted under the overlay so VNC/iframe/
            terminal state survives a visit to Settings. */}
        <div class="app-workspace" style={{ display: overlayOpen() ? 'none' : 'contents' }}>
          <Show when={state.error}>
            <div class="main-error">
              <span>{state.error}</span>
              <button
                class="main-error-x"
                title="Dismiss"
                aria-label="Dismiss error"
                onClick={() => session.clearError()}
              >
                <X size={14} strokeWidth={1.5} />
              </button>
            </div>
          </Show>
          {/* Popup-blocked external open: a real click is never blocked. */}
          <Show when={state.externalUrl}>
            <div class="main-external">
              <span>
                An agent wants to open{' '}
                <span class="col-mono">{externalHost(state.externalUrl!)}</span>
              </span>
              <a
                href={state.externalUrl!}
                target="_blank"
                rel="noreferrer noopener"
                onClick={() => session.dismissExternalUrl()}
              >
                Open in new tab
              </a>
              <button
                class="main-error-x"
                title="Dismiss"
                aria-label="Dismiss"
                onClick={() => session.dismissExternalUrl()}
              >
                <X size={14} strokeWidth={1.5} />
              </button>
            </div>
          </Show>
          <Show when={bodyView() === 'workspace'}>
            <TabStrip session={session} />
            {/* Mobile-only per-pane switcher (panes can't sit side-by-side). */}
            <Show when={isMobile() && tabPanes(state, state.activeTabId).length > 1}>
              <PaneTabs session={session} />
            </Show>
          </Show>
          <div class="main-body" classList={{ 'is-index': bodyView() !== 'workspace' }}>
            {/* The app-global landing screen, a sibling of the workspace views
                (which stay mounted underneath it). */}
            <Show when={appView() === 'dashboard'}>
              <Dashboard
                onOpenAgents={(workspaceId) => {
                  session.selectWorkspace(workspaceId);
                  selectView('agents');
                }}
                onOpenBoard={(workspaceId, boardId) => {
                  session.selectWorkspace(workspaceId);
                  // Point the store at the workspace *before* the board: the
                  // effect below would otherwise run after this and reset the
                  // selection to the default board. setWorkspace is
                  // idempotent, so the effect then no-ops.
                  taskman.setWorkspace(workspaceId);
                  if (boardId) taskman.setBoard(boardId);
                  selectView('board');
                }}
                onOpenSubscriptions={() => openSettings('subscriptions')}
              />
            </Show>
            <Show when={bodyView() === 'consoles'}>
              <Consoles session={session} onOpen={() => setWorkspaceView('workspace')} />
            </Show>
            <Show when={bodyView() === 'agents'}>
              <WorkspaceAgents
                session={session}
                onOpen={() => setWorkspaceView('workspace')}
                onOpenSettings={() => openWsSettings('agents')}
              />
            </Show>
            <Show when={bodyView() === 'board'}>
              <WorkspaceBoard
                session={session}
                onOpenChatLog={(id) => {
                  setActiveChatLog(id);
                  setWorkspaceView('chatlogs');
                }}
                onOpenWorkspace={() => setWorkspaceView('workspace')}
              />
            </Show>
            <Show when={bodyView() === 'chatlogs'}>
              <WorkspaceChatLogs
                workspaceId={state.activeWorkspaceId!}
                initialLogId={activeChatLog()}
                onSelected={() => setActiveChatLog(null)}
              />
            </Show>
            <Show when={bodyView() === 'tests'}>
              <WorkspaceTests session={session} onOpenSettings={() => openWsSettings('tests')} />
            </Show>
            <Show when={bodyView() === 'mail'}>
              <WorkspaceMail
                onOpenTask={(taskId) => {
                  selectView('board');
                  void taskman.openTask(taskId);
                }}
              />
            </Show>
            <Show when={bodyView() === 'chats'}>
              <WorkspaceChats />
            </Show>
            <Show when={bodyView() === 'settings'}>
              <WorkspaceSettings
                session={session}
                page={wsSettingsPage()}
                onPage={setWsSettingsPage}
                onOpenVault={openVault}
              />
            </Show>
            {/* The workspace root itself. Keyed on the root path so switching
                workspaces re-roots the browser with a fresh tree instead of
                leaving the previous workspace's file open. */}
            <Show when={bodyView() === 'files' ? activeWorkspaceRoot() : null} keyed>
              {(root) => <FileBrowser dir={root} class="workspace-files-view" />}
            </Show>
            <Show when={bodyView() === 'repo' && activeRepo()}>
              <RepoView
                session={session}
                repo={activeRepo()!}
                onClosed={() => selectView('workspace')}
              />
            </Show>
            {/* One grid per tab of the active workspace, keyed by stable tab
                id and kept mounted so terminal WebSockets, VNC, and iframe
                state survive tab switches. Switching workspaces unmounts the
                previous workspace's grids. */}
            <For each={workspaceTabs().map((t) => t.id)}>
              {(tabId) => (
                <div
                  class="view-layer"
                  style={{
                    display:
                      bodyView() === 'workspace' && state.activeTabId === tabId ? 'flex' : 'none',
                  }}
                >
                  <PaneGrid session={session} tabId={tabId} />
                </div>
              )}
            </For>
            {/* A workspace is allowed to have no tabs at all — closing the
                last one leaves it empty rather than conjuring a replacement. */}
            <Show when={bodyView() === 'workspace' && workspaceTabs().length === 0}>
              <div class="view-layer" style={{ display: 'flex' }}>
                {/* Same shape as PaneGrid's own empty-tab prompt. */}
                <div class="canvas-empty">
                  <span>No tabs open in this workspace.</span>
                  <div class="canvas-empty-adds">
                    <button class="tab-add" onClick={() => void session.addTab()}>
                      <Plus size={14} strokeWidth={1.5} /> New tab
                    </button>
                  </div>
                </div>
              </div>
            </Show>
          </div>
        </div>
      </main>
    </div>
  );
}
