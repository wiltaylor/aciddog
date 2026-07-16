import { createMemo, createSignal, For, onMount, Show } from 'solid-js';
import {
  Bot,
  Box,
  Braces,
  ChevronRight,
  Code2,
  Download,
  File,
  FileCode2,
  FilePlus2,
  Folder,
  FolderPlus,
  GitBranch,
  MoreHorizontal,
  PackagePlus,
  Plus,
  RefreshCw,
  RotateCcw,
  Save,
  Settings2,
  Sparkles,
  Trash2,
  UploadCloud,
  X,
} from 'lucide-solid';

import { Badge, Button, Card } from '@forge/ui';
import { CodeEdit } from '../FileBrowser';
import {
  pkgDraftEnsure,
  pkgDraftItemDelete,
  pkgDraftItemRead,
  pkgDraftItemSave,
  pkgDraftPackageDelete,
  pkgDraftPackageSave,
  pkgDraftRepos,
  pkgDraftReset,
  pkgDraftSkillFileRead,
  pkgDraftSkillFileSave,
  pkgDraftSkillFolderCreate,
  pkgDraftSkillPathDelete,
  pkgDraftSkillTree,
  pkgDraftTree,
  pkgRepoRemove,
} from '../../api/client';
import { PKG_HOOK_EVENTS } from '../../api/types';
import type {
  AvailablePackage,
  InstalledPackage,
  PkgDraftItem,
  PkgDraftItemContent,
  PkgDraftItemKind,
  PkgDraftPackage,
  PkgDraftRepo,
  PkgDraftTree,
  PkgSkillEntry,
} from '../../api/types';
import DraftNewModal from './DraftNewModal';
import DraftPushModal from './DraftPushModal';
import RepoCreateModal from './RepoCreateModal';

type ItemSelection = {
  kind: PkgDraftItemKind;
  name: string;
  scope?: string;
  label: string;
};

const GROUPS: Array<{
  key: keyof PkgDraftPackage;
  kind: PkgDraftItemKind;
  label: string;
  icon: typeof Sparkles;
}> = [
  { key: 'skills', kind: 'skill', label: 'Skills', icon: Sparkles },
  { key: 'agents', kind: 'agent', label: 'Agents', icon: Bot },
  { key: 'commands', kind: 'command', label: 'Commands', icon: Code2 },
  { key: 'hooks', kind: 'hook', label: 'Hooks', icon: FileCode2 },
  { key: 'settings', kind: 'settings', label: 'Settings', icon: Settings2 },
];

