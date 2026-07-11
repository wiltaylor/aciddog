import { createSignal, For, Show } from 'solid-js';

import { Button, Input } from '@forge/ui';
import { taskColumnCreate, taskColumnDelete, taskColumnUpdate } from '../../api/client';
import type { TaskColumn } from '../../api/types';
import { taskman } from '../../state/taskman';
import type { Notify } from './Tasks';

// Modal for creating/editing a column: name, terminal flag, and the
// transition rules (which columns cards here may move to).
export default function ColumnEditor(props: {
  column: TaskColumn | null; // null = create
  notify: Notify;
  onClose: () => void;
}) {
  const state = taskman.state;
  const [name, setName] = createSignal(props.column?.name ?? '');
  const [terminal, setTerminal] = createSignal(props.column?.terminal ?? false);
  const [allowed, setAllowed] = createSignal<string[]>(props.column?.transitions_to ?? []);

  const toggleAllowed = (id: string) =>
    setAllowed((prev) => (prev.includes(id) ? prev.filter((x) => x !== id) : [...prev, id]));

  const others = () => state.columns.filter((c) => c.id !== props.column?.id);

  const submit = async () => {
    const n = name().trim();
    if (!n) return;
    const ok = await taskman.mutate(async () => {
      if (props.column) {
        return taskColumnUpdate(props.column.id, {
          name: n,
          terminal: terminal(),
          transitions_to: allowed(),
        });
      }
      const created = await taskColumnCreate(n, { terminal: terminal() });
      // Transition rules reference other columns, so they're a second call.
      if (allowed().length > 0) {
        await taskColumnUpdate(created.column.id, { transitions_to: allowed() });
      }
      return created;
    });
    if (ok) {
      props.notify('success', props.column ? 'Column updated' : 'Column created');
      props.onClose();
    }
  };

  const remove = async () => {
    if (!props.column) return;
    if (!window.confirm(`Delete column "${props.column.name}"? It must be empty.`)) return;
    const ok = await taskman.mutate(() => taskColumnDelete(props.column!.id));
    if (ok) {
      props.notify('success', 'Column deleted');
      props.onClose();
    }
  };

  return (
    <div class="taskman-modal-backdrop" onClick={() => props.onClose()}>
      <div class="taskman-modal" onClick={(e) => e.stopPropagation()}>
        <h2>{props.column ? `Edit ${props.column.name}` : 'New column'}</h2>
        <Input
          label="Name"
          value={name()}
          onInput={(e: InputEvent) => setName((e.currentTarget as HTMLInputElement).value)}
        />
        <label class="taskman-check">
          <input
            type="checkbox"
            checked={terminal()}
            onInput={(e) => setTerminal(e.currentTarget.checked)}
          />
          <span>
            Terminal column — entering it completes the task (ephemeral agents are destroyed)
          </span>
        </label>
        <div class="taskman-field">
          <span class="eyebrow">Cards here may move to</span>
          <For each={others()}>
            {(c) => (
              <label class="taskman-check">
                <input
                  type="checkbox"
                  checked={allowed().includes(c.id)}
                  onInput={() => toggleAllowed(c.id)}
                />
                <span>{c.name}</span>
              </label>
            )}
          </For>
          <Show when={others().length === 0}>
            <span class="taskman-muted">No other columns yet.</span>
          </Show>
        </div>
        <div class="taskman-modal-actions">
          <Show when={props.column}>
            <Button variant="danger" size="sm" onClick={() => void remove()}>
              Delete
            </Button>
          </Show>
          <span class="taskman-modal-spacer" />
          <Button variant="ghost" size="sm" onClick={() => props.onClose()}>
            Cancel
          </Button>
          <Button variant="primary" size="sm" onClick={() => void submit()}>
            {props.column ? 'Save' : 'Create'}
          </Button>
        </div>
      </div>
    </div>
  );
}
