import { createMemo, onCleanup, onMount, Show } from 'solid-js';
import { SquareTerminal, RefreshCw, LogOut, Sun, Moon } from 'lucide-solid';
import { createSignal } from 'solid-js';

import { StatusDot } from './forge/ui';
import { AuthProvider, useAuth } from './auth/AuthProvider';
import { createSessionStore } from './state/session';
import Login from './components/Login';
import Sidebar from './components/Sidebar';
import TabStrip from './components/TabStrip';
import PaneCanvas from './components/PaneCanvas';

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

  const logout = () => {
    session.stop();
    auth.logout();
  };

  const activeWorkspace = createMemo(() =>
    state.workspaces.find((w) => w.workspace_id === state.activeWorkspaceId),
  );
  const activeTab = createMemo(() =>
    state.tabs.find((t) => t.tab_id === state.activeTabId),
  );

  return (
    <div class="app-shell">
      <header class="ftopbar">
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
          <Show when={activeTab()}>
            <span class="sep">/</span>
            <span>{activeTab()!.label}</span>
          </Show>
        </div>
        <div style={{ 'margin-left': 'auto', display: 'flex', 'align-items': 'center', gap: 'var(--sp-3)' }}>
          <span class="conn-status">
            <StatusDot tone={state.connected ? 'success' : 'danger'} />
            {state.connected ? 'connected' : 'disconnected'}
          </span>
          <button class="ftopbar-icon-btn" onClick={() => void session.refresh()} title="Refresh">
            <RefreshCw size={16} strokeWidth={1.5} />
          </button>
          <button class="ftopbar-icon-btn" onClick={toggleTheme} title="Toggle theme">
            <Show when={dark()} fallback={<Sun size={16} strokeWidth={1.5} />}>
              <Moon size={16} strokeWidth={1.5} />
            </Show>
          </button>
          <button class="ftopbar-icon-btn" onClick={logout} title="Sign out">
            <LogOut size={16} strokeWidth={1.5} />
          </button>
        </div>
      </header>

      <Sidebar session={session} />

      <main class="app-main">
        <Show when={state.error}>
          <div class="main-error">{state.error}</div>
        </Show>
        <TabStrip session={session} />
        <PaneCanvas session={session} />
      </main>
    </div>
  );
}
