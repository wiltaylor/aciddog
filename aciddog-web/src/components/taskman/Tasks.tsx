import { createSignal, onCleanup, onMount, Show } from 'solid-js';
import { ArrowLeft, Bot, Inbox, LayoutTemplate, SquareKanban, X } from 'lucide-solid';

import { Badge, Button, Toast } from '@forge/ui';
import { taskman } from '../../state/taskman';
import KanbanBoard from './KanbanBoard';
import MailboxesPanel from './MailboxesPanel';
import AgentsPanel from './AgentsPanel';
import TemplatesPanel from './TemplatesPanel';

export type TasksPage = 'board' | 'mailboxes' | 'agents' | 'templates';

export type Notify = (tone: 'success' | 'danger', text: string) => void;

// Full-screen Tasks section: kanban board, mailboxes, agents and ephemeral
// agent templates, backed by the aciddog-task daemon through the bridge's
// /api/task/* routes. Same shell pattern as Settings (left nav + panels).
export default function Tasks(props: { onClose: () => void; initialPage?: TasksPage }) {
  const [page, setPage] = createSignal<TasksPage>(props.initialPage ?? 'board');
  const [toast, setToast] = createSignal<{ tone: 'success' | 'danger'; text: string } | null>(null);
  const state = taskman.state;

  let toastTimer: number | undefined;
  const notify: Notify = (tone, text) => {
    setToast({ tone, text });
    if (toastTimer != null) clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => setToast(null), 3500);
  };
  onCleanup(() => toastTimer != null && clearTimeout(toastTimer));

  // Opening the section always re-checks: the daemon may have come up since
  // the page loaded (its "now available" event doesn't reach clients that
  // were disconnected at the time).
  onMount(() => void taskman.recheck());

  const unreadUser = taskman.unreadUser;

  return (
    <div class="settings-view">
      <div class="settings-topbar">
        <button
          class="ftopbar-icon-btn"
          title="Back to dashboard"
          aria-label="Back to dashboard"
          onClick={() => props.onClose()}
        >
          <ArrowLeft size={16} strokeWidth={1.5} />
        </button>
        <h1>Tasks</h1>
      </div>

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
        <div class="settings-layout" classList={{ 'is-wide': page() === 'board' }}>
          <nav class="settings-nav">
            <div class="eyebrow">Work</div>
            <a classList={{ 'is-active': page() === 'board' }} onClick={() => setPage('board')}>
              <SquareKanban size={14} strokeWidth={1.5} /> Board
            </a>
            <a
              classList={{ 'is-active': page() === 'mailboxes' }}
              onClick={() => setPage('mailboxes')}
            >
              <Inbox size={14} strokeWidth={1.5} /> Mailboxes
              <Show when={unreadUser() > 0}>
                <Badge tone="accent">{unreadUser()}</Badge>
              </Show>
            </a>
            <div class="eyebrow">Agents</div>
            <a classList={{ 'is-active': page() === 'agents' }} onClick={() => setPage('agents')}>
              <Bot size={14} strokeWidth={1.5} /> Agents
            </a>
            <a
              classList={{ 'is-active': page() === 'templates' }}
              onClick={() => setPage('templates')}
            >
              <LayoutTemplate size={14} strokeWidth={1.5} /> Templates
            </a>
          </nav>

          <div class="settings-content">
            <Show when={page() === 'board'}>
              <KanbanBoard notify={notify} />
            </Show>
            <Show when={page() === 'mailboxes'}>
              <MailboxesPanel notify={notify} />
            </Show>
            <Show when={page() === 'agents'}>
              <AgentsPanel
                notify={notify}
                openBoardTask={(id) => {
                  setPage('board');
                  void taskman.openTask(id);
                }}
              />
            </Show>
            <Show when={page() === 'templates'}>
              <TemplatesPanel notify={notify} />
            </Show>
          </div>
        </div>
      </Show>

      <Show when={toast()}>
        <div class="cfg-toast">
          <Toast tone={toast()!.tone}>{toast()!.text}</Toast>
        </div>
      </Show>
    </div>
  );
}

function OfflineHint() {
  return (
    <div class="empty taskman-offline">
      <p>The aciddog-task daemon is not running.</p>
      <p class="col-mono">aciddog-task daemon</p>
      <Button variant="secondary" size="sm" onClick={() => void taskman.recheck()}>
        Retry
      </Button>
    </div>
  );
}
