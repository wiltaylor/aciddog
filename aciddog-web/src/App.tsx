import { createSignal, For, Show } from 'solid-js';
import {
  LayoutGrid,
  Columns3,
  SquareTerminal,
  Bot,
  RefreshCw,
  Sun,
  Moon,
} from 'lucide-solid';
import { Button, Card, Badge, Stat } from './forge/ui';

type Nav = { id: string; label: string; icon: any; count?: number };

const NAV: Nav[] = [
  { id: 'workspaces', label: 'Workspaces', icon: LayoutGrid },
  { id: 'tabs', label: 'Tabs', icon: Columns3 },
  { id: 'panes', label: 'Panes', icon: SquareTerminal },
  { id: 'agents', label: 'Agents', icon: Bot },
];

export default function App() {
  const [active, setActive] = createSignal('workspaces');
  const [dark, setDark] = createSignal(true);

  const toggleTheme = () => {
    const next = !dark();
    setDark(next);
    document.documentElement.setAttribute('data-theme', next ? 'dark' : 'light');
  };

  return (
    <div class="app-shell">
      <header class="ftopbar">
        <div class="ftopbar-brand">
          <SquareTerminal size={18} strokeWidth={1.5} />
          <span>web-herdr</span>
        </div>
        <div class="ftopbar-crumbs">
          <span>herdr</span>
          <span class="sep">/</span>
          <span>{NAV.find((n) => n.id === active())?.label}</span>
        </div>
        <div style={{ 'margin-left': 'auto', display: 'flex', gap: 'var(--sp-2)' }}>
          <button class="ftopbar-icon-btn" onClick={toggleTheme} title="Toggle theme">
            <Show when={dark()} fallback={<Sun size={16} strokeWidth={1.5} />}>
              <Moon size={16} strokeWidth={1.5} />
            </Show>
          </button>
        </div>
      </header>

      <nav class="fsidebar">
        <div class="fsidebar-section">Control</div>
        <For each={NAV}>
          {(n) => (
            <a
              href="#"
              classList={{ 'is-active': active() === n.id }}
              onClick={(e) => {
                e.preventDefault();
                setActive(n.id);
              }}
            >
              <n.icon size={16} strokeWidth={1.5} />
              <span>{n.label}</span>
              <Show when={n.count != null}>
                <span class="count">{n.count}</span>
              </Show>
            </a>
          )}
        </For>
      </nav>

      <main class="app-main">
        <div class="page-head">
          <div>
            <h1>{NAV.find((n) => n.id === active())?.label}</h1>
            <p class="sub">Not wired to the herdr socket yet — this is the scaffold.</p>
          </div>
          <div class="page-actions">
            <Button variant="secondary" size="sm" icon={RefreshCw}>
              Refresh
            </Button>
          </div>
        </div>

        <div
          style={{
            display: 'grid',
            'grid-template-columns': 'repeat(auto-fit, minmax(180px, 1fr))',
            gap: 'var(--sp-4)',
            'margin-bottom': 'var(--sp-6)',
          }}
        >
          <Card>
            <Stat label="Workspaces" value="—" />
          </Card>
          <Card>
            <Stat label="Tabs" value="—" />
          </Card>
          <Card>
            <Stat label="Panes" value="—" />
          </Card>
          <Card>
            <Stat label="Agents" value="—" />
          </Card>
        </div>

        <Card
          title="Getting started"
          action={<Badge tone="info">scaffold</Badge>}
        >
          <p style={{ margin: 0, color: 'var(--text-2)', 'line-height': 1.6 }}>
            Wire a small backend bridge to the herdr socket API
            (<code>herdr.dev/docs/socket-api</code>), expose it under <code>/api</code>,
            then replace these placeholders with live workspace, tab, pane, and agent
            state.
          </p>
        </Card>
      </main>
    </div>
  );
}
