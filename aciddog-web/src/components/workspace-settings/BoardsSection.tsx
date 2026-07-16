import { createSignal, For, Show } from 'solid-js';
import { Plus, Trash2 } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import { taskBoardCreate, taskBoardDelete, taskBoardRename } from '../../api/client';
import { taskman } from '../../state/taskman';
import { OfflineHint, type Notify } from '../taskman/notify';

// The workspace's boards: one flow each. Create, rename and delete; every
// board's columns are edited below in "Board columns".
export default function BoardsSection(props: { notify: Notify }) {
  const state = taskman.state;
  const [name, setName] = createSignal('');
  const run = async (fn: () => Promise<unknown>, ok: string) => {
    const result = await taskman.mutate(fn);
    if (result !== undefined) props.notify('success', ok);
    else if (state.error) props.notify('danger', state.error);
    return result;
  };
  const add = async () => {
    const ws = state.workspace;
    const n = name().trim();
    if (!ws || !n) return;
    if (await run(() => taskBoardCreate(ws, n), 'Board created')) setName('');
  };
  const rename = (id: string, next: string, prev: string) => {
    const n = next.trim();
    if (!n || n === prev) return;
    void run(() => taskBoardRename(id, n), 'Board renamed');
  };
  const remove = (id: string, boardName: string) => {
    if (
      !window.confirm(
        `Delete board "${boardName}" with all of its columns and tasks? This cannot be undone.`,
      )
    )
      return;
    void run(() => taskBoardDelete(id), 'Board deleted');
  };
  return (
    <div class="ws-settings-section">
      <h2>Boards</h2>
      <p class="ws-settings-hint">
        Separate flows for this workspace's tickets — each board has its own columns. Boards show up
        under <em>Board</em> in the sidebar; move tickets between them from the ticket drawer.
      </p>
      <Show when={state.available} fallback={<OfflineHint />}>
        <div class="column-rows">
          <For each={state.boards}>
            {(b) => (
              <div class="column-row">
                <input
                  class="ws-add-input"
                  value={b.name}
                  onChange={(e) => rename(b.id, e.currentTarget.value, b.name)}
                />
                <Show when={b.id === state.workspace}>
                  <Badge tone="neutral">default</Badge>
                </Show>
                <Show when={b.id !== state.workspace}>
                  <button
                    class="column-row-btn"
                    title="Delete board"
                    aria-label={`Delete ${b.name}`}
                    onClick={() => remove(b.id, b.name)}
                  >
                    <Trash2 size={13} strokeWidth={1.5} />
                  </button>
                </Show>
              </div>
            )}
          </For>
        </div>
        <form
          class="ws-settings-row"
          onSubmit={(e) => {
            e.preventDefault();
            void add();
          }}
        >
          <input
            class="ws-add-input"
            placeholder="New board name"
            value={name()}
            onInput={(e) => setName(e.currentTarget.value)}
          />
          <Button size="sm" variant="secondary" type="submit" disabled={!name().trim()}>
            <Plus size={13} /> Add board
          </Button>
        </form>
      </Show>
    </div>
  );
}
