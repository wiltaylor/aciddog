import { createSignal, For, Show } from 'solid-js';
import {
  Archive,
  CornerDownRight,
  GitBranch,
  History,
  MessageCircleQuestion,
  OctagonPause,
  Plus,
} from 'lucide-solid';

import { Badge } from '@forge/ui';
import { taskArchiveColumn, taskBlock, taskMove, taskUnblock } from '../../api/client';
import type { TaskAgent, TaskItem } from '../../api/types';
import {
  allowedTransitions,
  doneColumnId,
  taskAgentBadge,
  taskman,
  unansweredQuestions,
} from '../../state/taskman';
import type { SessionStore } from '../../state/session';
import {
  dropColumnId,
  setDropColumnId,
  setTaskDrag,
  setTaskDragPos,
  taskDrag,
  taskDragPos,
} from '../../state/taskDrag';
import type { Notify } from './notify';
import ArchivesModal from './ArchivesModal';
import TaskDetail from './TaskDetail';
import TaskForm from './TaskForm';
import TagChip from './TagChip';

// The kanban board: one scrollable row of columns, cards draggable between
// them. The column a card sits in IS its status — the rightmost column is
// the done column. Moves are constrained to the source column's allowed
// transitions (adjacent by default); illegal drop targets grey out during a
// drag and the daemon enforces the same rule. No optimistic move: POST
// /api/task/move and let the task_changed refetch reconcile. Column editing
// lives in the workspace settings page.
export default function KanbanBoard(props: {
  session: SessionStore;
  notify: Notify;
  onOpenChatLog?: (id: string) => void;
  onOpenWorkspace?: () => void;
}) {
  const state = taskman.state;
  const [showTaskForm, setShowTaskForm] = createSignal(false);
  const [showArchives, setShowArchives] = createSignal(false);

  // The registered agent behind a task's assignee id, when the board snapshot
  // still knows it — cards fall back to the bare id (see `assigneeId`).
  const agentFor = (id: string | null | undefined) =>
    (id ? state.agents.find((a) => a.id === id) : null) ?? null;

  const move = async (taskId: string, to: string) => {
    const ok = await taskman.mutate(() => taskMove(taskId, to));
    if (!ok) props.notify('danger', 'Move failed');
  };

  // One-click toggle from the card. Blocking uses the bridge's default
  // reason; question-blocked cards can't toggle (answering is the unblock).
  const toggleBlock = async (task: TaskItem) => {
    const ok = await taskman.mutate(() =>
      task.blocked ? taskUnblock(task.id) : taskBlock(task.id),
    );
    if (!ok) props.notify('danger', task.blocked ? 'Unblock failed' : 'Block failed');
  };

  // --- drag ------------------------------------------------------------------

  const legalDrops = (fromColumnId: string) =>
    allowedTransitions(state.columns, fromColumnId).map((c) => c.id);

  const onCardPointerDown = (task: TaskItem) => (e: PointerEvent) => {
    if (e.button !== 0) return;
    const el = e.currentTarget as HTMLElement;
    const startX = e.clientX;
    const startY = e.clientY;
    let dragging = false;

    const onMove = (ev: PointerEvent) => {
      if (!dragging) {
        if (Math.abs(ev.clientX - startX) + Math.abs(ev.clientY - startY) < 6) return;
        dragging = true;
        el.setPointerCapture(e.pointerId);
        setTaskDrag({ taskId: task.id, fromColumnId: task.column, title: task.title });
      }
      setTaskDragPos({ x: ev.clientX, y: ev.clientY });
      const hit = document.elementFromPoint(ev.clientX, ev.clientY)?.closest('[data-column-id]');
      const colId = hit?.getAttribute('data-column-id') ?? null;
      setDropColumnId(colId && legalDrops(task.column).includes(colId) ? colId : null);
    };
    const onUp = () => {
      el.removeEventListener('pointermove', onMove);
      const dest = dropColumnId();
      setTaskDrag(null);
      setDropColumnId(null);
      if (dragging && dest) {
        void move(task.id, dest);
      } else if (!dragging) {
        void taskman.openTask(task.id); // plain click opens the drawer
      }
    };
    el.addEventListener('pointermove', onMove);
    el.addEventListener('pointerup', onUp, { once: true });
  };

  // Queued cards sink below active ones within a column.
  const columnTasks = (colId: string) => {
    const inCol = state.tasks.filter((t) => t.column === colId);
    return [...inCol.filter((t) => !t.queued_at), ...inCol.filter((t) => t.queued_at)];
  };
  // Mirrors the daemon's slot math: queued and blocked cards hold no slot.
  const activeCount = (colId: string) =>
    state.tasks.filter((t) => t.column === colId && !t.queued_at && !t.blocked).length;
  const queuedCount = (colId: string) =>
    state.tasks.filter((t) => t.column === colId && t.queued_at).length;
  const doneId = () => doneColumnId(state.columns);

  // Bulk-file the Done column. The confirm names the count because this acts on
  // the whole column, and the daemon leaves anything unsettled (assigned,
  // blocked, queued, awaiting answers, agent still running) behind — the
  // notification has to say so, or a partial archive reads as a bug.
  const archiveDone = async (columnId: string) => {
    const count = columnTasks(columnId).length;
    if (
      !window.confirm(`Archive ${count} card(s) in Done? They stay readable under View archives.`)
    )
      return;
    const result = await taskman.mutate(() => taskArchiveColumn(columnId));
    if (!result) return;
    const skipped = result.skipped?.length ?? 0;
    if (result.archived === 0 && skipped > 0) {
      // Nothing moved: the click looks ignored unless the toast says why.
      props.notify(
        'danger',
        `Nothing to archive — ${skipped} card(s) are still assigned, blocked or running`,
      );
    } else if (skipped > 0) {
      props.notify(
        'success',
        `Archived ${result.archived}, skipped ${skipped} (assigned, blocked or still running)`,
      );
    } else {
      props.notify('success', `Archived ${result.archived}`);
    }
  };

  const boardName = () =>
    state.boards.find((b) => b.id === taskman.activeBoardId())?.name ?? 'Board';

  return (
    <div class="kanban-wrap">
      <div class="page-head">
        <div>
          <h1>{boardName()}</h1>
        </div>
      </div>

      <div class="kanban-board">
        <For each={state.columns}>
          {(col) => (
            <div
              class="kanban-col"
              data-column-id={col.id}
              classList={{
                'is-drop-target': dropColumnId() === col.id,
                'is-drop-illegal':
                  taskDrag() != null &&
                  col.id !== taskDrag()!.fromColumnId &&
                  !legalDrops(taskDrag()!.fromColumnId).includes(col.id),
              }}
              title={col.description || undefined}
            >
              <div class="kanban-col-head">
                <span class="kanban-col-name">{col.name}</span>
                <Show when={col.id === doneId()}>
                  <Badge tone="success">done</Badge>
                </Show>
                <Show when={col.agent}>
                  <span class="kanban-col-agent" title="Tasks entering here take on this agent">
                    @{col.agent}
                  </span>
                </Show>
                <Show when={col.script}>
                  <span class="kanban-col-agent" title="Script run when tasks enter this column">
                    ${col.script}
                  </span>
                </Show>
                <span
                  class="kanban-col-count col-mono"
                  classList={{
                    'is-full': col.max_tasks != null && activeCount(col.id) >= col.max_tasks,
                  }}
                >
                  {activeCount(col.id)}
                  {col.max_tasks != null ? `/${col.max_tasks}` : ''}
                  {queuedCount(col.id) > 0 ? ` +${queuedCount(col.id)} queued` : ''}
                </span>
                {/* Archiving is a Done-column concept, so its buttons live in
                  that column's heading rather than the page head. View
                  archives stays enabled on an empty Done — there may still be
                  archives to read. */}
                <Show when={col.id === doneId()}>
                  <button
                    type="button"
                    class="kanban-col-add"
                    title="Archive every settled card in Done"
                    aria-label="Archive Done"
                    disabled={columnTasks(col.id).length === 0}
                    onClick={() => void archiveDone(col.id)}
                  >
                    <Archive size={13} />
                  </button>
                  <button
                    type="button"
                    class="kanban-col-add"
                    title="View archived cards"
                    aria-label="View archives"
                    onClick={() => setShowArchives(true)}
                  >
                    <History size={13} />
                  </button>
                </Show>
                {/* New tasks land in the leftmost column by default (the
                  daemon picks `columns(board).first()`), so that column's
                  heading carries the board's only add button. */}
                <Show when={col.id === state.columns[0]?.id}>
                  <button
                    type="button"
                    class="kanban-col-add"
                    title="Add task"
                    aria-label="Add task"
                    onClick={() => setShowTaskForm(true)}
                  >
                    <Plus size={13} />
                  </button>
                </Show>
              </div>
              <div class="kanban-col-body">
                <For each={columnTasks(col.id)}>
                  {(task) => (
                    <TaskCard
                      task={task}
                      parentTitle={
                        task.parent
                          ? (state.tasks.find((t) => t.id === task.parent)?.title ?? task.parent)
                          : null
                      }
                      assignee={agentFor(task.assignee)}
                      assigneeId={task.assignee ?? null}
                      subtasks={state.tasks.filter((t) => t.parent === task.id)}
                      doneId={doneId()}
                      tags={state.tags.filter((tag) => task.tags?.includes(tag.id))}
                      onPointerDown={onCardPointerDown(task)}
                      onToggleBlock={() => void toggleBlock(task)}
                    />
                  )}
                </For>
              </div>
            </div>
          )}
        </For>
      </div>

      <Show when={taskDrag()}>
        <div
          class="drag-ghost"
          style={{ left: `${taskDragPos().x}px`, top: `${taskDragPos().y}px` }}
        >
          {taskDrag()!.title}
        </div>
      </Show>

      <Show when={state.detailId}>
        <TaskDetail
          session={props.session}
          notify={props.notify}
          onOpenChatLog={props.onOpenChatLog}
          onOpenWorkspace={props.onOpenWorkspace}
        />
      </Show>
      <Show when={showTaskForm()}>
        <TaskForm
          session={props.session}
          notify={props.notify}
          onClose={() => setShowTaskForm(false)}
        />
      </Show>
      <Show when={showArchives()}>
        <ArchivesModal notify={props.notify} onClose={() => setShowArchives(false)} />
      </Show>
    </div>
  );
}

