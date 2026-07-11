// Kanban card drag-and-drop state (module-scope signals; precedent:
// paneDrag.ts — one app instance). TaskCard captures the pointer and does all
// hit testing via elementFromPoint; these signals only drive rendering (the
// ghost, column highlights).

import { createSignal } from 'solid-js';

export interface TaskDrag {
  taskId: string;
  fromColumnId: string;
  title: string;
}

export const [taskDrag, setTaskDrag] = createSignal<TaskDrag | null>(null);
// Column currently under the pointer that the transition rules allow.
export const [dropColumnId, setDropColumnId] = createSignal<string | null>(null);
// Cursor position for the drag ghost (viewport px).
export const [taskDragPos, setTaskDragPos] = createSignal({ x: 0, y: 0 });
