import { createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { ArrowLeft, Blocks, Store } from 'lucide-solid';

import { Toast } from '../forge/ui';
import { pluginAgents, type AgentInfo } from '../api/client';
import type { createSessionStore } from '../state/session';
import ConfigEditor from './ConfigEditor';
import PluginsPanel from './PluginsPanel';
import MarketplacesPanel from './MarketplacesPanel';

type Session = ReturnType<typeof createSessionStore>;

// Starter file offered when an agent's config dir doesn't exist yet (path is
// relative to the config dir).
const STARTERS: Record<string, { file: string; content: string }> = {
  claude: { file: 'settings.json', content: '{\n}\n' },
  codex: { file: 'config.toml', content: '' },
  copilot: { file: 'config.json', content: '{\n}\n' },
  pi: { file: 'agent/settings.json', content: '{\n}\n' },
  omp: { file: 'agent/config.yml', content: '' },
};

// Full-screen Settings: left nav (installed agents + Plugins + Marketplaces),
// content on the right. Container-global — not tied to a workspace.
export default function Settings(props: { session: Session; onClose: () => void }) {
  const [agents, setAgents] = createSignal<AgentInfo[]>([]);
  const [loadError, setLoadError] = createSignal<string | null>(null);
  const [page, setPage] = createSignal<string>('');
  const [toast, setToast] = createSignal<{ tone: 'success' | 'danger'; text: string } | null>(null);

  let toastTimer: number | undefined;
  const notify = (tone: 'success' | 'danger', text: string) => {
    setToast({ tone, text });
    if (toastTimer != null) clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => setToast(null), 3500);
  };
  onCleanup(() => toastTimer != null && clearTimeout(toastTimer));

  onMount(async () => {
    try {
      const list = await pluginAgents();
      setAgents(list);
      const first = list.find((a) => a.installed);
      setPage(first ? `agent:${first.id}` : 'plugins');
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : String(e));
    }
  });

  const installedAgents = () => agents().filter((a) => a.installed);
  const manageable = () => installedAgents().filter((a) => a.capabilities);
  const marketAgents = () => installedAgents().filter((a) => a.capabilities?.marketplaces);
  const currentAgent = () => {
    const p = page();
    return p.startsWith('agent:') ? agents().find((a) => `agent:${a.id}` === p) : undefined;
  };
  const paneDirs = () => [
    ...new Set(
      props.session.state.panes
        .map((p) => p.cwd)
        .filter((d): d is string => typeof d === 'string' && d.length > 0),
    ),
  ];

  return (
    <div class="settings-view">
      <div class="settings-topbar">
        <button
          class="ftopbar-icon-btn"
          title="Back to dashboard"
          aria-label="Back to dashboard"
          onClick={() => props.onClose()}
        >
          <ArrowLeft size={16} strokeWidth={1.5} />
        </button>
        <h1>Settings</h1>
      </div>

      <Show when={!loadError()} fallback={<p class="sub">Could not load agents: {loadError()}</p>}>
        <div class="settings-layout">
          <nav class="settings-nav">
            <div class="eyebrow">Agents</div>
            <For each={installedAgents()}>
              {(a) => (
                <a
                  classList={{ 'is-active': page() === `agent:${a.id}` }}
                  onClick={() => setPage(`agent:${a.id}`)}
                >
                  {a.label}
                </a>
              )}
            </For>
            <Show when={installedAgents().length === 0}>
              <p class="sub">No agents installed.</p>
            </Show>
            <div class="eyebrow">Packages</div>
            <a classList={{ 'is-active': page() === 'plugins' }} onClick={() => setPage('plugins')}>
              <Blocks size={14} strokeWidth={1.5} /> Plugins
            </a>
            <a
              classList={{ 'is-active': page() === 'marketplaces' }}
              onClick={() => setPage('marketplaces')}
            >
              <Store size={14} strokeWidth={1.5} /> Marketplaces
            </a>
          </nav>

          <div class="settings-content">
            <Show when={currentAgent()} keyed>
              {(a) => (
                <div class="settings-section settings-agent">
                  <h2>{a.label}</h2>
                  <p class="sub">
                    User-level settings in <span class="col-mono">{a.configDir}</span>
                  </p>
                  <ConfigEditor
                    dir={a.configDir}
                    starterFile={STARTERS[a.id]?.file ?? 'settings.json'}
                    starterContent={STARTERS[a.id]?.content ?? ''}
                  />
                </div>
              )}
            </Show>
            <Show when={page() === 'plugins'}>
              <Show
                when={manageable().length}
                fallback={<p class="sub">No plugin-capable agents installed.</p>}
              >
                <PluginsPanel agents={manageable()} paneDirs={paneDirs} notify={notify} />
              </Show>
            </Show>
            <Show when={page() === 'marketplaces'}>
              <Show
                when={marketAgents().length}
                fallback={<p class="sub">No marketplace-capable agents installed.</p>}
              >
                <MarketplacesPanel agents={marketAgents()} notify={notify} />
              </Show>
            </Show>
          </div>
        </div>
      </Show>

      <Show when={toast()}>
        <div class="cfg-toast">
          <Toast tone={toast()!.tone}>{toast()!.text}</Toast>
        </div>
      </Show>
    </div>
  );
}
