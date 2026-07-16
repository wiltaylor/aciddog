import { createSignal, For, Show } from 'solid-js';
import { Plus, Trash2 } from 'lucide-solid';

import { Button } from '@forge/ui';
import { taskTagCreate, taskTagDelete, taskTagsAddDefaults, taskTagUpdate } from '../../api/client';
import type { TaskTagColor } from '../../api/types';
import { TASK_TAG_COLORS } from '../../api/types';
import { taskman } from '../../state/taskman';
import { OfflineHint, type Notify } from '../taskman/notify';

export default function TagsSection(props: { notify: Notify }) {
  const state = taskman.state;
  const [name, setName] = createSignal('');
  const [color, setColor] = createSignal<TaskTagColor>('blue');
  const run = async (fn: () => Promise<unknown>, ok: string) => {
    const result = await taskman.mutate(fn);
    if (result !== undefined) props.notify('success', ok);
    return result;
  };
  const add = async () => {
    const board = taskman.activeBoardId();
    if (!board || !name().trim()) return;
    if (await run(() => taskTagCreate(board, name().trim(), color()), 'Tag added')) setName('');
  };
  return (
    <div class="ws-settings-section">
      <h2>Tags</h2>
      <p class="ws-settings-hint">
        Colored labels available to tasks on the active board. Moving a ticket to another board
        remaps its tags by name.
      </p>
      <Show when={state.available} fallback={<OfflineHint />}>
        <div class="column-rows">
          <For each={state.tags}>
            {(tag) => (
              <div class="column-row task-tag-row">
                <span class={`task-tag-swatch task-tag-${tag.color}`} />
                <input
                  class="ws-add-input"
                  value={tag.name}
                  onChange={(e) => {
                    const next = e.currentTarget.value.trim();
                    if (next && next !== tag.name)
                      void run(() => taskTagUpdate(tag.id, { name: next }), 'Tag renamed');
                  }}
                />
                <select
                  class="ws-add-input"
                  value={tag.color}
                  onInput={(e) =>
                    void run(
                      () => taskTagUpdate(tag.id, { color: e.currentTarget.value as TaskTagColor }),
                      'Tag color updated',
                    )
                  }
                >
                  <For each={TASK_TAG_COLORS}>{(c) => <option value={c}>{c}</option>}</For>
                </select>
                <button
                  class="column-row-btn"
                  title="Delete tag"
                  aria-label={`Delete ${tag.name}`}
                  onClick={() => {
                    if (window.confirm(`Delete tag "${tag.name}"? It will be removed from tasks.`))
                      void run(() => taskTagDelete(tag.id), 'Tag deleted');
                  }}
                >
                  <Trash2 size={13} strokeWidth={1.5} />
                </button>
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
            placeholder="New tag name"
            value={name()}
            onInput={(e) => setName(e.currentTarget.value)}
          />
          <select
            class="ws-add-input"
            value={color()}
            onInput={(e) => setColor(e.currentTarget.value as TaskTagColor)}
          >
            <For each={TASK_TAG_COLORS}>{(c) => <option value={c}>{c}</option>}</For>
          </select>
          <Button size="sm" variant="secondary" type="submit" disabled={!name().trim()}>
            <Plus size={13} /> Add tag
          </Button>
          <Button
            size="sm"
            variant="ghost"
            type="button"
            onClick={() =>
              void run(() => taskTagsAddDefaults(taskman.activeBoardId()!), 'Default tags added')
            }
          >
            Add defaults
          </Button>
        </form>
      </Show>
    </div>
  );
}
