import { createMemo, createSignal, onMount, Show } from 'solid-js';
import {
  Braces,
  ChevronRight,
  MoreHorizontal,
  Plus,
  RefreshCw,
  RotateCcw,
  Trash2,
  UploadCloud,
} from 'lucide-solid';

import { Button, Card } from '@forge/ui';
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
import type {
  AvailablePackage,
  InstalledPackage,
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
import ItemEditor from './authoring/ItemEditor';
import PackageListPane from './authoring/PackageListPane';
import PackageOverview from './authoring/PackageOverview';
import RepoListPane from './authoring/RepoListPane';
import type { ItemSelection } from './authoring/types';

// The package workshop: repositories → packages → items, edited in a
// bridge-managed draft checkout. State and the draft API calls live here;
// the panes and the editor surface are in ./authoring/.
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

  // The editor pane's callbacks into the coordinator's state.
  const setHookEvent = (event: string) => {
    setItemFile((file) => (file ? { ...file, event } : file));
    setItemDirty(true);
  };
  const editorChanged = (text: string) => {
    setDraftText(text);
    setItemDirty(text !== savedText());
  };
  const discardEditorChanges = () => {
    setDraftText(savedText());
    setItemFile((file) => (file ? { ...file, content: savedText() } : file));
    setItemDirty(false);
  };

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
          <RepoListPane
            repos={repos}
            repoName={repoName}
            onNewRepo={() => setNewRepo(true)}
            onOpenRepo={(name) => void openRepo(name)}
          />

          <PackageListPane
            loading={loading}
            tree={tree}
            repoName={repoName}
            packageName={packageName}
            onNewPackage={() => setNewPackage(true)}
            onSelectPackage={(pkg) => {
              if (canLeavePackage()) applyPackage(pkg);
            }}
          />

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
                      <PackageOverview
                        pkg={pkg}
                        repoName={repoName}
                        isInstalled={isInstalled}
                        busy={props.busy}
                        saving={saving}
                        metaDescription={metaDescription}
                        metaLicense={metaLicense}
                        metaDirty={metaDirty}
                        onDescriptionInput={(value) => {
                          setMetaDescription(value);
                          setMetaDirty(true);
                        }}
                        onLicenseInput={(value) => {
                          setMetaLicense(value);
                          setMetaDirty(true);
                        }}
                        onSaveMetadata={() => void saveMetadata()}
                        onInstall={props.onInstall}
                        onDeletePackage={() => void deletePackage()}
                        onAddItem={() => setNewItem(true)}
                        onPickItem={(item) => void pickItem(item)}
                      />
                    }
                  >
                    {(item) => (
                      <ItemEditor
                        item={item}
                        itemFile={itemFile}
                        itemDirty={itemDirty}
                        saving={saving}
                        skillEntries={skillEntries}
                        skillFilePath={skillFilePath}
                        skillNewKind={skillNewKind}
                        skillNewPath={skillNewPath}
                        skillMutating={skillMutating}
                        onSetSkillNewKind={setSkillNewKind}
                        onSetSkillNewPath={setSkillNewPath}
                        onHookEventChange={setHookEvent}
                        onEditorChange={editorChanged}
                        onDiscardChanges={discardEditorChanges}
                        onSave={() => void saveItem()}
                        onDelete={() => void deleteItem()}
                        onOpenSkillFile={(path) => void openSkillFile(path)}
                        onCreateSkillEntry={() => void createSkillEntry()}
                        onDeleteSkillEntry={(entry) => void deleteSkillEntry(entry)}
                      />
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
