import { createSignal, For, onMount, Show } from 'solid-js';
import { ArrowDown, ArrowUp, Plus, Trash2 } from 'lucide-solid';

import { Button, Card } from '@forge/ui';
import { taskDefaultsGet, taskDefaultsSet, taskdUnavailable } from '../../api/client';
import type { TaskColumnStatus, TaskDefaultColumn } from '../../api/types';
import type { Notify } from './notify';

const COLUMN_STATUSES: TaskColumnStatus[] = ['todo', 'in_progress', 'done'];

// Settings → Tasks → Default columns: the column blueprint copied into every
// newly created workspace board. Edited locally, saved as a whole list.
export default function TaskDefaultsPanel(props: { notify: Notify }) {
  const [columns, setColumns] = createSignal<TaskDefaultColumn[]>([]);
  const [loaded, setLoaded] = createSignal(false);
  const [offline, setOffline] = createSignal(false);
  const [dirty, setDirty] = createSignal(false);
  const [saving, setSaving] = createSignal(false);

  const load = async () => {
    try {
      setColumns(await taskDefaultsGet());
      setOffline(false);
      setLoaded(true);
      setDirty(false);
    } catch (e) {
      if (taskdUnavailable(e)) setOffline(true);
      else props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  };
  onMount(() => void load());

  const edit = (i: number, patch: Partial<TaskDefaultColumn>) => {
    setColumns((cols) => cols.map((c, idx) => (idx === i ? { ...c, ...patch } : c)));
    setDirty(true);
  };
  const moveRow = (i: number, delta: number) => {
    setColumns((cols) => {
      const next = [...cols];
      const [row] = next.splice(i, 1);
      next.splice(i + delta, 0, row);
      return next;
    });
    setDirty(true);
  };
  const removeRow = (i: number) => {
    setColumns((cols) => cols.filter((_, idx) => idx !== i));
    setDirty(true);
  };
  const addRow = () => {
    setColumns((cols) => [...cols, { name: '', status: 'todo' }]);
    setDirty(true);
  };

  const valid = () => columns().length > 0 && columns().every((c) => c.name.trim().length > 0);

  const save = async () => {
    if (!valid() || saving()) return;
    setSaving(true);
    try {
      await taskDefaultsSet(columns().map((c) => ({ ...c, name: c.name.trim() })));
      props.notify('success', 'Default columns saved');
      setDirty(false);
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  return (
    <Card title="Default columns" padded>
      <p class="ws-settings-hint">
        Applied to newly created workspaces. Existing boards keep their columns — edit those in each
        workspace's settings.
      </p>
      <Show
        when={!offline()}
        fallback={
          <div class="empty taskman-offline">
            <p>The aciddog-task daemon is not running.</p>
            <p class="col-mono">aciddog-task daemon</p>
            <Button variant="secondary" size="sm" onClick={() => void load()}>
              Retry
            </Button>
          </div>
        }
      >
        <Show when={loaded()}>
          <div class="column-rows">
            <For each={columns()}>
              {(col, i) => (
                <div class="column-row">
                  <input
                    class="ws-add-input"
                    placeholder="Column name"
                    value={col.name}
                    onInput={(e) => edit(i(), { name: e.currentTarget.value })}
                  />
                  <select
                    class="ws-add-input"
                    value={col.status}
                    onInput={(e) =>
                      edit(i(), { status: e.currentTarget.value as TaskColumnStatus })
                    }
                  >
                    <For each={COLUMN_STATUSES}>{(s) => <option value={s}>{s}</option>}</For>
                  </select>
                  <button
                    class="column-row-btn"
                    title="Move up"
                    aria-label="Move column up"
                    disabled={i() === 0}
                    onClick={() => moveRow(i(), -1)}
                  >
                    <ArrowUp size={13} strokeWidth={1.5} />
                  </button>
                  <button
                    class="column-row-btn"
                    title="Move down"
                    aria-label="Move column down"
                    disabled={i() === columns().length - 1}
                    onClick={() => moveRow(i(), 1)}
                  >
                    <ArrowDown size={13} strokeWidth={1.5} />
                  </button>
                  <button
                    class="column-row-btn"
                    title="Remove"
                    aria-label="Remove column"
                    disabled={columns().length <= 1}
                    onClick={() => removeRow(i())}
                  >
                    <Trash2 size={13} strokeWidth={1.5} />
                  </button>
                </div>
              )}
            </For>
          </div>
          <div class="ws-settings-row">
            <Button size="sm" variant="ghost" onClick={addRow}>
              <Plus size={13} /> Add column
            </Button>
            <Button
              size="sm"
              variant="primary"
              disabled={!dirty() || !valid() || saving()}
              onClick={() => void save()}
            >
              {saving() ? 'Saving…' : 'Save'}
            </Button>
          </div>
        </Show>
      </Show>
    </Card>
  );
}
