import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import {
  ArrowDown,
  ArrowUp,
  DownloadCloud,
  GitBranch,
  PanelLeft,
  Plus,
  RefreshCw,
  Trash2,
  X,
} from 'lucide-solid';
import { Badge, Button } from '@forge/ui';

import {
  fsRead,
  gitBranchDiff,
  gitBranchStatus,
  gitDiff,
  gitStatus,
  repoFetch,
  repoInfo,
  repoPull,
  repoRemove,
  worktreeCreate,
  worktreeDelete,
} from '../api/client';
import type { FsRead, GitStatus, RepoCheckout, RepoInfo } from '../api/types';
import type { SessionStore } from '../state/session';
import { basename, CodeView, DiffView, GitList, TreeDir } from './FileBrowser';

// Workspace repo browser: pick a checkout (main or a worktree), browse all
// files or the diff — against HEAD (working tree changes) or against the
// default branch (everything the checkout's branch would merge). Also hosts
// the repo's maintenance actions: fetch, ff-pull, worktree create/delete,
// repo removal.
export default function RepoView(props: {
  session: SessionStore;
  repo: string;
  onClosed: () => void;
}) {
  const state = props.session.state;
  const workspace = createMemo(() =>
    state.workspaces.find((w) => w.id === state.activeWorkspaceId),
  );
  const repoDef = createMemo(() => workspace()?.repos.find((r) => r.name === props.repo));

  const [info, setInfo] = createSignal<RepoInfo | null>(null);
  const [checkoutName, setCheckoutName] = createSignal('main');
  const [mode, setMode] = createSignal<'files' | 'diff'>('files');
  const [diffBase, setDiffBase] = createSignal<'head' | 'branch'>('head');
  const [error, setError] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [addingWorktree, setAddingWorktree] = createSignal(false);
  const [worktreeName, setWorktreeName] = createSignal('');

  const [selected, setSelected] = createSignal<string | null>(null);
  const [file, setFile] = createSignal<FsRead | null>(null);
  const [fileError, setFileError] = createSignal<string | null>(null);
  const [git, setGit] = createSignal<GitStatus | null>(null);
  const [diffPath, setDiffPath] = createSignal<string | null>(null);
  const [diff, setDiff] = createSignal('');
  const [diffError, setDiffError] = createSignal<string | null>(null);
  const [sideOpen, setSideOpen] = createSignal(true);

  const checkout = createMemo<RepoCheckout | null>(
    () => info()?.checkouts.find((c) => c.name === checkoutName()) ?? null,
  );
  const dir = createMemo(() => checkout()?.path ?? null);

  const loadInfo = async () => {
    const ws = state.activeWorkspaceId;
    if (!ws) return;
    try {
      const next = await repoInfo(ws, props.repo);
      setInfo(next);
      if (!next.checkouts.some((c) => c.name === checkoutName())) setCheckoutName('main');
      setError('');
    } catch (e) {
      setInfo(null);
      setError(e instanceof Error ? e.message : String(e));
    }
  };
  // Reload when the repo prop changes; reset per-repo view state.
  createEffect(() => {
    void props.repo;
    setCheckoutName('main');
    setSelected(null);
    setFile(null);
    setDiffPath(null);
    setDiff('');
    setInfo(null);
    void loadInfo();
  });

  const loadGit = async () => {
    const d = dir();
    if (!d) return;
    try {
      if (diffBase() === 'head') {
        setGit(await gitStatus(d));
      } else {
        const bs = await gitBranchStatus(d);
        setGit({
          is_repo: bs.is_repo,
          root: d,
          files: bs.files.map((f) => ({ ...f, staged: false })),
        });
      }
    } catch {
      setGit({ is_repo: false, root: null, files: [] });
    }
  };
  // Refetch the change list whenever the checkout or diff base changes, and
  // drop the previous checkout's open file — its path belongs to another
  // working tree.
  createEffect(() => {
    void dir();
    void diffBase();
    setSelected(null);
    setFile(null);
    setDiffPath(null);
    setDiff('');
    if (mode() === 'diff') void loadGit();
  });

  const openFile = async (path: string) => {
    setSelected(path);
    setSideOpen(false);
    try {
      setFile(await fsRead(path));
      setFileError(null);
    } catch (e) {
      setFile(null);
      setFileError(e instanceof Error ? e.message : String(e));
    }
  };

  const openDiff = async (relPath: string) => {
    const d = dir();
    if (!d) return;
    setDiffPath(relPath);
    setSideOpen(false);
    try {
      const r = diffBase() === 'head' ? await gitDiff(d, relPath) : await gitBranchDiff(d, relPath);
      setDiff(r.diff);
      setDiffError(null);
    } catch (e) {
      setDiff('');
      setDiffError(e instanceof Error ? e.message : String(e));
    }
  };

  const run = async (fn: () => Promise<unknown>) => {
    setBusy(true);
    try {
      await fn();
      setError('');
      await loadInfo();
      if (mode() === 'diff') await loadGit();
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const fetch = () => {
    const ws = state.activeWorkspaceId;
    if (ws) void run(() => repoFetch(ws, props.repo));
  };
  const pull = () => {
    const ws = state.activeWorkspaceId;
    if (ws) void run(() => repoPull(ws, props.repo));
  };
  const createWt = () => {
    const ws = state.activeWorkspaceId;
    const name = worktreeName().trim();
    if (!ws || !name) return;
    void run(async () => {
      await worktreeCreate(ws, props.repo, name);
      setAddingWorktree(false);
      setWorktreeName('');
      setCheckoutName(name);
    });
  };
  const deleteWt = () => {
    const ws = state.activeWorkspaceId;
    const c = checkout();
    if (!ws || !c || c.kind !== 'worktree') return;
    if (!window.confirm(`Delete worktree "${c.name}"? Its branch is kept unless merged.`)) return;
    void run(async () => {
      try {
        await worktreeDelete(ws, props.repo, c.name, { deleteBranch: true });
      } catch (e) {
        const msg = e instanceof Error ? e.message : String(e);
        // Dirty worktrees / running agents need an explicit force.
        if (!window.confirm(`${msg}\n\nForce delete "${c.name}"?`)) throw e;
        await worktreeDelete(ws, props.repo, c.name, { force: true, deleteBranch: true });
      }
      setCheckoutName('main');
    });
  };
  const removeRepo = () => {
    const ws = state.activeWorkspaceId;
    if (!ws) return;
    const withFiles = window.confirm(
      `Remove "${props.repo}" from this workspace?\n\nOK also deletes the files on disk; Cancel asks again to remove the entry only.`,
    );
    if (!withFiles && !window.confirm(`Remove the "${props.repo}" entry but keep the files?`)) {
      return;
    }
    void run(async () => {
      await repoRemove(ws, props.repo, withFiles);
      props.onClosed();
    });
  };

  return (
    <div class="files-view repo-view">
      <div class="repo-head">
        <div class="repo-head-title">
          <GitBranch size={16} strokeWidth={1.5} />
          <strong>{props.repo}</strong>
          <span class="col-mono repo-url" title={repoDef()?.url}>
            {repoDef()?.url}
          </span>
        </div>
        <div class="repo-head-actions">
          <Button size="sm" variant="ghost" icon={RefreshCw} disabled={busy()} onClick={fetch}>
            Fetch
          </Button>
          <Button
            size="sm"
            variant="ghost"
            icon={DownloadCloud}
            disabled={busy() || checkout()?.kind !== 'main'}
            title="Fast-forward the main checkout"
            onClick={pull}
          >
            Pull
          </Button>
          <Button
            size="sm"
            variant="ghost"
            icon={Plus}
            disabled={busy()}
            onClick={() => setAddingWorktree((v) => !v)}
          >
            New worktree
          </Button>
          <Show when={checkout()?.kind === 'worktree'}>
            <Button size="sm" variant="ghost" icon={Trash2} disabled={busy()} onClick={deleteWt}>
              Delete worktree
            </Button>
          </Show>
          <Button size="sm" variant="ghost" icon={X} disabled={busy()} onClick={removeRepo}>
            Remove repo
          </Button>
        </div>
      </div>

      <Show when={addingWorktree()}>
        <form
          class="repo-worktree-form"
          onSubmit={(e) => {
            e.preventDefault();
            createWt();
          }}
        >
          <input
            class="plug-dir-input"
            placeholder="Worktree name (becomes the branch, e.g. feat-login)"
            value={worktreeName()}
            onInput={(e) => setWorktreeName(e.currentTarget.value)}
            onKeyDown={(e) => e.key === 'Escape' && setAddingWorktree(false)}
          />
          <Button size="sm" type="submit" disabled={busy() || !worktreeName().trim()}>
            {busy() ? 'Creating…' : 'Create'}
          </Button>
        </form>
      </Show>

      <Show when={error()}>
        <div class="workspace-inline-error is-dismissable">
          <span>{error()}</span>
          <button
            type="button"
            class="workspace-inline-error-dismiss"
            aria-label="Dismiss error"
            onClick={() => setError('')}
          >
            <X size={13} />
          </button>
        </div>
      </Show>

      <div class="files-bar">
        <button
          class="files-side-toggle"
          title="Browse files"
          aria-label="Browse files"
          onClick={() => setSideOpen((v) => !v)}
        >
          <PanelLeft size={16} strokeWidth={1.5} />
        </button>
        <select
          class="repo-checkout-select"
          value={checkoutName()}
          onInput={(e) => setCheckoutName(e.currentTarget.value)}
        >
          <For each={info()?.checkouts ?? []}>
            {(c) => (
              <option value={c.name}>
                {c.kind === 'main' ? `main checkout (${c.branch ?? c.head})` : `worktree ${c.name}`}
              </option>
            )}
          </For>
        </select>
        <div class="files-modes">
          <button classList={{ 'is-active': mode() === 'files' }} onClick={() => setMode('files')}>
            All files
          </button>
          <button
            classList={{ 'is-active': mode() === 'diff' }}
            onClick={() => {
              setMode('diff');
              void loadGit();
            }}
          >
            Diff
          </button>
        </div>
        <Show when={mode() === 'diff'}>
          <div class="files-modes">
            <button
              classList={{ 'is-active': diffBase() === 'head' }}
              title="Uncommitted working-tree changes"
              onClick={() => setDiffBase('head')}
            >
              vs HEAD
            </button>
            <button
              classList={{ 'is-active': diffBase() === 'branch' }}
              title="Everything this branch would merge into the default branch"
              onClick={() => setDiffBase('branch')}
            >
              vs {info()?.default_branch ?? 'default'}
            </button>
          </div>
        </Show>
        <Show when={checkout()}>
          {(c) => (
            <span class="repo-branch-strip">
              <Badge tone={c().dirty ? 'warning' : 'neutral'} dot>
                {c().branch ?? c().head}
              </Badge>
              <Show when={c().ahead != null}>
                <span class="repo-ahead-behind col-mono" title={`vs ${c().base}`}>
                  <ArrowUp size={12} strokeWidth={1.5} />
                  {c().ahead}
                  <ArrowDown size={12} strokeWidth={1.5} />
                  {c().behind}
                </span>
              </Show>
            </span>
          )}
        </Show>
      </div>

      <div class="files-body">
        <Show when={sideOpen()}>
          <div class="files-backdrop" onClick={() => setSideOpen(false)} />
        </Show>
        <div class="files-side" classList={{ 'is-open': sideOpen() }}>
          <Show when={dir()} fallback={<div class="files-empty">Loading checkout…</div>}>
            <Show
              when={mode() === 'files'}
              fallback={<GitList git={git()} picked={diffPath} onPick={openDiff} />}
            >
              <TreeDir
                path={dir()!}
                name={basename(dir()!)}
                depth={0}
                defaultOpen
                onSelect={openFile}
                selected={selected}
              />
            </Show>
          </Show>
        </div>

        <div class="files-main">
          <Show
            when={mode() === 'files'}
            fallback={
              <Show
                when={!diffError()}
                fallback={<div class="files-empty">Could not load diff: {diffError()}</div>}
              >
                <DiffView text={diff()} path={diffPath()} />
              </Show>
            }
          >
            <Show
              when={!fileError()}
              fallback={<div class="files-empty">Could not open file: {fileError()}</div>}
            >
              <Show when={file()} fallback={<div class="files-empty">Select a file to view.</div>}>
                <Show
                  when={!file()!.binary}
                  fallback={<div class="files-empty">Binary file — not shown.</div>}
                >
                  <CodeView content={file()!.content ?? ''} filename={file()!.path} />
                </Show>
              </Show>
            </Show>
          </Show>
        </div>
      </div>
    </div>
  );
}
