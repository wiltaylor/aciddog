import { createMemo, For, onCleanup, onMount, Show } from 'solid-js';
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
import UsagePill from './components/subman/UsagePill';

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
  const openSettings = (page: SettingsPage) => {
    setSettingsPage(page);
    setSettingsOpen(true);
  };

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
  const activeTab = createMemo(() => state.tabs.find((t) => t.id === state.activeTabId));
  const workspaceTabs = createMemo(() =>
    state.tabs.filter((t) => t.workspace_id === state.activeWorkspaceId),
  );
  const crumbTail = createMemo(() => activeTab()?.name);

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
        {/* The workspace view stays mounted under Settings so VNC/iframe/
            terminal state survives a visit to the gear. */}
        <div class="app-workspace" style={{ display: settingsOpen() ? 'none' : 'contents' }}>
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
          <TabStrip session={session} />
          {/* Mobile-only per-pane switcher (panes can't sit side-by-side). */}
          <Show when={isMobile() && tabPanes(state, state.activeTabId).length > 1}>
            <PaneTabs session={session} />
          </Show>
          <div class="main-body">
            {/* One grid per tab of the active workspace, keyed by stable tab
                id and kept mounted so terminal WebSockets, VNC, and iframe
                state survive tab switches. Switching workspaces unmounts the
                previous workspace's grids. */}
            <For each={workspaceTabs().map((t) => t.id)}>
              {(tabId) => (
                <div
                  class="view-layer"
                  style={{ display: state.activeTabId === tabId ? 'flex' : 'none' }}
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
