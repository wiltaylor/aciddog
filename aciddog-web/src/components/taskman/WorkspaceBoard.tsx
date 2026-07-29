import { onMount, Show } from 'solid-js';
import { X } from 'lucide-solid';

import { taskman } from '../../state/taskman';
import type { SessionStore } from '../../state/session';
import KanbanBoard from './KanbanBoard';
import { OfflineHint, ToastHost, createToast } from './notify';

// The active workspace's kanban board, as a full-width workspace sub-page
// (sidebar → Board). The taskman store already tracks the active workspace
// (App.tsx's setWorkspace effect); this is the page shell around KanbanBoard.
export default function WorkspaceBoard(props: {
  session: SessionStore;
  onOpenChatLog?: (id: string) => void;
  onOpenWorkspace?: () => void;
}) {
  const state = taskman.state;
  const { notify, toast } = createToast();

  // Opening the page always re-checks: the daemon may have come up since the
  // app loaded (its "now available" event doesn't reach clients that were
  // disconnected at the time).
  onMount(() => void taskman.recheck());

  return (
    <div class="board-page">
      <Show when={state.error}>
        <div class="main-error taskman-error">
          <span>{state.error}</span>
          <button
            class="main-error-x"
            title="Dismiss"
            aria-label="Dismiss error"
            onClick={() => taskman.clearError()}
          >
            <X size={14} strokeWidth={1.5} />
          </button>
        </div>
      </Show>
      <Show when={state.available} fallback={<OfflineHint />}>
        <KanbanBoard
          session={props.session}
          notify={notify}
          onOpenChatLog={props.onOpenChatLog}
          onOpenWorkspace={props.onOpenWorkspace}
        />
      </Show>
      <ToastHost toast={toast} />
    </div>
  );
}
