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
  Settings as SettingsIcon,
  SquareKanban,
} from 'lucide-solid';
import { createSignal } from 'solid-js';

import { StatusDot } from '@forge/ui';
import { AuthProvider, useAuth } from './auth/AuthProvider';
import { sendImageToPane } from './api/client';
import { createSessionStore, paneById, tabPanes } from './state/session';
import { useIsMobile } from './state/mobile';
import Login from './components/Login';
import Sidebar from './components/Sidebar';
import TabStrip from './components/TabStrip';
import PaneTabs from './components/PaneTabs';
import PaneGrid from './components/PaneGrid';
import Settings from './components/Settings';
import type { SettingsPage } from './components/Settings';
import Tasks from './components/taskman/Tasks';
import { taskman } from './state/taskman';
import UsagePill from './components/subman/UsagePill';
import Consoles from './components/Consoles';
import WorkspaceAgents from './components/WorkspaceAgents';
import RepoView from './components/RepoView';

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
      <Dashboard />
    </Show>
  );
}

function Dashboard() {
  const auth = useAuth();
  const session = createSessionStore();
  const state = session.state;
  const isMobile = useIsMobile();
  const [drawerOpen, setDrawerOpen] = createSignal(false);
  // Full-screen Settings (container-global; replaces the workspace view).
  const [settingsOpen, setSettingsOpen] = createSignal(false);
  const [settingsPage, setSettingsPage] = createSignal<SettingsPage>('packages');
  // Full-screen Tasks section (kanban/mailboxes/agents); mutually exclusive
  // with Settings — only one overlay covers the workspace at a time.
  const [tasksOpen, setTasksOpen] = createSignal(false);
  const [workspaceView, setWorkspaceView] = createSignal<
    'workspace' | 'consoles' | 'agents' | 'repo'
  >('workspace');
  // The repo shown when workspaceView is 'repo' (a name from workspace.repos).
  const [activeRepo, setActiveRepo] = createSignal<string | null>(null);
  const selectView = (view: 'workspace' | 'consoles' | 'agents' | 'repo', repo?: string) => {
    setActiveRepo(view === 'repo' ? (repo ?? null) : null);
    setWorkspaceView(view);
  };
  const openSettings = (page: SettingsPage) => {
    setTasksOpen(false);
    setSettingsPage(page);
    setSettingsOpen(true);
  };
  const toggleTasks = () => {
    if (tasksOpen()) {
      setTasksOpen(false);
    } else {
      setSettingsOpen(false);
      setTasksOpen(true);
    }
  };
  const overlayOpen = () => settingsOpen() || tasksOpen();
  // Topbar badge: unread mail in the user's task-manager inbox.
  const unreadMail = taskman.unreadUser;
  onMount(() => void taskman.start());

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
          void sendImageToPane(paneId, blob).catch(() => {});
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
  const activeTab = createMemo(() => state.tabs.find((t) => t.id === state.activeTabId));
  const workspaceTabs = createMemo(() =>
    state.tabs.filter((t) => t.workspace_id === state.activeWorkspaceId),
  );
  const crumbTail = createMemo(() => {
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
      <header class="ftopbar">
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
        <div class="ftopbar-crumbs">
          <span>aciddog</span>
          <Show when={activeWorkspace()}>
            <span class="sep">/</span>
            <span>{activeWorkspace()!.name}</span>
          </Show>
          <Show when={crumbTail()}>
            <span class="sep">/</span>
            <span>{crumbTail()}</span>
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
          <button
            class="ftopbar-icon-btn taskman-topbar-btn"
            classList={{ 'is-active': tasksOpen() }}
            onClick={toggleTasks}
            title="Tasks"
            aria-label="Tasks"
          >
            <SquareKanban size={16} strokeWidth={1.5} />
            <Show when={unreadMail() > 0}>
              <span class="topbar-unread">{unreadMail()}</span>
            </Show>
          </button>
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

      <Sidebar
        session={session}
        open={drawerOpen()}
        onClose={() => setDrawerOpen(false)}
        dark={dark}
        onRefresh={() => void session.refresh()}
        onToggleTheme={toggleTheme}
        onLogout={logout}
        onOpenSettings={() => setSettingsOpen(true)}
        activeView={workspaceView()}
        activeRepo={activeRepo()}
        onView={selectView}
      />
      <Show when={isMobile() && drawerOpen()}>
        <div class="app-backdrop" onClick={() => setDrawerOpen(false)} />
      </Show>

      <main class="app-main">
        <Show when={settingsOpen()}>
          <Settings
            session={session}
            onClose={() => setSettingsOpen(false)}
            initialPage={settingsPage()}
          />
        </Show>
        <Show when={tasksOpen()}>
          <Tasks onClose={() => setTasksOpen(false)} />
        </Show>
        {/* The workspace view stays mounted under the overlays so VNC/iframe/
            terminal state survives a visit to Settings or Tasks. */}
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
          <Show when={workspaceView() === 'workspace'}>
            <TabStrip session={session} />
            {/* Mobile-only per-pane switcher (panes can't sit side-by-side). */}
            <Show when={isMobile() && tabPanes(state, state.activeTabId).length > 1}>
              <PaneTabs session={session} />
            </Show>
          </Show>
          <div class="main-body" classList={{ 'is-index': workspaceView() !== 'workspace' }}>
            <Show when={workspaceView() === 'consoles'}>
              <Consoles session={session} onOpen={() => setWorkspaceView('workspace')} />
            </Show>
            <Show when={workspaceView() === 'agents'}>
              <WorkspaceAgents session={session} onOpen={() => setWorkspaceView('workspace')} />
            </Show>
            <Show when={workspaceView() === 'repo' && activeRepo()}>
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
                      workspaceView() === 'workspace' && state.activeTabId === tabId
                        ? 'flex'
                        : 'none',
                  }}
                >
                  <PaneGrid session={session} tabId={tabId} />
                </div>
              )}
            </For>
          </div>
        </div>
      </main>
    </div>
  );
}
