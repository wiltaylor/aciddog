import { createMemo, createSignal, For, onMount, Show } from 'solid-js';
import { Badge, Button } from '@forge/ui';

import {
  taskAttachmentAdd,
  taskBoard,
  taskBoards,
  taskCreate,
  taskdUnavailable,
} from '../api/client';
import type { TaskItem } from '../api/types';
import { reviewToMarkdown, type Review } from '../state/review';
import { textToBase64 } from './taskman/attachments';

// Finish-review dialog: attach the serialized review markdown to an existing
// ticket on one of the workspace's boards, or raise a new ticket carrying it.
// Either way the attachment is `code-review-<timestamp>.md`; a new ticket's
// description points the agent at it. On success the caller clears the
// review.
export default function ReviewFinishModal(props: {
  workspace: string;
  review: Review;
  onClose: () => void;
  onDone: (message: string) => void;
}) {
  const [tab, setTab] = createSignal<'existing' | 'new'>('existing');
  const [tasks, setTasks] = createSignal<{ task: TaskItem; board: string }[] | null>(null);
  const [loadError, setLoadError] = createSignal<string | null>(null);
  const [search, setSearch] = createSignal('');
  const [selectedId, setSelectedId] = createSignal<string | null>(null);
  const [error, setError] = createSignal('');
  const [busy, setBusy] = createSignal(false);

  const checkoutLabel = () => props.review.checkout.branch ?? props.review.checkout.name;
  const summary = () => {
    const files = new Set(props.review.comments.map((c) => c.path)).size;
    const n = props.review.comments.length;
    return `${n} comment${n === 1 ? '' : 's'} on ${files} file${files === 1 ? '' : 's'}`;
  };
  const filename = () =>
    `code-review-${props.review.startedAt.replace(/[:.]/g, '-').replace(/Z$/, '')}.md`;

  const [title, setTitle] = createSignal(
    `Code review: ${props.review.repo} (${props.review.checkout.name})`,
  );
  const [description, setDescription] = createSignal(
    `Code review of ${props.review.repo} (${checkoutLabel()} @ ` +
      `${props.review.checkout.head.slice(0, 8)}) — ${summary()}.\n\n` +
      `The full review is attached as \`${filename()}\`. Read that attachment ` +
      `and resolve every comment in it.`,
  );

  // All tickets across the workspace's boards, for the "existing" picker.
  onMount(async () => {
    try {
      const boards = await taskBoards(props.workspace);
      const snapshots = await Promise.all(
        boards.map((b) => taskBoard(props.workspace, b.id).then((s) => ({ meta: b, s }))),
      );
      setTasks(
        snapshots.flatMap(({ meta, s }) =>
          (s.tasks ?? []).map((task) => ({ task, board: meta.name })),
        ),
      );
      setLoadError(null);
    } catch (e) {
      setTasks([]);
      setLoadError(
        taskdUnavailable(e)
          ? 'The aciddog-task daemon is not running.'
          : e instanceof Error
            ? e.message
            : String(e),
      );
    }
  });

  const filtered = createMemo(() => {
    const q = search().trim().toLowerCase();
    const all = tasks() ?? [];
    if (!q) return all;
    return all.filter(
      ({ task }) => task.title.toLowerCase().includes(q) || task.id.toLowerCase().includes(q),
    );
  });

  const attach = (taskId: string) =>
    taskAttachmentAdd(
      taskId,
      filename(),
      'text/markdown',
      textToBase64(reviewToMarkdown(props.review)),
    );

  const submitExisting = async () => {
    const id = selectedId();
    if (!id || busy()) return;
    setBusy(true);
    try {
      await attach(id);
      const picked = (tasks() ?? []).find(({ task }) => task.id === id);
      props.onDone(`Review attached to "${picked?.task.title ?? id}"`);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const submitNew = async () => {
    if (!title().trim() || busy()) return;
    setBusy(true);
    try {
      const { task } = await taskCreate({
        workspace: props.workspace,
        title: title().trim(),
        description: description(),
      });
      await attach(task.id);
      props.onDone(`Ticket "${task.title}" raised with the review attached`);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div class="taskman-modal-backdrop" onClick={() => props.onClose()}>
      <div class="taskman-modal review-finish-modal" onClick={(e) => e.stopPropagation()}>
        <h2>Finish review</h2>
        <div class="review-finish-summary col-mono">
          {props.review.repo} · {checkoutLabel()} @ {props.review.checkout.head.slice(0, 8)} ·{' '}
          {summary()}
        </div>
        <div class="files-modes review-finish-tabs">
          <button
            classList={{ 'is-active': tab() === 'existing' }}
            onClick={() => setTab('existing')}
          >
            Attach to existing ticket
          </button>
          <button classList={{ 'is-active': tab() === 'new' }} onClick={() => setTab('new')}>
            Create new ticket
          </button>
        </div>

        <Show when={tab() === 'existing'}>
          <input
            class="finput"
            placeholder="Search tickets by title or id…"
            value={search()}
            onInput={(e) => setSearch(e.currentTarget.value)}
          />
          <Show when={tasks()} fallback={<div class="files-empty">Loading tickets…</div>}>
            <Show when={!loadError()} fallback={<div class="files-empty">{loadError()}</div>}>
              <div class="review-ticket-list">
                <Show
                  when={filtered().length > 0}
                  fallback={<div class="files-empty">No matching tickets.</div>}
                >
                  <For each={filtered()}>
                    {({ task, board }) => (
                      <button
                        type="button"
                        class="review-ticket-row"
                        classList={{ 'is-selected': selectedId() === task.id }}
                        onClick={() => setSelectedId(task.id)}
                      >
                        <span class="review-ticket-title">{task.title}</span>
                        <Badge tone="neutral">{board}</Badge>
                        <span class="col-mono review-ticket-id">{task.id}</span>
                      </button>
                    )}
                  </For>
                </Show>
              </div>
            </Show>
          </Show>
        </Show>

        <Show when={tab() === 'new'}>
          <label class="taskman-field">
            <span class="eyebrow">Title</span>
            <input
              class="finput"
              value={title()}
              onInput={(e) => setTitle(e.currentTarget.value)}
            />
          </label>
          <label class="taskman-field">
            <span class="eyebrow">Description</span>
            <textarea
              class="task-textarea"
              rows={6}
              value={description()}
              onInput={(e) => setDescription(e.currentTarget.value)}
            />
          </label>
        </Show>

        <Show when={error()}>
          <div class="workspace-inline-error">
            <span>{error()}</span>
          </div>
        </Show>

        <div class="taskman-modal-actions">
          <Button variant="ghost" size="sm" onClick={() => props.onClose()}>
            Cancel
          </Button>
          <Show
            when={tab() === 'existing'}
            fallback={
              <Button
                variant="primary"
                size="sm"
                disabled={busy() || !title().trim()}
                onClick={() => void submitNew()}
              >
                {busy() ? 'Creating…' : 'Create ticket'}
              </Button>
            }
          >
            <Button
              variant="primary"
              size="sm"
              disabled={busy() || !selectedId()}
              onClick={() => void submitExisting()}
            >
              {busy() ? 'Attaching…' : 'Attach review'}
            </Button>
          </Show>
        </div>
      </div>
    </div>
  );
}
