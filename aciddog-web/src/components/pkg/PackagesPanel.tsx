import { createEffect, createSignal, For, Show } from 'solid-js';
import { Download, Info, RefreshCw, Search, Trash2, Upload, X } from 'lucide-solid';

import { Badge, Button, Card } from '@forge/ui';
import {
  pkgAvailable,
  pkgDeploy,
  pkgInfo,
  pkgInstall,
  pkgInstalled,
  pkgRemove,
  pkgUndeploy,
  pkgUpdate,
} from '../../api/client';
import type { AvailablePackage, InstalledPackage, PackageInfo, PkgTarget } from '../../api/types';
import type { SessionStore } from '../../state/session';

// Settings → Packages → Packages: install/deploy aciddog packages at Global
// (user) or Workspace (project) scope. Workspace scope targets the selected
// workspace's root directory; the free-text field overrides it.
export default function PackagesPanel(props: {
  session: SessionStore;
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const state = props.session.state;

  // --- scope selection ------------------------------------------------------
  const [scope, setScope] = createSignal<'global' | 'workspace'>('global');
  const [wsId, setWsId] = createSignal<string>('');
  const [dirOverride, setDirOverride] = createSignal('');

  const workspaceRoot = () => {
    const override = dirOverride().trim();
    if (override) return override;
    const ws =
      state.workspaces.find((w) => w.id === wsId()) ??
      state.workspaces.find((w) => w.id === state.activeWorkspaceId) ??
      state.workspaces[0];
    return ws?.root ?? '';
  };

  const target = (): PkgTarget =>
    scope() === 'global'
      ? { scope: 'user' }
      : { scope: 'project', workspace_root: workspaceRoot() };

  // --- installed list -------------------------------------------------------
  const [installed, setInstalled] = createSignal<InstalledPackage[]>([]);
  const [loadingInstalled, setLoadingInstalled] = createSignal(false);
  const [busy, setBusy] = createSignal<string | null>(null);

  async function loadInstalled() {
    setLoadingInstalled(true);
    try {
      setInstalled(await pkgInstalled(target()));
    } catch (e) {
      setInstalled([]);
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setLoadingInstalled(false);
    }
  }
  // Re-fetch whenever the effective target changes.
  createEffect(() => {
    target(); // track scope/workspace/override
    void loadInstalled();
  });

  async function run(label: string, fn: () => Promise<unknown>, ok: string) {
    setBusy(label);
    try {
      await fn();
      props.notify('success', ok);
      await loadInstalled();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  }

  // --- browse / search ------------------------------------------------------
  const [term, setTerm] = createSignal('');
  const [results, setResults] = createSignal<AvailablePackage[] | null>(null);
  const [searching, setSearching] = createSignal(false);
  const [detail, setDetail] = createSignal<PackageInfo | null>(null);

  async function browse() {
    setSearching(true);
    setDetail(null);
    try {
      setResults(await pkgAvailable(term().trim() || undefined));
    } catch (e) {
      setResults([]);
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setSearching(false);
    }
  }

  async function showInfo(spec: string) {
    try {
      setDetail(await pkgInfo(spec));
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  }

  const scopeLabel = () => (scope() === 'global' ? 'Global' : 'Workspace');

  return (
    <div class="settings-section">
      <h2>Packages</h2>
      <p class="sub">
        Skills, agents, commands, MCP servers and settings, deployed into each harness's native
        layout by aciddog-pkg.
      </p>

      <div class="plug-target">
        <label>
          <input
            type="radio"
            name="pkg-scope"
            checked={scope() === 'global'}
            onInput={() => setScope('global')}
          />
          Global (your home directory)
        </label>
        <label>
          <input
            type="radio"
            name="pkg-scope"
            checked={scope() === 'workspace'}
            onInput={() => setScope('workspace')}
          />
          Workspace
        </label>
        <Show when={scope() === 'workspace'}>
          <select value={wsId()} onInput={(e) => setWsId(e.currentTarget.value)}>
            <For each={state.workspaces}>
              {(w) => (
                <option value={w.id} selected={w.id === (wsId() || state.activeWorkspaceId)}>
                  {w.name} — {w.root}
                </option>
              )}
            </For>
          </select>
          <input
            class="plug-dir-input"
            placeholder="Directory override (optional)"
            value={dirOverride()}
            onInput={(e) => setDirOverride(e.currentTarget.value)}
          />
        </Show>
      </div>

      <Card
        title={`Installed — ${scopeLabel()}`}
        padded={false}
        action={
          <span class="plug-actions">
            <Button
              variant="ghost"
              size="sm"
              icon={RefreshCw}
              disabled={busy() !== null}
              onClick={() => void run('update-all', () => pkgUpdate(target()), 'Packages updated')}
            >
              Update all
            </Button>
            <Button
              variant="ghost"
              size="sm"
              icon={RefreshCw}
              disabled={loadingInstalled()}
              onClick={() => void loadInstalled()}
            >
              Refresh
            </Button>
          </span>
        }
      >
        <Show when={!loadingInstalled()} fallback={<p class="sub plug-busy">Loading…</p>}>
          <Show
            when={installed().length > 0}
            fallback={<p class="sub plug-busy">No packages installed at this scope.</p>}
          >
            <table class="ftable">
              <thead>
                <tr>
                  <th>Package</th>
                  <th>Version</th>
                  <th>Revision</th>
                  <th>Deployed to</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                <For each={installed()}>
                  {(p) => (
                    <tr>
                      <td>{p.name}</td>
                      <td class="col-mono">{p.version}</td>
                      <td class="col-mono">{p.rev.slice(0, 12)}</td>
                      <td>
                        <Show
                          when={p.deployed.length > 0}
                          fallback={<Badge tone="neutral">not deployed</Badge>}
                        >
                          <For each={p.deployed}>{(h) => <Badge tone="success">{h}</Badge>}</For>
                        </Show>
                      </td>
                      <td>
                        <span class="plug-actions">
                          <Show
                            when={p.deployed.length > 0}
                            fallback={
                              <Button
                                size="sm"
                                variant="ghost"
                                icon={Upload}
                                disabled={busy() !== null}
                                onClick={() =>
                                  void run(
                                    p.name,
                                    () => pkgDeploy(target(), [p.name]),
                                    `Deployed ${p.name}`,
                                  )
                                }
                              >
                                Deploy
                              </Button>
                            }
                          >
                            <Button
                              size="sm"
                              variant="ghost"
                              icon={X}
                              disabled={busy() !== null}
                              onClick={() =>
                                void run(
                                  p.name,
                                  () => pkgUndeploy(target(), [p.name]),
                                  `Undeployed ${p.name}`,
                                )
                              }
                            >
                              Undeploy
                            </Button>
                          </Show>
                          <Button
                            size="sm"
                            variant="ghost"
                            icon={RefreshCw}
                            disabled={busy() !== null}
                            onClick={() =>
                              void run(
                                p.name,
                                () => pkgUpdate(target(), [p.name]),
                                `Updated ${p.name}`,
                              )
                            }
                          >
                            Update
                          </Button>
                          <Button
                            size="sm"
                            variant="ghost"
                            icon={Trash2}
                            disabled={busy() !== null}
                            onClick={() =>
                              void run(
                                p.name,
                                () => pkgRemove(p.name, target()),
                                `Removed ${p.name}`,
                              )
                            }
                          >
                            Remove
                          </Button>
                        </span>
                      </td>
                    </tr>
                  )}
                </For>
              </tbody>
            </table>
          </Show>
        </Show>
      </Card>

      <Card title="Browse packages">
        <form
          class="plug-browse-bar"
          onSubmit={(e) => {
            e.preventDefault();
            void browse();
          }}
        >
          <input
            class="plug-search"
            placeholder="Search packages (empty = everything)"
            value={term()}
            onInput={(e) => setTerm(e.currentTarget.value)}
          />
          <Button size="sm" icon={Search} type="submit" disabled={searching()}>
            {searching() ? 'Searching…' : 'Search'}
          </Button>
        </form>

        <Show when={results()}>
          <Show
            when={(results() ?? []).length > 0}
            fallback={<p class="sub plug-busy">No packages found.</p>}
          >
            <For each={results() ?? []}>
              {(p) => (
                <div class="plug-row">
                  <span class="plug-name">
                    {p.repo}/{p.name}
                  </span>
                  <Show when={p.external}>
                    <Badge tone="info">external</Badge>
                  </Show>
                  <span class="plug-actions">
                    <Button
                      size="sm"
                      variant="ghost"
                      icon={Info}
                      onClick={() => void showInfo(`${p.repo}/${p.name}`)}
                    >
                      Info
                    </Button>
                    <Button
                      size="sm"
                      icon={Download}
                      disabled={busy() !== null}
                      onClick={() =>
                        void run(
                          p.name,
                          () => pkgInstall(`${p.repo}/${p.name}`, target()),
                          `Installed ${p.name} (${scopeLabel()})`,
                        )
                      }
                    >
                      {busy() === p.name ? 'Installing…' : 'Install'}
                    </Button>
                  </span>
                </div>
              )}
            </For>
          </Show>
        </Show>

        <Show when={detail()} keyed>
          {(d) => (
            <div class="plug-raw" style={{ 'margin-top': '10px' }}>
              <strong>
                {d.name} {d.version}
              </strong>{' '}
              — {d.description}
              {'\n'}repo: {d.repo} rev: {d.rev.slice(0, 12)}
              <Show when={d.skills.length}>{`\nskills: ${d.skills.join(', ')}`}</Show>
              <Show when={d.agents.length}>{`\nagents: ${d.agents.join(', ')}`}</Show>
              <Show when={d.commands.length}>{`\ncommands: ${d.commands.join(', ')}`}</Show>
              <Show when={d.mcps.length}>{`\nmcp: ${d.mcps.join(', ')}`}</Show>
              <Show when={d.hooks.length}>{`\nhooks: ${d.hooks.join(', ')}`}</Show>
              <Show when={d.settings.length}>{`\nsettings: ${d.settings.join(', ')}`}</Show>
              <Show when={d.depends.length}>
                {`\ndepends: ${d.depends.map((x) => x.pkg).join(', ')}`}
              </Show>
            </div>
          )}
        </Show>
      </Card>
    </div>
  );
}
