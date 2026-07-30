import { createSignal, For, onMount, Show } from 'solid-js';
import { Archive } from 'lucide-solid';

import { Button } from '@forge/ui';
import { taskArchived, taskUnarchive } from '../../api/client';
import type { TaskItem } from '../../api/types';
import { taskman } from '../../state/taskman';
import { createResourceList } from '../../state/resourceList';
import type { Notify } from './notify';
import TagChip from './TagChip';

// Every card archived off this board, in one flat scrollable list (newest
// filed first — the daemon sorts them). The rows come from their own fetch,
// not the store: archived cards are deliberately absent from the board
// snapshot, which is what makes them disappear from the columns and counts.
// A row opens the ordinary task drawer (TaskDetail reads task.get, so an
// archived card resolves fine); the button restores it.
export default function ArchivesModal(props: { notify: Notify; onClose: () => void }) {
  const state = taskman.state;
  const archived = createResourceList<TaskItem>(() =>
    taskArchived(state.workspace!, taskman.activeBoardId() ?? undefined),
  );
  const [restoring, setRestoring] = createSignal<string | null>(null);

  onMount(() => void archived.reload());

  const open = (id: string) => {
    void taskman.openTask(id);
    props.onClose();
  };

  const unarchive = async (task: TaskItem) => {
    setRestoring(task.id);
    try {
      // The board converges on its own (task.unarchived → task_changed →
      // loadBoard); this list is ours to refetch.
      const done = await taskman.mutate(() => taskUnarchive(task.id));
      if (done !== undefined) {
        props.notify('success', `Restored "${task.title}"`);
        await archived.reload();
      }
    } finally {
      setRestoring(null);
    }
  };

  return (
    <div class="taskman-modal-backdrop" onClick={() => props.onClose()}>
      <div class="taskman-modal taskman-archives-modal" onClick={(e) => e.stopPropagation()}>
        <h2>
          <Archive size={14} strokeWidth={1.5} /> Archived cards
        </h2>
        <Show when={archived.error()}>
          <small>Couldn't load the archives: {archived.error()}</small>
        </Show>
        <Show
          when={archived.items().length > 0}
          fallback={
            <Show when={!archived.loading() && !archived.error()}>
              <p class="taskman-archives-empty">No archived cards on this board.</p>
            </Show>
          }
        >
          <div class="taskman-archives-list">
            <For each={archived.items()}>
              {(task) => (
                <div class="taskman-archive-row" onClick={() => open(task.id)}>
                  <div class="taskman-archive-main">
                    <span class="taskman-archive-title">{task.title}</span>
                    <div class="taskman-archive-meta">
                      <span class="col-mono">{task.id}</span>
                      <Show when={task.archived_at}>
                        <span class="taskman-archive-at">
                          archived {new Date(task.archived_at!).toLocaleString()}
                        </span>
                      </Show>
                      <For each={state.tags.filter((tag) => task.tags?.includes(tag.id))}>
                        {(tag) => <TagChip tag={tag} />}
                      </For>
                    </div>
                  </div>
                  <Button
                    variant="secondary"
                    size="sm"
                    disabled={restoring() === task.id}
                    onClick={(e: MouseEvent) => {
                      e.stopPropagation(); // the row itself opens the card
                      void unarchive(task);
                    }}
                  >
                    {restoring() === task.id ? 'Restoring…' : 'Unarchive'}
                  </Button>
                </div>
              )}
            </For>
          </div>
        </Show>
        <div class="taskman-modal-actions">
          <Button variant="ghost" size="sm" onClick={() => props.onClose()}>
            Close
          </Button>
        </div>
      </div>
    </div>
  );
}
