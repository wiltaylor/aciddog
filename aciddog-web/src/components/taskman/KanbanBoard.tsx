import { createSignal, For, Show } from 'solid-js';
import { Columns3, CornerDownRight, Pencil, Plus } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import { taskMove } from '../../api/client';
import type { TaskColumn, TaskItem } from '../../api/types';
import { canMove, taskman } from '../../state/taskman';
import {
  dropColumnId,
  setDropColumnId,
  setTaskDrag,
  setTaskDragPos,
  taskDrag,
  taskDragPos,
} from '../../state/taskDrag';
import type { Notify } from './Tasks';
import ColumnEditor from './ColumnEditor';
import TaskDetail from './TaskDetail';
import TaskForm from './TaskForm';

// The kanban board: one scrollable row of columns, cards draggable between
// them. Drops are legal only where the column's transition rules allow —
// invalid columns dim while dragging. No optimistic move: POST /api/task/move
// and let the task_changed refetch reconcile (the daemon owns the rules).
export default function KanbanBoard(props: { notify: Notify }) {
  const state = taskman.state;
  const [showTaskForm, setShowTaskForm] = createSignal(false);
  const [editColumn, setEditColumn] = createSignal<TaskColumn | null | 'new'>(null);

  const agentName = (id: string | null | undefined) =>
    id ? (state.agents.find((a) => a.id === id)?.name ?? id) : null;

  const move = async (taskId: string, to: string) => {
    const ok = await taskman.mutate(() => taskMove(taskId, to));
    if (!ok) props.notify('danger', 'Move rejected by the board rules');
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
      setDropColumnId(
        colId && colId !== task.column && canMove(state.columns, task.column, colId) ? colId : null,
      );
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

  return (
    <div class="kanban-wrap">
      <div class="page-head">
        <div>
          <h1>Board</h1>
        </div>
        <div class="page-actions">
          <Button variant="ghost" size="sm" icon={Columns3} onClick={() => setEditColumn('new')}>
            Add column
          </Button>
          <Button variant="primary" size="sm" icon={Plus} onClick={() => setShowTaskForm(true)}>
            Add task
          </Button>
        </div>
      </div>

      <Show when={state.tasks.length === 0 && state.loaded}>
        <div class="empty">
          <p>No tasks yet.</p>
          <Button variant="secondary" size="sm" onClick={() => setShowTaskForm(true)}>
            Add task
          </Button>
        </div>
      </Show>

      <div class="kanban-board">
        <For each={state.columns}>
          {(col) => (
            <div
              class="kanban-col"
              data-column-id={col.id}
              classList={{
                'is-drop-target': dropColumnId() === col.id,
                'is-drop-disabled':
                  !!taskDrag() &&
                  taskDrag()!.fromColumnId !== col.id &&
                  !canMove(state.columns, taskDrag()!.fromColumnId, col.id),
              }}
            >
              <div class="kanban-col-head">
                <span class="kanban-col-name">{col.name}</span>
                <Show when={col.terminal}>
                  <Badge tone="neutral">done</Badge>
                </Show>
                <span class="kanban-col-count col-mono">{columnTasks(col.id).length}</span>
                <button
                  class="kanban-col-edit"
                  title={`Edit ${col.name}`}
                  aria-label={`Edit column ${col.name}`}
                  onClick={() => setEditColumn(col)}
                >
                  <Pencil size={13} strokeWidth={1.5} />
                </button>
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
                      terminalIds={state.columns.filter((c) => c.terminal).map((c) => c.id)}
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
        <TaskDetail notify={props.notify} />
      </Show>
      <Show when={showTaskForm()}>
        <TaskForm notify={props.notify} onClose={() => setShowTaskForm(false)} />
      </Show>
      <Show when={editColumn()}>
        <ColumnEditor
          column={editColumn() === 'new' ? null : (editColumn() as TaskColumn)}
          notify={props.notify}
          onClose={() => setEditColumn(null)}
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
  terminalIds: string[];
  onPointerDown: (e: PointerEvent) => void;
}) {
  const doneCount = () => props.subtasks.filter((t) => props.terminalIds.includes(t.column)).length;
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
