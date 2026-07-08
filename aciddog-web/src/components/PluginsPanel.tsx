import { createEffect, createSignal, For, Show } from 'solid-js';
import { Download, Power, PowerOff, Trash2, RefreshCw, Search } from 'lucide-solid';

import { Badge, Button, Card, Input } from '../forge/ui';
import {
  marketplaceList,
  pluginCatalog,
  pluginInstalled,
  pluginOp,
  type AgentInfo,
} from '../api/client';
import {
  normalizeCatalog,
  normalizeInstalled,
  normalizeMarketplaces,
  rawText,
  type CatalogEntry,
  type InstalledRow,
} from './plugindata';

// Settings → Plugins: per-agent installed list + marketplace catalog browser
// (claude/omp) or install-by-source (pi). Search filters the loaded catalog
// client-side — the CLIs have no search command.
export default function PluginsPanel(props: {
  agents: AgentInfo[]; // manageable agents only
  paneDirs: () => string[];
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [agentId, setAgentId] = createSignal(props.agents[0]?.id ?? '');
  const agent = () => props.agents.find((a) => a.id === agentId());

  // Install target, shared by all install buttons on the page.
  const [scope, setScope] = createSignal<'user' | 'project'>('user');
  const [projectDir, setProjectDir] = createSignal('');

  const [installed, setInstalled] = createSignal<InstalledRow[] | null>(null);
  const [installedRaw, setInstalledRaw] = createSignal<string | null>(null);
  const [markets, setMarkets] = createSignal<string[]>([]);
  const [marketName, setMarketName] = createSignal('');
  const [catalog, setCatalog] = createSignal<CatalogEntry[] | null>(null);
  const [catalogRaw, setCatalogRaw] = createSignal<string | null>(null);
  const [search, setSearch] = createSignal('');
  const [source, setSource] = createSignal('');
  const [busy, setBusy] = createSignal<string | null>(null);

  const loadInstalled = async () => {
    const a = agent();
    if (!a) return;
    try {
      const v = (await pluginInstalled(a.id)).plugins;
      setInstalled(normalizeInstalled(v));
      setInstalledRaw(rawText(v));
    } catch (e) {
      setInstalled(null);
      setInstalledRaw(e instanceof Error ? e.message : String(e));
    }
  };

  const loadMarkets = async () => {
    const a = agent();
    if (!a?.capabilities?.marketplaces) {
      setMarkets([]);
      return;
    }
    try {
      const rows = normalizeMarketplaces((await marketplaceList(a.id)).marketplaces) ?? [];
      setMarkets(rows.map((r) => r.name));
      if (!rows.some((r) => r.name === marketName())) setMarketName(rows[0]?.name ?? '');
    } catch {
      setMarkets([]);
    }
  };

  const loadCatalog = async () => {
    const a = agent();
    if (!a) return;
    setCatalog(null);
    setCatalogRaw(null);
    try {
      const v = (await pluginCatalog(a.id, a.capabilities?.marketplaces ? marketName() : undefined))
        .catalog;
      setCatalog(normalizeCatalog(v));
      setCatalogRaw(rawText(v));
    } catch (e) {
      setCatalogRaw(e instanceof Error ? e.message : String(e));
    }
  };

  createEffect(() => {
    agentId(); // re-run on agent switch
    setCatalog(null);
    setCatalogRaw(null);
    setSearch('');
    void loadInstalled();
    void loadMarkets();
  });

  const targetArgs = () => {
    if (scope() === 'project') {
      return { scope: 'project' as const, project_dir: projectDir() };
    }
    return { scope: 'user' as const };
  };

  const run = async (label: string, fn: () => Promise<unknown>, refresh = true) => {
    setBusy(label);
    try {
      await fn();
      props.notify('success', `${label} done`);
      if (refresh) await loadInstalled();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : `${label} failed`);
    } finally {
      setBusy(null);
    }
  };

  const install = (entry: CatalogEntry) => {
    const a = agent()!;
    if (a.capabilities?.marketplaces) {
      void run(`install ${entry.name}`, () =>
        pluginOp('install', {
          agent: a.id,
          plugin: entry.name,
          marketplace: marketName(),
          ...targetArgs(),
        }),
      );
    } else {
      void run(`install ${entry.name}`, () =>
        pluginOp('install', { agent: a.id, source: `npm:${entry.name}`, ...targetArgs() }),
      );
    }
  };

  const filtered = () => {
    const q = search().trim().toLowerCase();
    const all = catalog() ?? [];
    if (!q) return all;
    return all.filter(
      (e) => e.name.toLowerCase().includes(q) || e.description.toLowerCase().includes(q),
    );
  };

  return (
    <div class="settings-section">
      <h2>Plugins</h2>
      <p class="sub">Install plugins into the agents running in this container.</p>

      <div class="plug-agent-tabs">
        <For each={props.agents}>
          {(a) => (
            <button
              classList={{ 'is-active': agentId() === a.id }}
              disabled={!a.installed}
              title={a.installed ? a.label : `${a.label} is not installed`}
              onClick={() => setAgentId(a.id)}
            >
              {a.label}
            </button>
          )}
        </For>
      </div>

      <div class="plug-target">
        <span class="eyebrow">Install to</span>
        <label>
          <input type="radio" checked={scope() === 'user'} onInput={() => setScope('user')} />
          User
        </label>
        <label>
          <input type="radio" checked={scope() === 'project'} onInput={() => setScope('project')} />
          Project
        </label>
        <Show when={scope() === 'project'}>
          <select value={projectDir()} onInput={(e) => setProjectDir(e.currentTarget.value)}>
            <option value="">— pick a pane directory —</option>
            <For each={props.paneDirs()}>{(d) => <option value={d}>{d}</option>}</For>
          </select>
          <input
            class="plug-dir-input col-mono"
            placeholder="or type a path"
            value={projectDir()}
            onInput={(e) => setProjectDir(e.currentTarget.value)}
          />
        </Show>
      </div>

      <Card
        title="Installed"
        action={
          <Button size="sm" icon={RefreshCw} onClick={() => void loadInstalled()}>
            Refresh
          </Button>
        }
      >
        <Show
          when={installed()?.length}
          fallback={
            <Show
              when={installedRaw()}
              fallback={
                <p class="sub">Nothing installed{installed() ? '' : ' (or list unavailable)'}.</p>
              }
            >
              <pre class="plug-raw">{installedRaw()}</pre>
            </Show>
          }
        >
          <For each={installed()}>
            {(p) => (
              <div class="plug-row">
                <span class="plug-name col-mono">{p.name}</span>
                <Show when={p.marketplace}>
                  <span class="plug-sub">@{p.marketplace}</span>
                </Show>
                <Show when={p.scope}>
                  <Badge>{p.scope}</Badge>
                </Show>
                <Show when={p.enabled !== null}>
                  <Badge tone={p.enabled ? 'success' : 'neutral'} dot>
                    {p.enabled ? 'enabled' : 'disabled'}
                  </Badge>
                </Show>
                <span class="plug-actions">
                  <Show when={agent()?.capabilities?.enableDisable && p.marketplace}>
                    <Button
                      size="sm"
                      icon={p.enabled === false ? Power : PowerOff}
                      disabled={!!busy()}
                      onClick={() =>
                        void run(
                          p.enabled === false ? `enable ${p.name}` : `disable ${p.name}`,
                          () =>
                            pluginOp(p.enabled === false ? 'enable' : 'disable', {
                              agent: agentId(),
                              plugin: p.name,
                              marketplace: p.marketplace,
                              scope: 'user',
                            }),
                        )
                      }
                    >
                      {p.enabled === false ? 'Enable' : 'Disable'}
                    </Button>
                  </Show>
                  <Button
                    size="sm"
                    variant="danger"
                    icon={Trash2}
                    disabled={!!busy()}
                    onClick={() => {
                      const a = agent()!;
                      if (a.capabilities?.marketplaces) {
                        void run(`uninstall ${p.name}`, () =>
                          pluginOp('uninstall', {
                            agent: a.id,
                            plugin: p.name,
                            marketplace: p.marketplace,
                            scope: 'user',
                          }),
                        );
                      } else {
                        void run(`uninstall ${p.name}`, () =>
                          pluginOp('uninstall', {
                            agent: a.id,
                            source: p.name.includes(':') ? p.name : `npm:${p.name}`,
                            scope: 'user',
                          }),
                        );
                      }
                    }}
                  >
                    Uninstall
                  </Button>
                </span>
              </div>
            )}
          </For>
        </Show>
      </Card>

      <Card title="Browse">
        <div class="plug-browse-bar">
          <Show when={agent()?.capabilities?.marketplaces}>
            <select value={marketName()} onInput={(e) => setMarketName(e.currentTarget.value)}>
              <Show
                when={markets().length}
                fallback={<option value="">no marketplaces added</option>}
              >
                <For each={markets()}>{(m) => <option value={m}>{m}</option>}</For>
              </Show>
            </select>
          </Show>
          <Button size="sm" icon={Search} disabled={!!busy()} onClick={() => void loadCatalog()}>
            Load catalog
          </Button>
          <input
            class="plug-search col-mono"
            placeholder="filter…"
            value={search()}
            onInput={(e) => setSearch(e.currentTarget.value)}
          />
        </div>

        <Show when={agent() && !agent()!.capabilities?.marketplaces}>
          <div class="plug-source-row">
            <Input
              placeholder="npm:@scope/pkg · git:github.com/user/repo · https://…"
              value={source()}
              onInput={(e: InputEvent) => setSource((e.currentTarget as HTMLInputElement).value)}
            />
            <Button
              size="sm"
              variant="primary"
              icon={Download}
              disabled={!source().trim() || !!busy()}
              onClick={() =>
                void run(`install ${source()}`, () =>
                  pluginOp('install', {
                    agent: agentId(),
                    source: source().trim(),
                    ...targetArgs(),
                  }),
                )
              }
            >
              Install source
            </Button>
          </div>
        </Show>

        <Show when={catalog()}>
          <Show when={filtered().length} fallback={<p class="sub">No matching plugins.</p>}>
            <For each={filtered()}>
              {(e) => (
                <div class="plug-row">
                  <span class="plug-name col-mono">{e.name}</span>
                  <Show when={e.version}>
                    <span class="plug-sub">v{e.version}</span>
                  </Show>
                  <span class="plug-desc">{e.description}</span>
                  <span class="plug-actions">
                    <Button
                      size="sm"
                      variant="primary"
                      icon={Download}
                      disabled={!!busy()}
                      onClick={() => install(e)}
                    >
                      Install
                    </Button>
                  </span>
                </div>
              )}
            </For>
          </Show>
        </Show>
        <Show when={!catalog() && catalogRaw()}>
          <pre class="plug-raw">{catalogRaw()}</pre>
        </Show>
      </Card>

      <Show when={busy()}>
        <p class="sub plug-busy">Running: {busy()}…</p>
      </Show>
    </div>
  );
}
