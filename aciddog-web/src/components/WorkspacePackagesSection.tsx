import { createEffect, createMemo, createSignal, For, on, onCleanup, Show } from 'solid-js';
import {
  AlertTriangle,
  Box,
  Boxes,
  CheckCircle2,
  Download,
  GitBranch,
  RefreshCw,
  Search,
  Trash2,
} from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import { pkgAvailable, wsPackageAdd, wsPackageRemove, wsPackagesSync } from '../api/client';
import type { AvailablePackage, PackageDecl, Workspace } from '../api/types';
import { createValueEffect } from '../state/props';
import type { SessionStore } from '../state/session';
import type { Notify } from './taskman/notify';

export default function WorkspacePackagesSection(props: {
  session: SessionStore;
  workspace: Workspace;
  notify: Notify;
}) {
  const [catalog, setCatalog] = createSignal<AvailablePackage[]>([]);
  const [catalogError, setCatalogError] = createSignal('');
  const [loadingCatalog, setLoadingCatalog] = createSignal(true);
  const [searchingCatalog, setSearchingCatalog] = createSignal(false);
  const [search, setSearch] = createSignal('');
  const [selectedPackage, setSelectedPackage] = createSignal('');
  const [selectedTarget, setSelectedTarget] = createSignal('');
  const [busy, setBusy] = createSignal<string | null>(null);

  const packageKey = (pkg: AvailablePackage) => `${pkg.repo}/${pkg.name}`;
  const declaredNames = createMemo(() => new Set(props.workspace.packages.map((pkg) => pkg.name)));
  const available = createMemo(() => {
    return catalog()
      .filter((pkg) => !declaredNames().has(pkg.name))
      .sort((a, b) => packageKey(a).localeCompare(packageKey(b)));
  });
  const chosenPackage = () =>
    catalog().find((pkg) => packageKey(pkg) === selectedPackage()) ?? null;

  let catalogRequest = 0;
  let searchTimer: number | undefined;

  async function loadCatalog(term: string, initial = false) {
    const request = ++catalogRequest;
    if (initial) setLoadingCatalog(true);
    else setSearchingCatalog(true);
    setCatalogError('');
    try {
      const results = await pkgAvailable(term.trim() || undefined);
      if (request !== catalogRequest) return;
      setCatalog(results);
    } catch (error) {
      if (request !== catalogRequest) return;
      setCatalog([]);
      setCatalogError(error instanceof Error ? error.message : String(error));
    } finally {
      if (request === catalogRequest) {
        setLoadingCatalog(false);
        setSearchingCatalog(false);
      }
    }
  }

  // Guarded on the id's value: a background /api/state refresh must not wipe
  // the search term or the package/target selection (see state/props.ts).
  createValueEffect(
    () => props.workspace.id,
    () => {
      setSearch('');
      setSelectedPackage('');
      setSelectedTarget('');
      void loadCatalog('', true);
    },
  );
  onCleanup(() => {
    if (searchTimer !== undefined) window.clearTimeout(searchTimer);
    catalogRequest += 1;
  });

  createEffect(
    on(
      search,
      (term) => {
        if (searchTimer !== undefined) window.clearTimeout(searchTimer);
        setSearchingCatalog(true);
        searchTimer = window.setTimeout(() => void loadCatalog(term), 250);
      },
      { defer: true },
    ),
  );

  createEffect(() => {
    const repoNames = props.workspace.repos.map((repo) => repo.name);
    if (selectedTarget() && !repoNames.includes(selectedTarget())) setSelectedTarget('');
  });

  async function run(label: string, action: () => Promise<unknown>, success: string) {
    if (busy()) return false;
    setBusy(label);
    try {
      await action();
      props.notify('success', success);
      await props.session.refresh();
      return true;
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
      return false;
    } finally {
      setBusy(null);
    }
  }

  async function install() {
    const pkg = chosenPackage();
    if (!pkg) return;
    const workspaceId = props.workspace.id;
    const target = selectedTarget();
    const ok = await run(
      `install:${pkg.name}`,
      () =>
        wsPackageAdd(workspaceId, {
          name: pkg.name,
          repo: pkg.repo,
          ...(target ? { into: target } : {}),
          worktrees: true,
          git_exclude: true,
        }),
      `Installed ${pkg.name} ${target ? `in ${target}` : 'workspace-wide'}`,
    );
    if (ok) {
      setSelectedPackage('');
      setSearch('');
    }
  }

  async function movePackage(pkg: PackageDecl, target: string) {
    const previous = pkg.into ?? '';
    if (target === previous) return true;
    const workspaceId = props.workspace.id;
    return run(
      `move:${pkg.name}`,
      () =>
        wsPackageAdd(workspaceId, {
          name: pkg.name,
          ...(pkg.repo ? { repo: pkg.repo } : {}),
          ...(pkg.version ? { version: pkg.version } : {}),
          ...(target ? { into: target } : {}),
          worktrees: true,
          git_exclude: pkg.git_exclude,
        }),
      target ? `Moved ${pkg.name} into ${target}` : `Converted ${pkg.name} to workspace-wide`,
    );
  }

  function uninstall(pkg: PackageDecl) {
    const workspaceId = props.workspace.id;
    void run(
      `remove:${pkg.name}`,
      () => wsPackageRemove(workspaceId, pkg.name),
      `Uninstalled ${pkg.name}`,
    );
  }

  const syncStatus = () => props.workspace.pkg_sync ?? null;

  return (
    <div class="ws-settings-section ws-packages-section">
      <div class="ws-settings-section-head">
        <div>
          <h2>Packages</h2>
          <p class="ws-settings-hint">
            Install once for the whole workspace, or bind a package to one repository and all of its
            worktrees.
          </p>
        </div>
        <div class="ws-package-head-actions">
          <Show when={syncStatus()} keyed>
            {(status) => (
              <span class="ws-package-sync-state" title={status.error ?? undefined}>
                <Badge
                  tone={
                    status.status === 'ok'
                      ? 'success'
                      : status.status === 'error'
                        ? 'danger'
                        : 'info'
                  }
                >
                  {status.status === 'error' ? 'sync failed' : `sync ${status.status}`}
                </Badge>
              </span>
            )}
          </Show>
          <Button
            size="sm"
            variant="ghost"
            icon={RefreshCw}
            disabled={busy() !== null}
            onClick={() => {
              const workspaceId = props.workspace.id;
              void run('sync', () => wsPackagesSync(workspaceId), 'Workspace packages synced');
            }}
          >
            Sync packages
          </Button>
        </div>
      </div>

      <Show
        when={props.workspace.packages.length > 0}
        fallback={
          <div class="ws-package-empty">
            <Boxes size={20} strokeWidth={1.4} />
            <div>
              <strong>No workspace packages yet</strong>
              <span>Choose one from the package catalog below.</span>
            </div>
          </div>
        }
      >
        <div class="ws-package-list" aria-label="Installed workspace packages">
          <For each={props.workspace.packages}>
            {(pkg) => (
              <div class="ws-package-row">
                <span class="ws-package-mark">
                  <Box size={16} strokeWidth={1.6} />
                </span>
                <div class="ws-package-identity">
                  <strong>{pkg.name}</strong>
                  <span>{pkg.repo ? `${pkg.repo}/${pkg.name}` : pkg.name}</span>
                </div>
                <div class="ws-package-destination">
                  <span class="ws-package-destination-icon">
                    {pkg.into ? <GitBranch size={14} /> : <CheckCircle2 size={14} />}
                  </span>
                  <label>
                    <span>Destination</span>
                    <select
                      aria-label={`Destination for ${pkg.name}`}
                      value={pkg.into ?? ''}
                      disabled={busy() !== null}
                      onInput={(event) => {
                        const select = event.currentTarget;
                        const previous = pkg.into ?? '';
                        void movePackage(pkg, select.value).then((moved) => {
                          if (!moved) select.value = previous;
                        });
                      }}
                    >
                      <option value="">Workspace-wide</option>
                      <For each={props.workspace.repos}>
                        {(repo) => <option value={repo.name}>Repository · {repo.name}</option>}
                      </For>
                    </select>
                  </label>
                  <Show when={pkg.into}>
                    <Badge tone="neutral">+ worktrees</Badge>
                  </Show>
                </div>
                <Button
                  size="sm"
                  variant="ghost"
                  icon={Trash2}
                  disabled={busy() !== null}
                  onClick={() => uninstall(pkg)}
                >
                  Uninstall
                </Button>
              </div>
            )}
          </For>
        </div>
      </Show>

      <div class="ws-package-add">
        <div class="ws-package-add-title">
          <Download size={15} />
          <span>Install from catalog</span>
        </div>
        <Show
          when={!loadingCatalog()}
          fallback={<div class="ws-package-catalog-note">Loading package catalog…</div>}
        >
          <Show
            when={!catalogError()}
            fallback={
              <div class="ws-package-catalog-error">
                <AlertTriangle size={15} />
                <span>{catalogError()}</span>
                <Button size="sm" variant="ghost" onClick={() => void loadCatalog(search(), true)}>
                  Retry
                </Button>
              </div>
            }
          >
            <div class="ws-package-add-controls">
              <label class="ws-package-search">
                <span>Find a package</span>
                <span class="ws-package-search-input">
                  <Search size={14} />
                  <input
                    aria-label="Search package catalog"
                    placeholder="Search package repositories…"
                    value={search()}
                    onInput={(event) => {
                      setSearch(event.currentTarget.value);
                      setSelectedPackage('');
                    }}
                  />
                </span>
              </label>
              <label>
                <span>Package</span>
                <select
                  aria-label="Package"
                  value={selectedPackage()}
                  disabled={available().length === 0 || searchingCatalog() || busy() !== null}
                  onInput={(event) => setSelectedPackage(event.currentTarget.value)}
                >
                  <option value="">
                    {available().length === 0 ? 'No matching packages' : 'Choose a package…'}
                  </option>
                  <For each={available()}>
                    {(pkg) => (
                      <option value={packageKey(pkg)}>
                        {packageKey(pkg)}
                        {pkg.external ? ' · external' : ''}
                      </option>
                    )}
                  </For>
                </select>
              </label>
              <label>
                <span>Install to</span>
                <select
                  aria-label="Install destination"
                  value={selectedTarget()}
                  disabled={busy() !== null}
                  onInput={(event) => setSelectedTarget(event.currentTarget.value)}
                >
                  <option value="">Workspace-wide</option>
                  <For each={props.workspace.repos}>
                    {(repo) => <option value={repo.name}>Repository · {repo.name}</option>}
                  </For>
                </select>
              </label>
              <Button
                size="sm"
                icon={Download}
                disabled={!chosenPackage() || busy() !== null}
                onClick={() => void install()}
              >
                {busy()?.startsWith('install:') ? 'Installing…' : 'Install'}
              </Button>
            </div>
            <Show when={searchingCatalog()}>
              <div class="ws-package-catalog-note">Searching package repositories…</div>
            </Show>
            <Show when={!loadingCatalog() && !searchingCatalog() && catalog().length === 0}>
              <div class="ws-package-catalog-note">
                {search().trim()
                  ? 'No repository packages match this search.'
                  : 'No packages are available. Add or refresh a package repository in global settings.'}
              </div>
            </Show>
          </Show>
        </Show>
      </div>
    </div>
  );
}