// Exported for the component test; the board is its only real caller.
// `assignee` is the registered agent (absent when the snapshot no longer
// carries it), `assigneeId` the raw id the card falls back to for the name.
export function TaskCard(props: {
  task: TaskItem;
  parentTitle: string | null;
  assignee: TaskAgent | null;
  assigneeId: string | null;
  subtasks: TaskItem[];
  doneId: string | null;
  tags: import('../../api/types').TaskTag[];
  onPointerDown: (e: PointerEvent) => void;
  onToggleBlock: () => void;
}) {
  const doneCount = () => props.subtasks.filter((t) => t.column === props.doneId).length;
  const openQuestions = () => unansweredQuestions(props.task).length;
  const assigneeName = () => props.assignee?.definition ?? props.assignee?.name ?? props.assigneeId;
  return (
    <div
      class="task-card"
      classList={{
        'is-dragging': taskDrag()?.taskId === props.task.id,
        'is-queued': !!props.task.queued_at,
      }}
      onPointerDown={(e) => props.onPointerDown(e)}
    >
      <Show when={!props.task.blocked}>
        <button
          type="button"
          class="task-card-block-btn"
          title="Block"
          onPointerDown={(e) => e.stopPropagation()}
          onClick={() => props.onToggleBlock()}
        >
          <OctagonPause size={11} />
        </button>
      </Show>
      <Show when={props.parentTitle}>
        <div class="task-card-parent">
          <CornerDownRight size={12} strokeWidth={1.5} /> {props.parentTitle}
        </div>
      </Show>
      <div class="task-card-identity">
        <span class="task-card-id">{props.task.id}</span>
        <Show when={props.task.worktree}>
          <span class="task-card-worktree" title="Assigned worktree">
            <GitBranch size={10} /> {props.task.worktree}
          </span>
        </Show>
      </div>
      <div class="task-card-title">{props.task.title}</div>
      <Show when={props.task.blocked || props.task.queued_at || openQuestions() > 0}>
        <div class="task-card-labels">
          <Show
            when={props.task.blocked && openQuestions() === 0}
            fallback={
              <Show when={props.task.blocked}>
                <Badge tone="warning">
                  <OctagonPause size={11} /> blocked
                </Badge>
              </Show>
            }
          >
            <button
              type="button"
              class="task-blocked-toggle"
              title={`Blocked: ${props.task.blocked!.reason} — click to unblock`}
              onPointerDown={(e) => e.stopPropagation()}
              onClick={() => props.onToggleBlock()}
            >
              <Badge tone="warning">
                <OctagonPause size={11} /> blocked
              </Badge>
            </button>
          </Show>
          <Show when={openQuestions() > 0}>
            <span class="task-card-questions" title="Questions awaiting your answer">
              <MessageCircleQuestion size={11} />
              {openQuestions()}
            </span>
          </Show>
          <Show when={props.task.queued_at}>
            <Badge tone="neutral">queued</Badge>
          </Show>
        </div>
      </Show>
      <Show when={props.task.repository || props.tags.length > 0}>
        <div class="task-card-labels">
          <Show when={props.task.repository}>
            <span class="task-card-repo">
              <GitBranch size={11} />
              {props.task.repository}
            </span>
          </Show>
          <For each={props.tags}>{(tag) => <TagChip tag={tag} />}</For>
        </div>
      </Show>
      <Show when={props.assigneeId || props.subtasks.length > 0}>
        <div class="task-card-meta">
          <Show when={props.assigneeId}>
            <span class="task-card-assignee">@{assigneeName()}</span>
          </Show>
          {/* The assignee's live aciddog-run state, mirrored by the daemon —
            `agent.changed` events already drive the board refetch, so this
            badge follows the agent with no polling of its own. */}
          <Show when={props.assignee}>
            {(agent) => (
              <Badge tone={taskAgentBadge(agent()).tone} dot>
                {taskAgentBadge(agent()).label}
              </Badge>
            )}
          </Show>
          <Show when={props.subtasks.length > 0}>
            <span class="col-mono">
              {doneCount()}/{props.subtasks.length} subtasks
            </span>
          </Show>
        </div>
      </Show>
    </div>
  );
}
