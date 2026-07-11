import { createSignal, For, Show } from 'solid-js';
import { CornerDownRight, GitBranch, Plus } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import { taskMove } from '../../api/client';
import type { TaskItem } from '../../api/types';
import { taskman } from '../../state/taskman';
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
import TaskDetail from './TaskDetail';
import TaskForm from './TaskForm';
import TagChip from './TagChip';

// The kanban board: one scrollable row of columns, cards draggable between
// them. Movement is free — any other column is a legal drop; the column's
// status carries the workflow meaning. No optimistic move: POST
// /api/task/move and let the task_changed refetch reconcile. Column editing
// lives in the workspace settings page.
export default function KanbanBoard(props: {
  session: SessionStore;
  notify: Notify;
  onOpenChatLog?: (id: string) => void;
}) {
  const state = taskman.state;
  const [showTaskForm, setShowTaskForm] = createSignal(false);

  const agentName = (id: string | null | undefined) => {
    const agent = id ? state.agents.find((a) => a.id === id) : null;
    return id ? (agent?.definition ?? agent?.name ?? id) : null;
  };

  const move = async (taskId: string, to: string) => {
    const ok = await taskman.mutate(() => taskMove(taskId, to));
    if (!ok) props.notify('danger', 'Move failed');
  };

  // --- drag ------------------------------------------------------------------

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
      setDropColumnId(colId && colId !== task.column ? colId : null);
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

  const columnTasks = (colId: string) => state.tasks.filter((t) => t.column === colId);
  const doneIds = () => state.columns.filter((c) => c.status === 'done').map((c) => c.id);

  return (
    <div class="kanban-wrap">
      <div class="page-head">
        <div>
          <h1>Board</h1>
        </div>
        <div class="page-actions">
          <Button variant="primary" size="sm" icon={Plus} onClick={() => setShowTaskForm(true)}>
            Add task
          </Button>
        </div>
      </div>

      <div class="kanban-board">
        <For each={state.columns}>
          {(col) => (
            <div
              class="kanban-col"
              data-column-id={col.id}
              classList={{ 'is-drop-target': dropColumnId() === col.id }}
            >
              <div class="kanban-col-head">
                <span class="kanban-col-name">{col.name}</span>
                <Show when={col.status === 'done'}>
                  <Badge tone="success">done</Badge>
                </Show>
                <span class="kanban-col-count col-mono">{columnTasks(col.id).length}</span>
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
                      assignee={agentName(task.assignee)}
                      subtasks={state.tasks.filter((t) => t.parent === task.id)}
                      doneIds={doneIds()}
                      tags={state.tags.filter((tag) => task.tags?.includes(tag.id))}
                      onPointerDown={onCardPointerDown(task)}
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
        />
      </Show>
      <Show when={showTaskForm()}>
        <TaskForm
          session={props.session}
          notify={props.notify}
          onClose={() => setShowTaskForm(false)}
        />
      </Show>
    </div>
  );
}

function TaskCard(props: {
  task: TaskItem;
  parentTitle: string | null;
  assignee: string | null;
  subtasks: TaskItem[];
  doneIds: string[];
  tags: import('../../api/types').TaskTag[];
  onPointerDown: (e: PointerEvent) => void;
}) {
  const doneCount = () => props.subtasks.filter((t) => props.doneIds.includes(t.column)).length;
  return (
    <div
      class="task-card"
      classList={{ 'is-dragging': taskDrag()?.taskId === props.task.id }}
      onPointerDown={(e) => props.onPointerDown(e)}
    >
      <Show when={props.parentTitle}>
        <div class="task-card-parent">
          <CornerDownRight size={12} strokeWidth={1.5} /> {props.parentTitle}
        </div>
      </Show>
      <div class="task-card-title">{props.task.title}</div>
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
      <Show when={props.assignee || props.subtasks.length > 0}>
        <div class="task-card-meta">
          <Show when={props.assignee}>
            <span class="task-card-assignee">@{props.assignee}</span>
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
