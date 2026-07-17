import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import {
  ArrowDown,
  ArrowUp,
  ClipboardCheck,
  DownloadCloud,
  GitBranch,
  MessageSquare,
  PanelLeft,
  Pencil,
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
import {
  activeReview,
  addComment,
  cancelReview,
  removeComment,
  startReview,
  updateComment,
  type ReviewComment,
  type ReviewSide,
} from '../state/review';
import type { SessionStore } from '../state/session';
import { basename, CodeView, DiffView, GitList, joinPath, TreeDir } from './FileBrowser';
import ReviewFinishModal from './ReviewFinishModal';
import { createToast, ToastHost } from './taskman/notify';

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

  // --- code review ----------------------------------------------------------
  // One active review per workspace (state/review.ts); RepoView only surfaces
  // it when it belongs to this repo. Comments are enabled while the reviewed
  // checkout is the one being browsed (switching checkouts mid-review keeps
  // the review but pauses commenting — line numbers belong to that checkout).
  const { notify, toast } = createToast();
  const review = createMemo(() => {
    const ws = state.activeWorkspaceId;
    return ws ? activeReview(ws) : null;
  });
  const reviewHere = createMemo(() => {
    const r = review();
    return r && r.repo === props.repo ? r : null;
  });
  const reviewing = createMemo(() => {
    const r = reviewHere();
    return r && r.checkout.name === checkoutName() ? r : null;
  });
  const [reviewPanelOpen, setReviewPanelOpen] = createSignal(false);
  const [finishOpen, setFinishOpen] = createSignal(false);
  // Pending CodeView comment (gutter click): the editor renders as a strip
  // under the code view.
  const [pendingLine, setPendingLine] = createSignal<{ line: number; text: string } | null>(null);
  const [pendingBody, setPendingBody] = createSignal('');

  // The open file's path relative to the checkout root (review comments store
  // checkout-relative paths, same as diff paths).
  const relSelected = createMemo(() => {
    const d = dir();
    const s = selected();
    if (!d || !s) return null;
    return s.startsWith(`${d}/`) ? s.slice(d.length + 1) : s;
  });
  const fileComments = createMemo(() => {
    const r = reviewing();
    const p = relSelected();
    if (!r || p == null) return [];
    return r.comments.filter((c) => c.path === p && c.side === 'file');
  });
  const commentedFileLines = createMemo(() => new Set(fileComments().map((c) => c.line)));

  const beginReview = () => {
    const ws = state.activeWorkspaceId;
    const c = checkout();
    if (!ws || !c) return;
    startReview(ws, props.repo, c);
    setReviewPanelOpen(true);
  };
  const discardReview = () => {
    const ws = state.activeWorkspaceId;
    const r = reviewHere();
    if (!ws || !r) return;
    if (
      r.comments.length > 0 &&
      !window.confirm(`Discard this review and its ${r.comments.length} comment(s)?`)
    ) {
      return;
    }
    cancelReview(ws);
    setReviewPanelOpen(false);
    setPendingLine(null);
  };
  const saveFileComment = () => {
    const ws = state.activeWorkspaceId;
    const p = pendingLine();
    const rel = relSelected();
    const body = pendingBody().trim();
    if (!ws || !p || rel == null || !body) return;
    addComment(ws, { path: rel, line: p.line, side: 'file', snippet: p.text, body });
    setPendingLine(null);
    setPendingBody('');
  };
  const addDiffComment = (c: { line: number; side: ReviewSide; snippet: string; body: string }) => {
    const ws = state.activeWorkspaceId;
    const path = diffPath();
    if (!ws || !path) return;
    addComment(ws, { ...c, path });
  };
  // Jump from a review-panel comment to its file.
  const openComment = (c: ReviewComment) => {
    const d = dir();
    if (!d) return;
    setMode('files');
    void openFile(joinPath(d, c.path));
  };
  const finishReview = (message: string) => {
    const ws = state.activeWorkspaceId;
    if (ws) cancelReview(ws);
    setFinishOpen(false);
    setReviewPanelOpen(false);
    notify('success', message);
  };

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

  // A pending line comment belongs to the file it was opened on.
  createEffect(() => {
    void selected();
    void dir();
    setPendingLine(null);
    setPendingBody('');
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
          <Show when={!reviewHere()}>
            <Button
              size="sm"
              variant="ghost"
              icon={ClipboardCheck}
              disabled={busy() || !checkout() || !!review()}
              title={
                review()
                  ? `A review is already active on "${review()!.repo}"`
                  : 'Start a code review of the selected checkout'
              }
              onClick={beginReview}
            >
              Start review
            </Button>
          </Show>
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

      <Show when={reviewHere()}>
        {(r) => (
          <div class="review-bar">
            <Badge tone="accent" dot>
              reviewing
            </Badge>
            <span class="review-bar-target col-mono" title="Checkout captured at review start">
              {r().checkout.branch ?? r().checkout.name} @ {r().checkout.head.slice(0, 7)}
            </span>
            <button
              type="button"
              class="review-bar-count"
              title="Show review comments"
              onClick={() => setReviewPanelOpen((v) => !v)}
            >
              <MessageSquare size={13} strokeWidth={1.5} />
              {r().comments.length} comment{r().comments.length === 1 ? '' : 's'}
            </button>
            <Show when={!reviewing()}>
              <span class="review-bar-hint">
                Switch back to "{r().checkout.name}" to add comments
              </span>
            </Show>
            <div class="review-bar-actions">
              <Button size="sm" variant="ghost" onClick={discardReview}>
                Discard
              </Button>
              <Button
                size="sm"
                variant="primary"
                disabled={r().comments.length === 0}
                title={r().comments.length === 0 ? 'Add at least one comment first' : undefined}
                onClick={() => setFinishOpen(true)}
              >
                Finish review
              </Button>
            </div>
          </div>
        )}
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
                <DiffView
                  text={diff()}
                  path={diffPath()}
                  review={
                    reviewing() && diffPath()
                      ? {
                          comments: () =>
                            reviewing()?.comments.filter((c) => c.path === diffPath()) ?? [],
                          onAdd: addDiffComment,
                        }
                      : undefined
                  }
                />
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
                  <CodeView
                    content={file()!.content ?? ''}
                    filename={file()!.path}
                    review={
                      reviewing()
                        ? {
                            lines: commentedFileLines,
                            onPick: (line, text) => {
                              setPendingLine({ line, text });
                              setPendingBody('');
                            },
                          }
                        : undefined
                    }
                  />
                </Show>
              </Show>
            </Show>
          </Show>
          <Show when={pendingLine()}>
            {(p) => (
              <div class="review-inline-editor">
                <div class="review-inline-target col-mono">
                  {relSelected()}:{p().line}
                  <span class="review-inline-snippet">{p().text.trim()}</span>
                </div>
                <textarea
                  class="task-textarea"
                  rows={3}
                  placeholder="Review comment…"
                  value={pendingBody()}
                  onInput={(e) => setPendingBody(e.currentTarget.value)}
                  onKeyDown={(e) => e.key === 'Escape' && setPendingLine(null)}
                  ref={(el) => setTimeout(() => el.focus())}
                />
                <div class="review-editor-actions">
                  <Button size="sm" variant="ghost" onClick={() => setPendingLine(null)}>
                    Cancel
                  </Button>
                  <Button
                    size="sm"
                    variant="primary"
                    disabled={!pendingBody().trim()}
                    onClick={saveFileComment}
                  >
                    Add comment
                  </Button>
                </div>
              </div>
            )}
          </Show>
        </div>
      </div>

      <Show when={reviewHere() && reviewPanelOpen()}>
        <div class="review-panel">
          <div class="review-panel-head">
            <span class="eyebrow">Review comments</span>
            <button
              type="button"
              class="review-panel-close"
              aria-label="Collapse review panel"
              onClick={() => setReviewPanelOpen(false)}
            >
              <X size={13} />
            </button>
          </div>
          <Show
            when={reviewHere()!.comments.length > 0}
            fallback={
              <div class="files-empty">
                No comments yet — open a file or a diff and click a line to comment on it.
              </div>
            }
          >
            <For each={reviewHere()!.comments}>
              {(c) => (
                <ReviewCommentRow
                  comment={c}
                  onOpen={() => openComment(c)}
                  onSave={(body) => {
                    const ws = state.activeWorkspaceId;
                    if (ws) updateComment(ws, c.id, body);
                  }}
                  onRemove={() => {
                    const ws = state.activeWorkspaceId;
                    if (ws) removeComment(ws, c.id);
                  }}
                />
              )}
            </For>
          </Show>
        </div>
      </Show>

      <Show when={finishOpen() && reviewHere()}>
        <ReviewFinishModal
          workspace={state.activeWorkspaceId!}
          review={reviewHere()!}
          onClose={() => setFinishOpen(false)}
          onDone={finishReview}
        />
      </Show>
      <ToastHost toast={toast} />
    </div>
  );
}

const SIDE_LABEL: Record<ReviewSide, { label: string; tone: 'neutral' | 'success' | 'danger' }> = {
  file: { label: 'file', tone: 'neutral' },
  add: { label: 'added', tone: 'success' },
  del: { label: 'removed', tone: 'danger' },
};

// One comment in the review panel: location (click → open the file), side
// badge, anchored snippet, body with inline edit/delete.
function ReviewCommentRow(props: {
  comment: ReviewComment;
  onOpen: () => void;
  onSave: (body: string) => void;
  onRemove: () => void;
}) {
  const [editing, setEditing] = createSignal(false);
  const [draft, setDraft] = createSignal('');
  const side = () => SIDE_LABEL[props.comment.side];
  return (
    <div class="review-comment">
      <div class="review-comment-head">
        <button
          type="button"
          class="review-comment-loc col-mono"
          title="Open this file"
          onClick={() => props.onOpen()}
        >
          {props.comment.path}:{props.comment.line}
          {props.comment.endLine != null && props.comment.endLine !== props.comment.line
            ? `-${props.comment.endLine}`
            : ''}
        </button>
        <Badge tone={side().tone}>{side().label}</Badge>
        <span class="review-comment-actions">
          <button
            type="button"
            title="Edit comment"
            onClick={() => {
              setDraft(props.comment.body);
              setEditing(true);
            }}
          >
            <Pencil size={13} strokeWidth={1.5} />
          </button>
          <button type="button" title="Delete comment" onClick={() => props.onRemove()}>
            <Trash2 size={13} strokeWidth={1.5} />
          </button>
        </span>
      </div>
      <div class="review-comment-snippet col-mono">{props.comment.snippet.trim() || ' '}</div>
      <Show when={editing()} fallback={<div class="review-comment-body">{props.comment.body}</div>}>
        <textarea
          class="task-textarea"
          rows={3}
          value={draft()}
          onInput={(e) => setDraft(e.currentTarget.value)}
          onKeyDown={(e) => e.key === 'Escape' && setEditing(false)}
        />
        <div class="review-editor-actions">
          <Button size="sm" variant="ghost" onClick={() => setEditing(false)}>
            Cancel
          </Button>
          <Button
            size="sm"
            variant="primary"
            disabled={!draft().trim()}
            onClick={() => {
              props.onSave(draft().trim());
              setEditing(false);
            }}
          >
            Save
          </Button>
        </div>
      </Show>
    </div>
  );
}
