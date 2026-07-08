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

import { StatusDot } from './forge/ui';
import { AuthProvider, useAuth } from './auth/AuthProvider';
import { sendImageToPane } from './api/client';
import { createSessionStore } from './state/session';
import { useIsMobile } from './state/mobile';
import Login from './components/Login';
import Sidebar from './components/Sidebar';
import TabStrip from './components/TabStrip';
import PaneTabs from './components/PaneTabs';
import PaneCanvas from './components/PaneCanvas';
import Desktop from './components/Desktop';
import Browser from './components/Browser';
import FileBrowser from './components/FileBrowser';
import Settings from './components/Settings';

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
    if (state.activeExtraTabId) return; // a desktop/web tab is showing
    const paneId = state.activePaneId;
    if (!paneId || !e.clipboardData) return;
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
    state.workspaces.find((w) => w.workspace_id === state.activeWorkspaceId),
  );
  const activeTab = createMemo(() => state.tabs.find((t) => t.tab_id === state.activeTabId));
  const extras = createMemo(() =>
    state.activeWorkspaceId ? (state.extraTabs[state.activeWorkspaceId] ?? []) : [],
  );
  const activeExtra = createMemo(() => extras().find((t) => t.id === state.activeExtraTabId));
  const crumbTail = createMemo(() => activeExtra()?.title ?? activeTab()?.label);

  // Distinguish "the bridge is unreachable" from "the bridge is up but herdr
  // behind it is down" (the latter is reported by /api/health).
  const herdrDown = () => state.connected && state.herdr === 'down';
  const connTone = () => (!state.connected ? 'danger' : herdrDown() ? 'warning' : 'success');
  const connLabel = () =>
    !state.connected ? 'disconnected' : herdrDown() ? 'herdr down' : 'connected';
  const connTitle = () =>
    !state.connected
      ? 'Bridge unreachable'
      : herdrDown()
        ? 'Bridge up, but herdr is not responding'
        : 'Connected to herdr';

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
          <span>web-herdr</span>
        </div>
        <div class="ftopbar-crumbs">
          <span>herdr</span>
          <Show when={activeWorkspace()}>
            <span class="sep">/</span>
            <span>{activeWorkspace()!.label}</span>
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
          <span class="conn-status" title={connTitle()}>
            <StatusDot tone={connTone()} />
            <span class="conn-label">{connLabel()}</span>
          </span>
          {/* On mobile these move into the drawer footer (see Sidebar). */}
          <Show when={!isMobile()}>
            <button
              class="ftopbar-icon-btn"
              classList={{ 'is-active': settingsOpen() }}
              onClick={() => setSettingsOpen((v) => !v)}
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
          <Settings session={session} onClose={() => setSettingsOpen(false)} />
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
          <Show
            when={isMobile() && !state.activeExtraTabId && (state.layout?.panes.length ?? 0) > 1}
          >
            <PaneTabs session={session} />
          </Show>
          <div class="main-body">
            {/* herdr panes — shown when no extra tab is active */}
            <div class="view-layer" style={{ display: state.activeExtraTabId ? 'none' : 'flex' }}>
              <PaneCanvas session={session} />
            </div>
            {/* desktop/web tabs — keyed by stable id and kept mounted so VNC/
              iframe state survives renames, URL changes, and tab switches */}
            <For each={extras().map((t) => t.id)}>
              {(id) => {
                const tab = () => extras().find((t) => t.id === id);
                return (
                  <Show when={tab()}>
                    {(t) => (
                      <div
                        class="view-layer"
                        style={{ display: state.activeExtraTabId === id ? 'flex' : 'none' }}
                      >
                        {t().kind === 'desktop' ? (
                          <Desktop workspaceId={state.activeWorkspaceId ?? ''} />
                        ) : t().kind === 'files' ? (
                          <FileBrowser dir={t().dir ?? '~'} />
                        ) : (
                          <Browser
                            url={t().url}
                            onUrlChange={(u) => session.setExtraTabUrl(id, u)}
                          />
                        )}
                      </div>
                    )}
                  </Show>
                );
              }}
            </For>
          </div>
        </div>
      </main>
    </div>
  );
}
