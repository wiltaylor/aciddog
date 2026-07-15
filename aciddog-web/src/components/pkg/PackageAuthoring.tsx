import { createSignal, For, onMount, Show, type JSX } from 'solid-js';
import {
  ChevronRight,
  Download,
  FileText,
  Plus,
  RefreshCw,
  Save,
  Trash2,
  Undo2,
  UploadCloud,
} from 'lucide-solid';

import { Badge, Button, Card } from '@forge/ui';
import { basename, CodeEdit } from '../FileBrowser';
import {
  pkgDraftDelete,
  pkgDraftEnsure,
  pkgDraftFileRead,
  pkgDraftFileWrite,
  pkgDraftRepos,
  pkgDraftReset,
  pkgDraftTree,
} from '../../api/client';
import type {
  AvailablePackage,
  InstalledPackage,
  PkgDraftItem,
  PkgDraftPackage,
  PkgDraftRepo,
  PkgDraftTree,
} from '../../api/types';
import DraftNewModal from './DraftNewModal';
import DraftPushModal from './DraftPushModal';

type TreeState = PkgDraftTree | 'loading' | 'error';

// Settings → Packages → Package authoring: a tree of every configured repo's
// packages and items backed by bridge-managed draft checkouts, with an
// in-place editor. Install actions reuse the panel's target-aware install;
// Push publishes the draft and fans updates out to deployed targets.
export default function PackageAuthoring(props: {
  installed: () => InstalledPackage[];
  busy: () => string | null;
  targetReady: () => boolean;
  declarative: () => boolean;
  onInstall: (p: AvailablePackage) => void;
  onPushed: () => void;
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [repos, setRepos] = createSignal<PkgDraftRepo[] | null>(null);
  const [trees, setTrees] = createSignal<Record<string, TreeState>>({});
  const [expanded, setExpanded] = createSignal<Record<string, boolean>>({});
  const [openFile, setOpenFile] = createSignal<{ repo: string; rel: string } | null>(null);
  const [fileContent, setFileContent] = createSignal('');
  const [draftText, setDraftText] = createSignal('');
  const [dirty, setDirty] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const [newPkgRepo, setNewPkgRepo] = createSignal<string | null>(null);
  const [newItemFor, setNewItemFor] = createSignal<{ repo: string; pkg: string } | null>(null);
  const [pushRepo, setPushRepo] = createSignal<string | null>(null);

  async function loadRepos() {
    try {
      setRepos(await pkgDraftRepos());
    } catch (e) {
      setRepos([]);
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  }
  onMount(() => void loadRepos());

  async function reloadTree(repo: string) {
    setTrees((t) => ({ ...t, [repo]: 'loading' }));
    try {
      const tree = await pkgDraftTree(repo);
      setTrees((t) => ({ ...t, [repo]: tree }));
    } catch (e) {
      setTrees((t) => ({ ...t, [repo]: 'error' }));
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  }

  const toggle = (key: string) => setExpanded((x) => ({ ...x, [key]: !x[key] }));

  async function expandRepo(r: PkgDraftRepo) {
    const key = `r:${r.name}`;
    if (expanded()[key]) {
      toggle(key);
      return;
    }
    toggle(key);
    if (trees()[r.name] === undefined || trees()[r.name] === 'error') {
      setTrees((t) => ({ ...t, [r.name]: 'loading' }));
      try {
        if (!r.draft.cloned) {
          await pkgDraftEnsure(r.name);
          await loadRepos();
        }
        const tree = await pkgDraftTree(r.name);
        setTrees((t) => ({ ...t, [r.name]: tree }));
      } catch (e) {
        setTrees((t) => ({ ...t, [r.name]: 'error' }));
        props.notify('danger', e instanceof Error ? e.message : String(e));
      }
    }
  }

  async function refreshRepo(repo: string) {
    if (dirty() && openFile()?.repo === repo) {
      if (!window.confirm('Discard unsaved editor changes?')) return;
      closeFile();
    }
    try {
      await pkgDraftEnsure(repo);
      await loadRepos();
      await reloadTree(repo);
      props.notify('success', `Refreshed ${repo}`);
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  }

  async function resetRepo(repo: string) {
    if (!window.confirm(`Discard ALL local changes in the ${repo} draft?`)) return;
    if (openFile()?.repo === repo) closeFile();
    try {
      await pkgDraftReset(repo);
      await loadRepos();
      await reloadTree(repo);
      props.notify('success', `Reset ${repo} to upstream`);
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  }

  function closeFile() {
    setOpenFile(null);
    setDraftText('');
    setFileContent('');
    setDirty(false);
  }

  async function openPath(repo: string, rel: string) {
    if (dirty() && !window.confirm(`Discard unsaved changes to ${basename(openFile()!.rel)}?`)) {
      return;
    }
    try {
      const f = await pkgDraftFileRead(repo, rel);
      if (f.binary) {
        props.notify('danger', `${basename(rel)} is binary — cannot edit`);
        return;
      }
      setDirty(false);
      setFileContent(f.content ?? '');
      setDraftText(f.content ?? '');
      setOpenFile({ repo, rel });
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  }

  async function save() {
    const file = openFile();
    if (!file || saving()) return;
    setSaving(true);
    try {
      const res = await pkgDraftFileWrite(file.repo, file.rel, draftText());
      setDirty(false);
      // Any write dirties the draft; flip the badge without a status round trip.
      setRepos(
        (rs) =>
          rs?.map((r) =>
            r.name === file.repo ? { ...r, draft: { ...r.draft, dirty: true } } : r,
          ) ?? rs,
      );
      if (res.lint && !res.lint.ok) {
        props.notify('danger', `Saved, but the manifest does not lint: ${res.lint.error ?? ''}`);
      } else {
        props.notify('success', `Saved ${basename(file.rel)}`);
      }
      // Manifest edits change the item tree.
      if (/(^|\/)(package|repo)\.wcl$/.test(file.rel)) await reloadTree(file.repo);
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  }

  async function deletePath(repo: string, rel: string, what: string) {
    if (!window.confirm(`Delete ${what}? The manifest block stays — remove it in package.wcl.`)) {
      return;
    }
    try {
      await pkgDraftDelete(repo, rel);
      if (openFile()?.repo === repo && openFile()!.rel.startsWith(rel)) closeFile();
      setRepos(
        (rs) =>
          rs?.map((r) => (r.name === repo ? { ...r, draft: { ...r.draft, dirty: true } } : r)) ??
          rs,
      );
      await reloadTree(repo);
      props.notify('success', `Deleted ${what}`);
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  }

  const pkgRel = (p: PkgDraftPackage) => p.path.replace(/^\.\//, '').replace(/\/$/, '');
  const isInstalled = (name: string) => props.installed().find((p) => p.name === name);
  const selectedRel = () => openFile()?.rel ?? null;

  // The declared item's editable file, relative to the draft root; null =
  // manifest-only (mcps/settings/command-only hooks) → open package.wcl.
  function itemRel(p: PkgDraftPackage, item: PkgDraftItem, kind: string): string | null {
    const base = pkgRel(p);
    const norm = (s: string) => `${base}/${s.replace(/^\.\//, '')}`;
    if (kind === 'skills' && item.file) return norm(item.file);
    if ((kind === 'agents' || kind === 'commands') && item.path) return norm(item.path);
    if (kind === 'hooks' && item.command?.startsWith('./')) return norm(item.command);
    return null;
  }

  function fileRow(
    repo: string,
    rel: string,
    label: string,
    depth: number,
    extra?: JSX.Element,
  ): JSX.Element {
    return (
      <div
        class="tree-row is-file"
        classList={{ 'is-selected': selectedRel() === rel && openFile()?.repo === repo }}
        style={{ 'padding-left': `${depth * 12 + 6}px` }}
        onClick={() => void openPath(repo, rel)}
      >
        <FileText size={14} strokeWidth={1.5} />
        <span class="tree-name">{label}</span>
        {extra}
      </div>
    );
  }

  return (
    <>
      <Card
        title="Package authoring"
        padded={false}
        action={
          <Button
            variant="ghost"
            size="sm"
            icon={RefreshCw}
            onClick={() => {
              void loadRepos().then(() => {
                for (const r of repos() ?? []) {
                  if (expanded()[`r:${r.name}`]) void reloadTree(r.name);
                }
              });
            }}
          >
            Refresh
          </Button>
        }
      >
        <div class="pkg-author-body">
          <div class="pkg-author-side">
            <Show when={repos()} fallback={<div class="files-empty">Loading…</div>}>
              <Show
                when={(repos() ?? []).length > 0}
                fallback={
                  <div class="files-empty">
                    No package repositories configured — add one in the Repositories panel.
                  </div>
                }
              >
                <For each={repos() ?? []}>
                  {(r) => (
                    <>
                      <div
                        class="tree-row"
                        style={{ 'padding-left': '6px' }}
                        onClick={() => void expandRepo(r)}
                      >
                        <ChevronRight
                          size={14}
                          strokeWidth={1.5}
                          class="tree-chevron"
                          classList={{ open: !!expanded()[`r:${r.name}`] }}
                        />
                        <span class="tree-name">{r.name}</span>
                        <span class="tree-badges">
                          <Show when={!r.draft.cloned}>
                            <Badge tone="neutral">not prepared</Badge>
                          </Show>
                          <Show when={r.draft.dirty}>
                            <Badge tone="warning">edited</Badge>
                          </Show>
                          <Show when={r.draft.behind > 0}>
                            <Badge tone="info">behind {r.draft.behind}</Badge>
                          </Show>
                          <Show when={r.draft.url_mismatch}>
                            <Badge tone="danger">url changed</Badge>
                          </Show>
                        </span>
                        <span class="tree-actions" onClick={(e) => e.stopPropagation()}>
                          <Button
                            variant="ghost"
                            size="sm"
                            icon={Plus}
                            title="New package"
                            onClick={() => setNewPkgRepo(r.name)}
                          >
                            {''}
                          </Button>
                          <Button
                            variant="ghost"
                            size="sm"
                            icon={UploadCloud}
                            title="Push to repo + update deployments"
                            disabled={dirty() || (!r.draft.dirty && r.draft.ahead === 0)}
                            onClick={() => setPushRepo(r.name)}
                          >
                            {''}
                          </Button>
                          <Button
                            variant="ghost"
                            size="sm"
                            icon={RefreshCw}
                            title="Fetch upstream"
                            onClick={() => void refreshRepo(r.name)}
                          >
                            {''}
                          </Button>
                          <Button
                            variant="ghost"
                            size="sm"
                            icon={Undo2}
                            title="Discard local changes"
                            disabled={
                              !r.draft.dirty && r.draft.ahead === 0 && !r.draft.url_mismatch
                            }
                            onClick={() => void resetRepo(r.name)}
                          >
                            {''}
                          </Button>
                        </span>
                      </div>
                      <Show when={expanded()[`r:${r.name}`]}>
                        <Show
                          when={trees()[r.name] !== 'loading' && trees()[r.name] !== undefined}
                          fallback={
                            <div class="tree-row is-file" style={{ 'padding-left': '18px' }}>
                              <span class="tree-name sub">Preparing checkout…</span>
                            </div>
                          }
                        >
                          <Show
                            when={trees()[r.name] !== 'error'}
                            fallback={
                              <div class="tree-row is-file" style={{ 'padding-left': '18px' }}>
                                <span class="tree-name sub">
                                  Failed to load — Refresh to retry.
                                </span>
                              </div>
                            }
                          >
                            {fileRow(r.name, 'repo.wcl', 'repo.wcl', 1)}
                            <For each={(trees()[r.name] as PkgDraftTree).packages}>
                              {(p) => (
                                <PackageNode
                                  repo={r.name}
                                  pkg={p}
                                  expanded={expanded}
                                  toggle={toggle}
                                  fileRow={fileRow}
                                  itemRel={itemRel}
                                  pkgRel={pkgRel}
                                  installed={isInstalled(p.name)}
                                  busy={props.busy}
                                  targetReady={props.targetReady}
                                  declarative={props.declarative}
                                  onInstall={props.onInstall}
                                  onAddItem={() => setNewItemFor({ repo: r.name, pkg: p.name })}
                                  onDelete={() =>
                                    void deletePath(r.name, pkgRel(p), `package ${p.name}`)
                                  }
                                />
                              )}
                            </For>
                          </Show>
                        </Show>
                      </Show>
                    </>
                  )}
                </For>
              </Show>
            </Show>
          </div>
          <div class="pkg-author-main">
            <div class="pkg-author-filebar">
              <Show when={openFile()} fallback={<span class="path sub">No file open</span>}>
                <span class="path col-mono" title={`${openFile()!.repo}: ${openFile()!.rel}`}>
                  {openFile()!.repo}/{openFile()!.rel}
                </span>
                <Show when={dirty()}>
                  <span class="pkg-author-dirty" title="Unsaved changes" />
                </Show>
                <Button
                  size="sm"
                  icon={Save}
                  disabled={!dirty() || saving()}
                  onClick={() => void save()}
                >
                  {saving() ? 'Saving…' : 'Save'}
                </Button>
              </Show>
            </div>
            <Show
              when={openFile()}
              keyed
              fallback={<div class="files-empty">Pick a file from the tree to edit it here.</div>}
            >
              {(f) => (
                <CodeEdit
                  content={fileContent()}
                  filename={basename(f.rel)}
                  onChange={(t) => {
                    setDraftText(t);
                    setDirty(true);
                  }}
                  onSave={() => void save()}
                />
              )}
            </Show>
          </div>
        </div>
      </Card>

      <Show when={newPkgRepo()} keyed>
        {(repo) => (
          <DraftNewModal
            repo={repo}
            onClose={() => setNewPkgRepo(null)}
            onCreated={(created) => {
              void reloadTree(repo).then(() => {
                setExpanded((x) => ({
                  ...x,
                  [`r:${repo}`]: true,
                  [`p:${repo}/${created.name}`]: true,
                }));
                void openPath(repo, `packages/${created.name}/package.wcl`);
                void loadRepos();
              });
            }}
            notify={props.notify}
          />
        )}
      </Show>
      <Show when={newItemFor()} keyed>
        {(target) => (
          <DraftNewModal
            repo={target.repo}
            pkg={target.pkg}
            onClose={() => setNewItemFor(null)}
            onCreated={(created) => {
              void reloadTree(target.repo).then(() => {
                const tree = trees()[target.repo];
                if (typeof tree === 'object') {
                  const p = tree.packages.find((x) => x.name === target.pkg);
                  if (created.kind === 'settings') {
                    // Manifest-only: the fragment lives in package.wcl.
                    if (p) void openPath(target.repo, `${pkgRel(p)}/package.wcl`);
                  } else {
                    const kindKey = `${created.kind ?? 'skill'}s`;
                    const item = p
                      ? (p[kindKey as 'skills'] ?? []).find((i) => i.name === created.name)
                      : undefined;
                    const rel = p && item ? itemRel(p, item, kindKey) : null;
                    if (rel) void openPath(target.repo, rel);
                  }
                }
                void loadRepos();
              });
            }}
            notify={props.notify}
          />
        )}
      </Show>
      <Show when={pushRepo()} keyed>
        {(repo) => (
          <DraftPushModal
            repo={repo}
            onClose={() => setPushRepo(null)}
            onPushed={() => {
              void loadRepos();
              void reloadTree(repo);
              props.onPushed();
            }}
            notify={props.notify}
          />
        )}
      </Show>
    </>
  );
}

const KIND_GROUPS: { key: keyof PkgDraftPackage; label: string }[] = [
  { key: 'skills', label: 'skills' },
  { key: 'agents', label: 'agents' },
  { key: 'commands', label: 'commands' },
  { key: 'hooks', label: 'hooks' },
  { key: 'mcps', label: 'mcp' },
  { key: 'settings', label: 'settings' },
];

function PackageNode(props: {
  repo: string;
  pkg: PkgDraftPackage;
  expanded: () => Record<string, boolean>;
  toggle: (key: string) => void;
  fileRow: (repo: string, rel: string, label: string, depth: number) => JSX.Element;
  itemRel: (p: PkgDraftPackage, item: PkgDraftItem, kind: string) => string | null;
  pkgRel: (p: PkgDraftPackage) => string;
  installed: InstalledPackage | undefined;
  busy: () => string | null;
  targetReady: () => boolean;
  declarative: () => boolean;
  onInstall: (p: AvailablePackage) => void;
  onAddItem: () => void;
  onDelete: () => void;
}) {
  const key = () => `p:${props.repo}/${props.pkg.name}`;
  return (
    <>
      <div class="tree-row" style={{ 'padding-left': '18px' }} onClick={() => props.toggle(key())}>
        <ChevronRight
          size={14}
          strokeWidth={1.5}
          class="tree-chevron"
          classList={{ open: !!props.expanded()[key()] }}
        />
        <span class="tree-name">{props.pkg.name}</span>
        <span class="tree-badges">
          <Show
            when={props.pkg.error}
            fallback={<Badge tone="neutral">v{props.pkg.version}</Badge>}
          >
            <Badge tone="danger">broken</Badge>
          </Show>
          <Show when={props.installed} keyed>
            {(inst) => <Badge tone="success">installed v{inst.version}</Badge>}
          </Show>
        </span>
        <span class="tree-actions" onClick={(e) => e.stopPropagation()}>
          <Button
            variant="ghost"
            size="sm"
            icon={Download}
            title={
              props.declarative()
                ? 'Declare + install at the current target'
                : 'Install at the current target'
            }
            disabled={props.busy() !== null || !props.targetReady()}
            onClick={() =>
              props.onInstall({ repo: props.repo, name: props.pkg.name, external: false })
            }
          >
            {''}
          </Button>
          <Button variant="ghost" size="sm" icon={Plus} title="Add item" onClick={props.onAddItem}>
            {''}
          </Button>
          <Button
            variant="ghost"
            size="sm"
            icon={Trash2}
            title="Delete the package directory"
            onClick={props.onDelete}
          >
            {''}
          </Button>
        </span>
      </div>
      <Show when={props.expanded()[key()]}>
        <Show when={props.pkg.error} keyed>
          {(err) => (
            <div class="tree-row is-file" style={{ 'padding-left': '30px' }}>
              <span class="tree-name sub" title={err}>
                {err.length > 90 ? `${err.slice(0, 90)}…` : err}
              </span>
            </div>
          )}
        </Show>
        {props.fileRow(
          props.repo,
          `${props.pkgRel(props.pkg)}/package.wcl`,
          'package.wcl',
          2.5 as number,
        )}
        <For each={KIND_GROUPS}>
          {(group) => {
            const items = () => (props.pkg[group.key] as PkgDraftItem[] | undefined) ?? [];
            return (
              <Show when={items().length > 0}>
                <div
                  class="tree-row"
                  style={{ 'padding-left': '30px' }}
                  onClick={() => props.toggle(`${key()}/${group.label}`)}
                >
                  <ChevronRight
                    size={14}
                    strokeWidth={1.5}
                    class="tree-chevron"
                    classList={{ open: !!props.expanded()[`${key()}/${group.label}`] }}
                  />
                  <span class="tree-name sub">
                    {group.label} ({items().length})
                  </span>
                </div>
                <Show when={props.expanded()[`${key()}/${group.label}`]}>
                  <For each={items()}>
                    {(item) => {
                      const rel = props.itemRel(props.pkg, item, group.key as string);
                      const label = item.name ?? item.harness ?? item.path ?? '(unnamed)';
                      return props.fileRow(
                        props.repo,
                        rel ?? `${props.pkgRel(props.pkg)}/package.wcl`,
                        rel ? String(label) : `${String(label)} (in package.wcl)`,
                        3.5 as number,
                      );
                    }}
                  </For>
                </Show>
              </Show>
            );
          }}
        </For>
      </Show>
    </>
  );
}
