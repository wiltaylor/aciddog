import { createSignal, For } from 'solid-js';

import { Button, Input } from '@forge/ui';
import { taskCreate } from '../../api/client';
import { taskman } from '../../state/taskman';
import type { Notify } from './notify';

// Modal for creating a task on the active workspace's board: title, optional
// description and starting column.
export default function TaskForm(props: { notify: Notify; onClose: () => void }) {
  const state = taskman.state;
  const [title, setTitle] = createSignal('');
  const [desc, setDesc] = createSignal('');
  const [column, setColumn] = createSignal('');

  const submit = async () => {
    const t = title().trim();
    if (!t || !state.workspace) return;
    const created = await taskman.mutate(() =>
      taskCreate({
        workspace: state.workspace!,
        title: t,
        description: desc(),
        ...(column() ? { column: column() } : {}),
      }),
    );
    if (created) {
      props.notify('success', 'Task created');
      props.onClose();
    }
  };

  return (
    <div class="taskman-modal-backdrop" onClick={() => props.onClose()}>
      <div class="taskman-modal" onClick={(e) => e.stopPropagation()}>
        <h2>New task</h2>
        <Input
          label="Title"
          value={title()}
          onInput={(e: InputEvent) => setTitle((e.currentTarget as HTMLInputElement).value)}
          onKeyDown={(e: KeyboardEvent) => e.key === 'Enter' && void submit()}
        />
        <label class="taskman-field">
          <span class="eyebrow">Description</span>
          <textarea
            class="task-textarea"
            rows={4}
            value={desc()}
            onInput={(e) => setDesc(e.currentTarget.value)}
          />
        </label>
        <label class="taskman-field">
          <span class="eyebrow">Column</span>
          <select
            class="task-select"
            value={column()}
            onInput={(e) => setColumn(e.currentTarget.value)}
          >
            <option value="">First column</option>
            <For each={state.columns}>{(c) => <option value={c.id}>{c.name}</option>}</For>
          </select>
        </label>
        <div class="taskman-modal-actions">
          <Button variant="ghost" size="sm" onClick={() => props.onClose()}>
            Cancel
          </Button>
          <Button variant="primary" size="sm" onClick={() => void submit()}>
            Create
          </Button>
        </div>
      </div>
    </div>
  );
}
