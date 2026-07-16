import { createEffect, createSignal, For, Show } from 'solid-js';
import { GitBranch, RefreshCw, Trash2, Upload } from 'lucide-solid';

import { Badge, Button, Card } from '@forge/ui';
import {
  pkgDeploy,
  pkgInstall,
  pkgInstalled,
  pkgRemove,
  pkgStatus,
  pkgUpdate,
  submanAccounts,
  wsPackageAdd,
  wsPackageRemove,
  wsPackagesSync,
} from '../../api/client';
import {
  PKG_SUB_HARNESSES,
  PKG_SUB_PROVIDER,
  type AvailablePackage,
  type InstalledPackage,
  type PkgStatusEntry,
  type PkgTarget,
  type SubmanAccount,
  type Workspace,
} from '../../api/types';
import { createResourceList } from '../../state/resourceList';
import type { SessionStore } from '../../state/session';
import PackageAuthoring from './PackageAuthoring';
import PackageInstallModal, { type PackageInstallChoice } from './PackageInstallModal';
import PromoteModal from './PromoteModal';

// Settings → Packages → Packages: install/deploy aciddog packages at Global
// (user), Workspace (project — the workspace root, a repo checkout, or a
// custom dir) or Subscription (a harness+account overlay) scope. Workspace
// installs are declarative: they edit the workspace.wcl package list, which
// the bridge converges (boot, edits, worktree creation, manual sync).
// Settings precedence at runtime: Global < Subscription < Workspace.
export default function PackagesPanel(props: {
  session: SessionStore;
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const state = props.session.state;
  const [view, setView] = createSignal<'installed' | 'build'>('installed');

  // --- target selection -----------------------------------------------------
  const [scope, setScope] = createSignal<'global' | 'workspace' | 'sub'>('global');
  const [wsId, setWsId] = createSignal<string>('');
  // '' = workspace root; otherwise a repo name (deploys into its checkout).
  const [wsRepo, setWsRepo] = createSignal<string>('');
  const [dirOverride, setDirOverride] = createSignal('');
  const [subHarness, setSubHarness] = createSignal<string>('claude');
  const [subAccount, setSubAccount] = createSignal<string>('');
  const accounts = createResourceList<SubmanAccount>(submanAccounts);
  let accountsRequested = false;

  const workspace = (): Workspace | undefined =>
    state.workspaces.find((w) => w.id === wsId()) ??
    state.workspaces.find((w) => w.id === state.activeWorkspaceId) ??
    state.workspaces[0];

  const workspaceRoot = () => {
    const override = dirOverride().trim();
    if (override) return override;
    const ws = workspace();
    if (!ws) return '';
    return wsRepo() ? `${ws.root}/${wsRepo()}` : ws.root;
  };

  const subAccounts = () =>
    accounts.items().filter((a) => a.provider === PKG_SUB_PROVIDER[subHarness()]);

  // Lazily fetch accounts the first time the Subscription target is picked.
  createEffect(() => {
    if (scope() === 'sub' && !accountsRequested) {
      accountsRequested = true;
      void accounts.reload();
    }
  });
  // Keep the account choice valid for the picked harness.
  createEffect(() => {
    const names = subAccounts().map((a) => a.name);
    if (!names.includes(subAccount())) setSubAccount(names[0] ?? '');
  });

  const target = (): PkgTarget => {
    switch (scope()) {
      case 'global':
        return { scope: 'user' };
      case 'workspace':
        return { scope: 'project', workspace_root: workspaceRoot() };
      case 'sub':
        return { scope: 'sub', harness: subHarness(), account: subAccount() };
    }
  };
  // Sub scope needs an account before any request makes sense.
  const targetReady = () => scope() !== 'sub' || subAccount() !== '';

  // Workspace installs are declarative (edit workspace.wcl + converge) when
  // pointed at a known workspace; a custom dir stays imperative.
  const declarative = () => scope() === 'workspace' && !dirOverride().trim() && !!workspace();
  const declFor = (name: string) => workspace()?.packages.find((p) => p.name === name);

  // --- installed list + drift status ----------------------------------------
  const [installed, setInstalled] = createSignal<InstalledPackage[]>([]);
  const [statuses, setStatuses] = createSignal<Record<string, PkgStatusEntry>>({});
  const [loadingInstalled, setLoadingInstalled] = createSignal(false);
  const [busy, setBusy] = createSignal<string | null>(null);
  const [promoting, setPromoting] = createSignal<PkgStatusEntry | null>(null);
  const [installing, setInstalling] = createSignal<AvailablePackage | null>(null);

  async function loadInstalled() {
    if (!targetReady()) {
      setInstalled([]);
      setStatuses({});
      return;
    }
    setLoadingInstalled(true);
    try {
      setInstalled(await pkgInstalled(target()));
    } catch (e) {
      setInstalled([]);
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setLoadingInstalled(false);
    }
    // Drift status is best-effort: a failure must not blank the list.
    try {
      const entries = await pkgStatus(target());
      setStatuses(Object.fromEntries(entries.map((s) => [s.name, s])));
    } catch {
      setStatuses({});
    }
  }
  // Re-fetch whenever the effective target changes.
  createEffect(() => {
    target(); // track scope/workspace/repo/override/harness/account
    void loadInstalled();
  });

  async function run(label: string, fn: () => Promise<unknown>, ok: string) {
    setBusy(label);
    try {
      await fn();
      props.notify('success', ok);
      await loadInstalled();
      return true;
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setBusy(null);
    }
  }

  function installPkg(p: AvailablePackage, choice: PackageInstallChoice): Promise<boolean> {
    if (choice.kind === 'workspace') {
      const ws = state.workspaces.find((row) => row.id === choice.workspaceId);
      if (!ws) {
        props.notify('danger', 'The selected workspace no longer exists');
        return Promise.resolve(false);
      }
      return run(
        p.name,
        () =>
          wsPackageAdd(ws.id, {
            name: p.name,
            repo: p.repo,
            ...(choice.into ? { into: choice.into } : {}),
          }),
        `Declared + installed ${p.name} in ${ws.name}`,
      );
    }
    if (choice.kind === 'subscription') {
      return run(
        p.name,
        () =>
          pkgInstall(`${p.repo}/${p.name}`, {
            scope: 'sub',
            harness: choice.harness,
            account: choice.account,
          }),
        `Installed ${p.name} for ${choice.harness}/${choice.account}`,
      );
    }
    if (choice.kind === 'harness') {
      return run(
        p.name,
        () => pkgInstall(`${p.repo}/${p.name}`, { scope: 'user' }, { harnesses: [choice.harness] }),
        `Installed ${p.name} for ${choice.harness}`,
      );
    }
    return run(
      p.name,
      () => pkgInstall(`${p.repo}/${p.name}`, { scope: 'user' }),
      `Installed ${p.name} globally`,
    );
  }

  function removePkg(p: InstalledPackage) {
    if (declarative() && declFor(p.name)) {
      const ws = workspace()!;
      return run(
        p.name,
        () => wsPackageRemove(ws.id, p.name),
        `Uninstalled ${p.name} from ${ws.name}`,
      );
    }
    return run(p.name, () => pkgRemove(p.name, target()), `Uninstalled ${p.name}`);
  }

  // Declared in workspace.wcl but not (yet) installed — sync pending/failed.
  const declaredMissing = () =>
    declarative()
      ? (workspace()?.packages ?? []).filter((d) => !installed().some((p) => p.name === d.name))
      : [];

  const scopeLabel = () => {
    switch (scope()) {
      case 'global':
        return 'Global';
      case 'workspace':
        return wsRepo() ? `Workspace · ${wsRepo()}` : 'Workspace';
      case 'sub':
        return `${subHarness()}/${subAccount() || '—'}`;
    }
  };

  const syncBadge = () => workspace()?.pkg_sync ?? null;

  return (
    <div class="settings-section">
      <h2>Packages</h2>
      <p class="sub">
        Skills, agents, commands, MCP servers and settings, deployed into each harness's native
        layout by aciddog-pkg. Settings precedence: Global &lt; Subscription &lt; Workspace.
      </p>

      <div class="pkg-page-switch" role="tablist" aria-label="Package view">
        <button
          type="button"
          classList={{ 'is-active': view() === 'installed' }}
          onClick={() => setView('installed')}
        >
          Installed
        </button>
        <button
          type="button"
          classList={{ 'is-active': view() === 'build' }}
          onClick={() => setView('build')}
        >
          Build packages
        </button>
      </div>

      <div classList={{ 'pkg-view-hidden': view() !== 'installed' }}>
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
          <label>
            <input
              type="radio"
              name="pkg-scope"
              checked={scope() === 'sub'}
              onInput={() => setScope('sub')}
            />
            Subscription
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
            <select value={wsRepo()} onInput={(e) => setWsRepo(e.currentTarget.value)}>
              <option value="">workspace root</option>
              <For each={workspace()?.repos ?? []}>
                {(r) => <option value={r.name}>repo: {r.name} (+ worktrees)</option>}
              </For>
            </select>
            <input
              class="plug-dir-input"
              placeholder="Directory override (optional, e.g. a worktree)"
              value={dirOverride()}
              onInput={(e) => setDirOverride(e.currentTarget.value)}
            />
          </Show>
          <Show when={scope() === 'sub'}>
            <select value={subHarness()} onInput={(e) => setSubHarness(e.currentTarget.value)}>
              <For each={[...PKG_SUB_HARNESSES]}>{(h) => <option value={h}>{h}</option>}</For>
            </select>
            <Show
              when={subAccounts().length > 0}
              fallback={
                <span class="sub">
                  {accounts.error()
                    ? `Couldn't load accounts: ${accounts.error()}`
                    : `No ${PKG_SUB_PROVIDER[subHarness()]} accounts — add one in Settings → Accounts.`}
                </span>
              }
            >
              <select value={subAccount()} onInput={(e) => setSubAccount(e.currentTarget.value)}>
                <For each={subAccounts()}>{(a) => <option value={a.name}>{a.name}</option>}</For>
              </select>
            </Show>
          </Show>
        </div>

        <Card
          title={`Installed — ${scopeLabel()}`}
          padded={false}
          action={
            <span class="plug-actions">
              <Show when={declarative()}>
                <Show when={syncBadge()} keyed>
                  {(s) => (
                    <span title={s.error ?? undefined}>
                      <Badge
                        tone={
                          s.status === 'ok' ? 'success' : s.status === 'error' ? 'danger' : 'info'
                        }
                      >
                        sync {s.status}
                      </Badge>
                    </span>
                  )}
                </Show>
                <Button
                  variant="ghost"
                  size="sm"
                  icon={RefreshCw}
                  disabled={busy() !== null}
                  onClick={() =>
                    void run('sync', () => wsPackagesSync(workspace()!.id), 'Packages synced')
                  }
                >
                  Sync packages
                </Button>
              </Show>
              <Button
                variant="ghost"
                size="sm"
                icon={RefreshCw}
                disabled={busy() !== null}
                onClick={() =>
                  void run('update-all', () => pkgUpdate(target()), 'Packages updated')
                }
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
            <Show when={targetReady()} fallback={<p class="sub plug-busy">Pick an account.</p>}>
              <Show
                when={installed().length > 0 || declaredMissing().length > 0}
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
                          <td>
                            {p.name}{' '}
                            <Show when={declFor(p.name)}>
                              <Badge tone="accent">declared</Badge>
                            </Show>
                            <Show when={statuses()[p.name]?.state === 'modified'}>
                              <span
                                title={statuses()
                                  [p.name]!.changes.map((c) => `${c.kind} ${c.src ?? c.dest}`)
                                  .join('\n')}
                              >
                                <Badge tone="warning">
                                  modified · {statuses()[p.name]!.changes.length}
                                </Badge>
                              </span>
                            </Show>
                            <Show when={statuses()[p.name]?.state === 'stale_deploy'}>
                              <Badge tone="neutral">redeploy needed</Badge>
                            </Show>
                          </td>
                          <td class="col-mono">{p.version}</td>
                          <td class="col-mono">{p.rev.slice(0, 12)}</td>
                          <td>
                            <Show
                              when={p.deployed.length > 0}
                              fallback={<Badge tone="neutral">not deployed</Badge>}
                            >
                              <For each={p.deployed}>
                                {(h) => <Badge tone="success">{h}</Badge>}
                              </For>
                            </Show>
                          </td>
                          <td>
                            <span class="plug-actions">
                              <Show when={statuses()[p.name]?.state === 'modified'}>
                                <Button
                                  size="sm"
                                  variant="ghost"
                                  icon={GitBranch}
                                  disabled={busy() !== null}
                                  onClick={() => setPromoting(statuses()[p.name] ?? null)}
                                >
                                  Push upstream
                                </Button>
                              </Show>
                              <Show when={p.deployed.length === 0}>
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
                                onClick={() => void removePkg(p)}
                              >
                                Uninstall
                              </Button>
                            </span>
                          </td>
                        </tr>
                      )}
                    </For>
                    <For each={declaredMissing()}>
                      {(d) => (
                        <tr>
                          <td>
                            {d.name} <Badge tone="accent">declared</Badge>{' '}
                            <Badge tone="neutral">not installed — sync pending</Badge>
                          </td>
                          <td class="col-mono">{d.version ?? '—'}</td>
                          <td class="col-mono">—</td>
                          <td />
                          <td>
                            <span class="plug-actions">
                              <Button
                                size="sm"
                                variant="ghost"
                                icon={Trash2}
                                disabled={busy() !== null}
                                onClick={() =>
                                  void run(
                                    d.name,
                                    () => wsPackageRemove(workspace()!.id, d.name),
                                    `Removed ${d.name}`,
                                  )
                                }
                              >
                                Remove declaration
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
          </Show>
        </Card>
      </div>

      <Show when={view() === 'build'}>
        <PackageAuthoring
          installed={installed}
          busy={busy}
          onInstall={setInstalling}
          onPushed={() => void loadInstalled()}
          notify={props.notify}
        />
      </Show>

      <Show when={promoting()} keyed>
        {(s) => (
          <PromoteModal
            target={target()}
            status={s}
            onClose={() => setPromoting(null)}
            onPromoted={() => void loadInstalled()}
            notify={props.notify}
          />
        )}
      </Show>

      <Show when={installing()} keyed>
        {(pkg) => (
          <PackageInstallModal
            pkg={pkg}
            workspaces={state.workspaces}
            activeWorkspaceId={state.activeWorkspaceId}
            onClose={() => setInstalling(null)}
            onInstall={(choice) => installPkg(pkg, choice)}
          />
        )}
      </Show>
    </div>
  );
}