export default function PackageAuthoring(props: {
  installed: () => InstalledPackage[];
  busy: () => string | null;
  onInstall: (p: AvailablePackage) => void;
  onPushed: () => void;
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [repos, setRepos] = createSignal<PkgDraftRepo[] | null>(null);
  const [repoName, setRepoName] = createSignal('');
  const [tree, setTree] = createSignal<PkgDraftTree | null>(null);
  const [packageName, setPackageName] = createSignal('');
  const [selection, setSelection] = createSignal<ItemSelection | null>(null);
  const [itemFile, setItemFile] = createSignal<PkgDraftItemContent | null>(null);
  const [savedText, setSavedText] = createSignal('');
  const [draftText, setDraftText] = createSignal('');
  const [itemDirty, setItemDirty] = createSignal(false);
  const [skillEntries, setSkillEntries] = createSignal<PkgSkillEntry[]>([]);
  const [skillFilePath, setSkillFilePath] = createSignal('SKILL.md');
  const [skillNewKind, setSkillNewKind] = createSignal<'file' | 'folder' | null>(null);
  const [skillNewPath, setSkillNewPath] = createSignal('');
  const [skillMutating, setSkillMutating] = createSignal(false);
  const [metaDescription, setMetaDescription] = createSignal('');
  const [metaLicense, setMetaLicense] = createSignal('');
  const [metaDirty, setMetaDirty] = createSignal(false);
  const [loading, setLoading] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const [newRepo, setNewRepo] = createSignal(false);
  const [newPackage, setNewPackage] = createSignal(false);
  const [newItem, setNewItem] = createSignal(false);
  const [pushRepo, setPushRepo] = createSignal(false);
  const [repoMenu, setRepoMenu] = createSignal(false);

  const selectedRepo = createMemo(() => repos()?.find((repo) => repo.name === repoName()));
  const selectedPackage = createMemo(() =>
    tree()?.packages.find((pkg) => pkg.name === packageName()),
  );
  const isInstalled = createMemo(() => props.installed().find((pkg) => pkg.name === packageName()));

  function errorText(e: unknown) {
    return e instanceof Error ? e.message : String(e);
  }

  function markRepoDirty() {
    setRepos(
      (rows) =>
        rows?.map((repo) =>
          repo.name === repoName() ? { ...repo, draft: { ...repo.draft, dirty: true } } : repo,
        ) ?? rows,
    );
  }

  function canLeaveItem() {
    return !itemDirty() || window.confirm('Discard unsaved item changes?');
  }

  function canLeavePackage() {
    if (!canLeaveItem()) return false;
    return !metaDirty() || window.confirm('Discard unsaved package detail changes?');
  }

  function clearEditor() {
    setSelection(null);
    setItemFile(null);
    setSavedText('');
    setDraftText('');
    setItemDirty(false);
    setSkillEntries([]);
    setSkillFilePath('SKILL.md');
    setSkillNewKind(null);
    setSkillNewPath('');
  }

  function applyPackage(pkg: PkgDraftPackage | undefined) {
    setPackageName(pkg?.name ?? '');
    setMetaDescription(pkg?.description ?? '');
    setMetaLicense(pkg?.license ?? '');
    setMetaDirty(false);
    clearEditor();
  }

  async function loadRepos(prefer?: string) {
    try {
      const rows = await pkgDraftRepos();
      setRepos(rows);
      const next = prefer || (rows.some((r) => r.name === repoName()) ? repoName() : rows[0]?.name);
      if (next && next !== repoName()) await openRepo(next, rows);
      if (!next) {
        setRepoName('');
        setTree(null);
        applyPackage(undefined);
      }
    } catch (e) {
      setRepos([]);
      props.notify('danger', errorText(e));
    }
  }

  async function openRepo(name: string, knownRepos = repos() ?? []) {
    if (name === repoName() && tree()) return;
    if (!canLeavePackage()) return;
    setLoading(true);
    setRepoName(name);
    setTree(null);
    applyPackage(undefined);
    try {
      const repo = knownRepos.find((row) => row.name === name);
      if (!repo?.draft.cloned) await pkgDraftEnsure(name);
      const next = await pkgDraftTree(name);
      setTree(next);
      applyPackage(next.packages[0]);
      const refreshed = await pkgDraftRepos();
      setRepos(refreshed);
    } catch (e) {
      props.notify('danger', errorText(e));
    } finally {
      setLoading(false);
    }
  }

  async function reloadTree(preferPackage = packageName()) {
    if (!repoName()) return;
    const next = await pkgDraftTree(repoName());
    setTree(next);
    const pkg = next.packages.find((row) => row.name === preferPackage) ?? next.packages[0];
    applyPackage(pkg);
    setRepos(await pkgDraftRepos());
  }

  onMount(() => void loadRepos());

  async function pickItem(item: ItemSelection) {
    if (!canLeaveItem()) return;
    setSelection(item);
    setItemFile(null);
    setItemDirty(false);
    setSkillEntries([]);
    setSkillFilePath('SKILL.md');
    setSkillNewKind(null);
    try {
      const [file, entries] =
        item.kind === 'skill'
          ? await Promise.all([
              pkgDraftSkillFileRead(repoName(), packageName(), item.name, 'SKILL.md'),
              pkgDraftSkillTree(repoName(), packageName(), item.name),
            ])
          : [
              await pkgDraftItemRead(repoName(), packageName(), item.kind, item.name, item.scope),
              [],
            ];
      setItemFile(file);
      setSkillEntries(entries);
      setSavedText(file.content);
      setDraftText(file.content);
    } catch (e) {
      clearEditor();
      props.notify('danger', errorText(e));
    }
  }

  async function saveItem() {
    const item = selection();
    if (!item || saving()) return;
    setSaving(true);
    try {
      if (item.kind === 'skill') {
        await pkgDraftSkillFileSave(
          repoName(),
          packageName(),
          item.name,
          skillFilePath(),
          draftText(),
        );
      } else {
        await pkgDraftItemSave(
          repoName(),
          packageName(),
          item.kind,
          item.name,
          draftText(),
          item.scope,
          item.kind === 'hook' ? (itemFile()?.event ?? 'stop') : undefined,
        );
      }
      setSavedText(draftText());
      setItemDirty(false);
      markRepoDirty();
      props.notify(
        'success',
        item.kind === 'skill' ? `Saved ${skillFilePath()}` : `Saved ${item.label}`,
      );
    } catch (e) {
      props.notify('danger', errorText(e));
    } finally {
      setSaving(false);
    }
  }

  async function openSkillFile(path: string) {
    const item = selection();
    if (!item || item.kind !== 'skill' || path === skillFilePath() || !canLeaveItem()) return;
    try {
      const file = await pkgDraftSkillFileRead(repoName(), packageName(), item.name, path);
      setSkillFilePath(path);
      setItemFile(file);
      setSavedText(file.content);
      setDraftText(file.content);
      setItemDirty(false);
    } catch (e) {
      props.notify('danger', errorText(e));
    }
  }

  function newSkillFileContent(path: string) {
    const name = path.split('/').pop() ?? path;
    if (path.endsWith('.md')) {
      const title = name
        .replace(/\.md$/i, '')
        .split(/[-_]/)
        .filter(Boolean)
        .map((part) => part[0]?.toUpperCase() + part.slice(1))
        .join(' ');
      return `# ${title || 'Untitled'}\n`;
    }
    if (/\.(sh|bash)$/.test(path)) return '#!/usr/bin/env bash\nset -euo pipefail\n\n';
    if (path.endsWith('.py')) return '#!/usr/bin/env python3\n\n';
    return '';
  }

  async function createSkillEntry() {
    const item = selection();
    const kind = skillNewKind();
    const path = skillNewPath()
      .trim()
      .replaceAll('\\', '/')
      .replace(/^\/+|\/+$/g, '');
    if (!item || item.kind !== 'skill' || !kind || !path || skillMutating()) return;
    if (skillEntries().some((entry) => entry.path === path)) {
      props.notify('danger', `A file or folder named ${path} already exists`);
      return;
    }
    if (kind === 'file' && !canLeaveItem()) return;
    setSkillMutating(true);
    try {
      if (kind === 'folder') {
        await pkgDraftSkillFolderCreate(repoName(), packageName(), item.name, path);
      } else {
        await pkgDraftSkillFileSave(
          repoName(),
          packageName(),
          item.name,
          path,
          newSkillFileContent(path),
        );
      }
      markRepoDirty();
      setSkillEntries(await pkgDraftSkillTree(repoName(), packageName(), item.name));
      setSkillNewKind(null);
      setSkillNewPath('');
      if (kind === 'file') {
        const file = await pkgDraftSkillFileRead(repoName(), packageName(), item.name, path);
        setSkillFilePath(path);
        setItemFile(file);
        setSavedText(file.content);
        setDraftText(file.content);
        setItemDirty(false);
      }
      props.notify('success', `Created ${path}`);
    } catch (e) {
      props.notify('danger', errorText(e));
    } finally {
      setSkillMutating(false);
    }
  }

  async function deleteSkillEntry(entry: PkgSkillEntry) {
    const item = selection();
    if (!item || item.kind !== 'skill' || entry.path === 'SKILL.md') return;
    const containsOpenFile =
      skillFilePath() === entry.path || skillFilePath().startsWith(`${entry.path}/`);
    const detail = entry.kind === 'folder' ? ' and everything inside it' : '';
    if (!window.confirm(`Delete ${entry.kind} “${entry.path}”${detail}?`)) return;
    if (containsOpenFile && itemDirty() && !window.confirm('Discard its unsaved changes?')) return;
    setSkillMutating(true);
    try {
      await pkgDraftSkillPathDelete(repoName(), packageName(), item.name, entry.path);
      markRepoDirty();
      setSkillEntries(await pkgDraftSkillTree(repoName(), packageName(), item.name));
      if (containsOpenFile) {
        const file = await pkgDraftSkillFileRead(repoName(), packageName(), item.name, 'SKILL.md');
        setSkillFilePath('SKILL.md');
        setItemFile(file);
        setSavedText(file.content);
        setDraftText(file.content);
        setItemDirty(false);
      }
      props.notify('success', `Deleted ${entry.path}`);
    } catch (e) {
      props.notify('danger', errorText(e));
    } finally {
      setSkillMutating(false);
    }
  }

  async function saveMetadata() {
    if (!selectedPackage() || saving()) return;
    setSaving(true);
    try {
      await pkgDraftPackageSave(repoName(), packageName(), metaDescription(), metaLicense());
      await reloadTree(packageName());
      props.notify('success', `Saved ${packageName()} details`);
    } catch (e) {
      props.notify('danger', errorText(e));
    } finally {
      setSaving(false);
    }
  }

  async function deleteItem() {
    const item = selection();
    if (
      !item ||
      !window.confirm(`Delete ${item.kind} “${item.label}”? This removes it from the package.`)
    )
      return;
    try {
      await pkgDraftItemDelete(repoName(), packageName(), item.kind, item.name, item.scope);
      clearEditor();
      await reloadTree(packageName());
      props.notify('success', `Deleted ${item.label}`);
    } catch (e) {
      props.notify('danger', errorText(e));
    }
  }

  async function deletePackage() {
    if (
      !packageName() ||
      !window.confirm(`Delete package “${packageName()}” and all of its items?`)
    )
      return;
    const deleted = packageName();
    try {
      await pkgDraftPackageDelete(repoName(), deleted);
      await reloadTree('');
      props.notify('success', `Deleted ${deleted}`);
    } catch (e) {
      props.notify('danger', errorText(e));
    }
  }

  async function refreshRepo() {
    if (!repoName() || !canLeavePackage()) return;
    setLoading(true);
    try {
      await pkgDraftEnsure(repoName());
      await reloadTree(packageName());
      props.notify('success', `Refreshed ${repoName()}`);
    } catch (e) {
      props.notify('danger', errorText(e));
    } finally {
      setLoading(false);
    }
  }

  async function resetRepo() {
    if (!repoName() || !window.confirm(`Discard every unpublished change in ${repoName()}?`))
      return;
    setLoading(true);
    try {
      await pkgDraftReset(repoName());
      await reloadTree(packageName());
      props.notify('success', `Reset ${repoName()} to upstream`);
    } catch (e) {
      props.notify('danger', errorText(e));
    } finally {
      setLoading(false);
    }
  }

  async function removeRepo() {
    if (
      !repoName() ||
      !window.confirm(`Remove ${repoName()} from Aciddog? The Git repository is not deleted.`)
    )
      return;
    const removed = repoName();
    try {
      await pkgRepoRemove(removed);
      setRepoMenu(false);
      setRepoName('');
      await loadRepos();
      props.notify('success', `Removed ${removed}`);
    } catch (e) {
      props.notify('danger', errorText(e));
    }
  }

  function itemSelection(kind: PkgDraftItemKind, item: PkgDraftItem): ItemSelection {
    const name = kind === 'settings' ? item.harness! : item.name!;
    return {
      kind,
      name,
      scope: kind === 'settings' ? (item.scope ?? 'any') : undefined,
      label: kind === 'settings' ? `${name} · ${item.scope ?? 'any'}` : name,
    };
  }

  async function afterItemCreated(created: {
    name: string;
    kind?: PkgDraftItemKind;
    scope?: string;
  }) {
    const currentPackage = packageName();
    await reloadTree(currentPackage);
    if (!created.kind) return;
    const scope = created.kind === 'settings' ? (created.scope ?? 'any') : undefined;
    await pickItem({
      kind: created.kind,
      name: created.name,
      scope,
      label: scope ? `${created.name} · ${scope}` : created.name,
    });
  }

  return (
    <Card padded={false}>
      <div class="pkg-workshop">
        <header class="pkg-workshop-head">
          <div>
            <span class="pkg-workshop-kicker">PACKAGE WORKSHOP</span>
            <h3>Build once. Install everywhere.</h3>
          </div>
          <div class="pkg-workshop-actions">
            <Show when={selectedRepo()?.draft.dirty || selectedRepo()?.draft.ahead}>
              <span class="pkg-change-pulse" />
              <span class="pkg-change-copy">Unpublished changes</span>
            </Show>
            <Button
              size="sm"
              icon={UploadCloud}
              disabled={
                !repoName() ||
                itemDirty() ||
                (!selectedRepo()?.draft.dirty && !selectedRepo()?.draft.ahead)
              }
              onClick={() => setPushRepo(true)}
            >
              Publish repository
            </Button>
          </div>
        </header>

        <div class="pkg-workshop-grid">
          <aside class="pkg-workshop-pane pkg-repo-pane">
            <div class="pkg-pane-head">
              <span>Repositories</span>
              <button
                class="pkg-icon-action"
                title="New repository"
                onClick={() => setNewRepo(true)}
              >
                <Plus size={15} />
              </button>
            </div>
            <Show
              when={repos()}
              fallback={<div class="pkg-workshop-empty">Loading repositories…</div>}
            >
              <Show
                when={(repos() ?? []).length > 0}
                fallback={
                  <button class="pkg-first-repo" onClick={() => setNewRepo(true)}>
                    <GitBranch size={22} />
                    <strong>Create your first repository</strong>
                    <span>Start on GitHub or connect an existing remote.</span>
                  </button>
                }
              >
                <div class="pkg-repo-list">
                  <For each={repos() ?? []}>
                    {(repo) => (
                      <button
                        class="pkg-repo-row"
                        classList={{ 'is-active': repo.name === repoName() }}
                        onClick={() => void openRepo(repo.name)}
                      >
                        <span class="pkg-repo-mark">
                          <GitBranch size={15} />
                        </span>
                        <span class="pkg-repo-copy">
                          <strong>{repo.name}</strong>
                          <span>{repo.url.replace(/^https:\/\//, '')}</span>
                        </span>
                        <Show when={repo.draft.dirty || repo.draft.ahead > 0}>
                          <span class="pkg-row-dot" title="Unpublished changes" />
                        </Show>
                        <ChevronRight size={14} />
                      </button>
                    )}
                  </For>
                </div>
              </Show>
            </Show>
          </aside>

          <aside class="pkg-workshop-pane pkg-package-pane">
            <div class="pkg-pane-head">
              <span>Packages</span>
              <Show when={repoName()}>
                <button
                  class="pkg-icon-action"
                  title="New package"
                  onClick={() => setNewPackage(true)}
                >
                  <PackagePlus size={15} />
                </button>
              </Show>
            </div>
            <Show
              when={!loading()}
              fallback={<div class="pkg-workshop-empty">Preparing checkout…</div>}
            >
              <Show
                when={tree()}
                fallback={<div class="pkg-workshop-empty">Select a repository.</div>}
              >
                <Show
                  when={(tree()?.packages.length ?? 0) > 0}
                  fallback={
                    <button class="pkg-first-package" onClick={() => setNewPackage(true)}>
                      <Box size={22} />
                      <strong>Add the first package</strong>
                      <span>A package is the versioned unit people install.</span>
                    </button>
                  }
                >
                  <div class="pkg-package-list">
                    <For each={tree()?.packages ?? []}>
                      {(pkg) => (
                        <button
                          class="pkg-package-row"
                          classList={{ 'is-active': pkg.name === packageName() }}
                          onClick={() => {
                            if (canLeavePackage()) applyPackage(pkg);
                          }}
                        >
                          <span class="pkg-cube">
                            <Box size={16} />
                          </span>
                          <span class="pkg-package-copy">
                            <strong>{pkg.name}</strong>
                            <span>{pkg.description || 'No description yet'}</span>
                          </span>
                          <span class="pkg-version">v{pkg.version ?? '—'}</span>
                        </button>
                      )}
                    </For>
                  </div>
                </Show>
              </Show>
            </Show>
          </aside>

          <main class="pkg-workshop-main">
            <Show
              when={selectedPackage()}
              fallback={
                <div class="pkg-workshop-hero">
                  <div class="pkg-hero-glyph">
                    <Braces size={38} />
                  </div>
                  <p class="pkg-workshop-kicker">NO MANIFEST WRANGLING</p>
                  <h3>
                    Repositories hold packages.
                    <br />
                    Packages hold useful things.
                  </h3>
                  <p>
                    Create or select a repository to start building skills, agents, commands, hooks
                    and harness settings.
                  </p>
                </div>
              }
            >
              {(pkg) => (
                <>
                  <div class="pkg-editor-topbar">
                    <div class="pkg-breadcrumbs">
                      <span>{repoName()}</span>
                      <ChevronRight size={13} />
                      <button onClick={() => clearEditor()}>{pkg().name}</button>
                      <Show when={selection()} keyed>
                        {(item) => (
                          <>
                            <ChevronRight size={13} />
                            <strong>{item.label}</strong>
                          </>
                        )}
                      </Show>
                    </div>
                    <div class="pkg-editor-tools">
                      <Show when={!selection()}>
                        <Button
                          size="sm"
                          variant="ghost"
                          icon={Plus}
                          onClick={() => setNewItem(true)}
                        >
                          Add item
                        </Button>
                      </Show>
                      <div class="pkg-repo-menu-wrap">
                        <button
                          class="pkg-icon-action"
                          onClick={() => setRepoMenu(!repoMenu())}
                          title="Repository actions"
                        >
                          <MoreHorizontal size={17} />
                        </button>
                        <Show when={repoMenu()}>
                          <div class="pkg-action-menu">
                            <button onClick={() => void refreshRepo()}>
                              <RefreshCw size={14} /> Refresh repository
                            </button>
                            <button onClick={() => void resetRepo()}>
                              <RotateCcw size={14} /> Discard unpublished changes
                            </button>
                            <button class="is-danger" onClick={() => void removeRepo()}>
                              <Trash2 size={14} /> Remove from Aciddog
                            </button>
                          </div>
                        </Show>
                      </div>
                    </div>
                  </div>

                  <Show
                    when={selection()}
                    fallback={
                      <div class="pkg-overview">
                        <section class="pkg-overview-title">
                          <div class="pkg-title-mark">
                            <Box size={25} />
                          </div>
                          <div>
                            <span class="pkg-workshop-kicker">PACKAGE</span>
                            <h2>{pkg().name}</h2>
                            <div class="pkg-title-meta">
                              <Badge tone="neutral">v{pkg().version ?? '—'}</Badge>
                              <Show when={isInstalled()}>
                                <Badge tone="success">installed</Badge>
                              </Show>
                            </div>
                          </div>
                          <div class="pkg-overview-title-actions">
                            <Button
                              size="sm"
                              variant="ghost"
                              icon={Download}
                              disabled={props.busy() !== null}
                              onClick={() =>
                                props.onInstall({
                                  repo: repoName(),
                                  name: pkg().name,
                                  external: false,
                                })
                              }
                            >
                              Install package
                            </Button>
                            <Button
                              size="sm"
                              variant="ghost"
                              icon={Trash2}
                              onClick={() => void deletePackage()}
                            >
                              Delete
                            </Button>
                          </div>
                        </section>

                        <section class="pkg-details-form">
                          <div class="pkg-section-heading">
                            <div>
                              <span>Package details</span>
                              <small>Stored in the package manifest for you.</small>
                            </div>
                            <Button
                              size="sm"
                              icon={Save}
                              disabled={!metaDirty() || saving() || !metaDescription().trim()}
                              onClick={() => void saveMetadata()}
                            >
                              Save details
                            </Button>
                          </div>
                          <div class="pkg-form-grid pkg-meta-grid">
                            <label class="pkg-promote-field">
                              Description
                              <input
                                value={metaDescription()}
                                maxlength={500}
                                onInput={(e) => {
                                  setMetaDescription(e.currentTarget.value);
                                  setMetaDirty(true);
                                }}
                              />
                            </label>
                            <label class="pkg-promote-field">
                              License
                              <input
                                placeholder="MIT"
                                value={metaLicense()}
                                onInput={(e) => {
                                  setMetaLicense(e.currentTarget.value);
                                  setMetaDirty(true);
                                }}
                              />
                            </label>
                          </div>
                        </section>

                        <section class="pkg-items-section">
                          <div class="pkg-section-heading">
                            <div>
                              <span>Package contents</span>
                              <small>
                                These files are installed into each harness's native locations.
                              </small>
                            </div>
                            <Button size="sm" icon={Plus} onClick={() => setNewItem(true)}>
                              Add item
                            </Button>
                          </div>
                          <div class="pkg-item-groups">
                            <For each={GROUPS}>
                              {(group) => {
                                const items = () =>
                                  (pkg()[group.key] as PkgDraftItem[] | undefined) ?? [];
                                const Icon = group.icon;
                                return (
                                  <div class="pkg-item-group">
                                    <div class="pkg-item-group-head">
                                      <Icon size={15} />
                                      <span>{group.label}</span>
                                      <b>{items().length}</b>
                                    </div>
                                    <Show
                                      when={items().length > 0}
                                      fallback={<div class="pkg-item-empty">None yet</div>}
                                    >
                                      <For each={items()}>
                                        {(item) => {
                                          const target = itemSelection(group.kind, item);
                                          return (
                                            <button onClick={() => void pickItem(target)}>
                                              <span>{target.label}</span>
                                              <ChevronRight size={14} />
                                            </button>
                                          );
                                        }}
                                      </For>
                                    </Show>
                                  </div>
                                );
                              }}
                            </For>
                          </div>
                        </section>
                      </div>
                    }
                  >
                    {(item) => (
                      <div class="pkg-item-editor">
                        <div class="pkg-item-editor-head">
                          <div>
                            <span class="pkg-workshop-kicker">
                              {item().kind === 'settings'
                                ? 'HARNESS SETTINGS · WCL VALUES'
                                : item().kind === 'skill'
                                  ? 'SKILL WORKSPACE'
                                  : `${item().kind.toUpperCase()} FILE`}
                            </span>
                            <h2>{item().label}</h2>
                            <p>
                              {item().kind === 'settings'
                                ? `Merged into ${item().name}'s ${item().scope} settings when this package is installed.`
                                : item().kind === 'skill'
                                  ? 'Everything in this directory is installed with the skill. SKILL.md remains its entry point.'
                                  : 'This is the exact file that will be installed into the harness.'}
                            </p>
                          </div>
                          <div class="pkg-editor-save-actions">
                            <Button
                              size="sm"
                              variant="ghost"
                              icon={Trash2}
                              onClick={() => void deleteItem()}
                            >
                              Delete
                            </Button>
                            <Button
                              size="sm"
                              icon={Save}
                              disabled={!itemDirty() || saving()}
                              onClick={() => void saveItem()}
                            >
                              {saving() ? 'Saving…' : 'Save'}
                            </Button>
                          </div>
                        </div>
                        <Show when={item().kind === 'settings'}>
                          <div class="pkg-settings-callout">
                            <Braces size={16} />
                            <span>
                              Enter only the contents of <code>values {'{ … }'}</code>. Aciddog owns
                              the surrounding package WCL.
                            </span>
                          </div>
                        </Show>
                        <Show when={item().kind === 'hook' && itemFile()}>
                          <div class="pkg-hook-controls">
                            <label>
                              Run on event
                              <select
                                value={itemFile()?.event ?? 'stop'}
                                onInput={(e) => {
                                  setItemFile((file) =>
                                    file ? { ...file, event: e.currentTarget.value } : file,
                                  );
                                  setItemDirty(true);
                                }}
                              >
                                <For each={[...PKG_HOOK_EVENTS]}>
                                  {(event) => <option value={event}>{event}</option>}
                                </For>
                              </select>
                            </label>
                          </div>
                        </Show>
                        <Show
                          when={item().kind === 'skill'}
                          fallback={
                            <Show
                              when={itemFile()}
                              keyed
                              fallback={<div class="pkg-workshop-empty">Loading editor…</div>}
                            >
                              {(file) => (
                                <div class="pkg-code-shell">
                                  <div class="pkg-code-bar">
                                    <FileCode2 size={14} />
                                    <span>{file.filename}</span>
                                    <Show when={itemDirty()}>
                                      <i>modified</i>
                                    </Show>
                                    <button
                                      title="Discard editor changes"
                                      disabled={!itemDirty()}
                                      onClick={() => {
                                        setDraftText(savedText());
                                        setItemFile({ ...file, content: savedText() });
                                        setItemDirty(false);
                                      }}
                                    >
                                      <X size={14} />
                                    </button>
                                  </div>
                                  <CodeEdit
                                    content={file.content}
                                    filename={file.filename}
                                    onChange={(text) => {
                                      setDraftText(text);
                                      setItemDirty(text !== savedText());
                                    }}
                                    onSave={() => void saveItem()}
                                  />
                                </div>
                              )}
                            </Show>
                          }
                        >
                          <div class="pkg-skill-editor-grid">
                            <aside class="pkg-skill-files">
                              <div class="pkg-skill-files-head">
                                <span>Skill files</span>
                                <div>
                                  <button
                                    title="New file"
                                    onClick={() => {
                                      setSkillNewKind('file');
                                      setSkillNewPath('');
                                    }}
                                  >
                                    <FilePlus2 size={14} />
                                  </button>
                                  <button
                                    title="New folder"
                                    onClick={() => {
                                      setSkillNewKind('folder');
                                      setSkillNewPath('');
                                    }}
                                  >
                                    <FolderPlus size={14} />
                                  </button>
                                </div>
                              </div>
                              <Show when={skillNewKind()}>
                                {(kind) => (
                                  <div class="pkg-skill-create-row">
                                    <Show when={kind() === 'folder'} fallback={<File size={14} />}>
                                      <Folder size={14} />
                                    </Show>
                                    <input
                                      autofocus
                                      placeholder={
                                        kind() === 'folder' ? 'references' : 'references/guide.md'
                                      }
                                      value={skillNewPath()}
                                      onInput={(event) =>
                                        setSkillNewPath(event.currentTarget.value)
                                      }
                                      onKeyDown={(event) => {
                                        if (event.key === 'Enter') void createSkillEntry();
                                        if (event.key === 'Escape') setSkillNewKind(null);
                                      }}
                                    />
                                    <button
                                      title={`Create ${kind()}`}
                                      disabled={!skillNewPath().trim() || skillMutating()}
                                      onClick={() => void createSkillEntry()}
                                    >
                                      <Plus size={14} />
                                    </button>
                                    <button title="Cancel" onClick={() => setSkillNewKind(null)}>
                                      <X size={14} />
                                    </button>
                                  </div>
                                )}
                              </Show>
                              <div class="pkg-skill-tree">
                                <For each={skillEntries()}>
                                  {(entry) => {
                                    const depth = () => entry.path.split('/').length - 1;
                                    const name = () => entry.path.split('/').pop() ?? entry.path;
                                    return (
                                      <div
                                        class="pkg-skill-tree-row"
                                        classList={{
                                          'is-active':
                                            entry.kind === 'file' && entry.path === skillFilePath(),
                                        }}
                                        style={{ 'padding-left': `${8 + depth() * 13}px` }}
                                      >
                                        <button
                                          class="pkg-skill-tree-open"
                                          disabled={entry.kind === 'folder'}
                                          onClick={() => void openSkillFile(entry.path)}
                                        >
                                          <Show
                                            when={entry.kind === 'folder'}
                                            fallback={<File size={13} />}
                                          >
                                            <Folder size={13} />
                                          </Show>
                                          <span title={entry.path}>{name()}</span>
                                        </button>
                                        <Show when={entry.path !== 'SKILL.md'}>
                                          <button
                                            class="pkg-skill-tree-delete"
                                            title={`Delete ${entry.path}`}
                                            disabled={skillMutating()}
                                            onClick={() => void deleteSkillEntry(entry)}
                                          >
                                            <Trash2 size={12} />
                                          </button>
                                        </Show>
                                      </div>
                                    );
                                  }}
                                </For>
                              </div>
                            </aside>
                            <Show
                              when={itemFile()}
                              keyed
                              fallback={<div class="pkg-workshop-empty">Loading file…</div>}
                            >
                              {(file) => (
                                <div class="pkg-code-shell pkg-skill-code-shell">
                                  <div class="pkg-code-bar">
                                    <FileCode2 size={14} />
                                    <span>{skillFilePath()}</span>
                                    <Show when={itemDirty()}>
                                      <i>modified</i>
                                    </Show>
                                    <button
                                      title="Discard editor changes"
                                      disabled={!itemDirty()}
                                      onClick={() => {
                                        setDraftText(savedText());
                                        setItemFile({ ...file, content: savedText() });
                                        setItemDirty(false);
                                      }}
                                    >
                                      <X size={14} />
                                    </button>
                                  </div>
                                  <CodeEdit
                                    content={file.content}
                                    filename={skillFilePath()}
                                    onChange={(text) => {
                                      setDraftText(text);
                                      setItemDirty(text !== savedText());
                                    }}
                                    onSave={() => void saveItem()}
                                  />
                                </div>
                              )}
                            </Show>
                          </div>
                        </Show>
                      </div>
                    )}
                  </Show>
                </>
              )}
            </Show>
          </main>
        </div>
      </div>

      <Show when={newRepo()}>
        <RepoCreateModal
          onClose={() => setNewRepo(false)}
          onCreated={(repo) => void loadRepos(repo)}
          notify={props.notify}
        />
      </Show>
      <Show when={newPackage() && repoName()}>
        <DraftNewModal
          repo={repoName()}
          onClose={() => setNewPackage(false)}
          onCreated={(created) => void reloadTree(created.name)}
          notify={props.notify}
        />
      </Show>
      <Show when={newItem() && repoName() && packageName()}>
        <DraftNewModal
          repo={repoName()}
          pkg={packageName()}
          onClose={() => setNewItem(false)}
          onCreated={afterItemCreated}
          notify={props.notify}
        />
      </Show>
      <Show when={pushRepo() && repoName()}>
        <DraftPushModal
          repo={repoName()}
          onClose={() => setPushRepo(false)}
          onPushed={() => {
            void reloadTree(packageName());
            props.onPushed();
          }}
          notify={props.notify}
        />
      </Show>
    </Card>
  );
}
