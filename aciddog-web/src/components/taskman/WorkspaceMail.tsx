import { createEffect, createMemo, createSignal, For, onMount, Show } from 'solid-js';
import { Archive, Bot, Send, User, X } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import { taskMailSend } from '../../api/client';
import { taskman } from '../../state/taskman';
import { OfflineHint, ToastHost, createToast } from './notify';

// The active workspace's mail: your inbox filtered to this workspace's agents
// plus one thread per agent. Agent threads show both directions and take a
// compose box (user → agent — the agent's idle driver types it into its
// terminal). Opening the inbox acks exactly the messages shown here, so other
// workspaces' unread badges are untouched.
export default function WorkspaceMail() {
  const state = taskman.state;
  const { notify, toast } = createToast();
  const [draft, setDraft] = createSignal('');

  onMount(() => void taskman.recheck());

  const wsAgents = createMemo(() => (state.workspace ? taskman.agentsFor(state.workspace) : []));
  const wsAgentIds = createMemo(() => new Set(wsAgents().map((a) => a.id)));

  // The user inbox restricted to this workspace's agents (+ system notices).
  const inboxMessages = createMemo(() =>
    state.userInbox.filter((m) => m.from === 'system' || wsAgentIds().has(m.from)),
  );
  const inboxUnread = createMemo(() => inboxMessages().filter((m) => !m.acked_at));

  const boxFor = (a: (typeof state.allAgents)[number]) => ({
    id: a.id,
    name: a.name,
    unread: state.unread[a.id] ?? 0,
    archived: a.mailbox_status === 'archived',
    online: a.status === 'online',
  });
  const activeBoxes = createMemo(() =>
    wsAgents()
      .filter((a) => a.mailbox_status === 'active')
      .map(boxFor),
  );
  const sessionBoxes = createMemo(() =>
    wsAgents()
      .filter((a) => !a.mailbox_status)
      .map(boxFor),
  );
  const archivedBoxes = createMemo(() =>
    wsAgents()
      .filter((a) => a.mailbox_status === 'archived')
      .map(boxFor),
  );
  const boxes = createMemo(() => [
    { id: 'user', name: 'You', unread: inboxUnread().length, archived: false, online: true },
    ...activeBoxes(),
    ...sessionBoxes(),
    ...archivedBoxes(),
  ]);

  const selected = () => state.selectedBox;
  const selectedName = () => boxes().find((b) => b.id === selected())?.name ?? '';
  const selectedArchived = () => boxes().find((b) => b.id === selected())?.archived ?? false;

  // Viewing the inbox is the ack — but only for the messages visible here.
  createEffect(() => {
    if (selected() !== 'user') return;
    const ids = inboxUnread().map((m) => m.id);
    if (ids.length > 0) void taskman.ackUser(ids);
  });

  const actorName = (actor: string) => {
    if (actor === 'user') return 'you';
    if (actor === 'system') return 'system';
    return state.allAgents.find((a) => a.id === actor)?.name ?? actor;
  };

  const send = async () => {
    const to = selected();
    const body = draft().trim();
    if (!to || to === 'user' || !body) return;
    const sent = await taskman.mutate(() => taskMailSend(to, body));
    if (sent) {
      setDraft('');
      notify('success', `Sent to ${selectedName()}`);
    }
  };

  // The user box shows the workspace-filtered inbox; agent boxes show the
  // store's fetched thread.
  const visibleThread = createMemo(() => (selected() === 'user' ? inboxMessages() : state.thread));

  return (
    <div class="mail-page">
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
        <div class="mail-layout">
          <div class="mail-list">
            <div class="eyebrow">Mailboxes</div>
            <MailboxRows
              boxes={[
                {
                  id: 'user',
                  name: 'You',
                  unread: inboxUnread().length,
                  archived: false,
                  online: true,
                },
              ]}
              selected={selected()}
              onSelect={(id) => void taskman.openBox(id)}
              user
            />
            <Show when={activeBoxes().length > 0}>
              <div class="mail-list-section">
                <Bot size={11} /> Agents
              </div>
              <MailboxRows
                boxes={activeBoxes()}
                selected={selected()}
                onSelect={(id) => void taskman.openBox(id)}
              />
            </Show>
            <Show when={sessionBoxes().length > 0}>
              <div class="mail-list-section">Sessions</div>
              <MailboxRows
                boxes={sessionBoxes()}
                selected={selected()}
                onSelect={(id) => void taskman.openBox(id)}
              />
            </Show>
            <Show when={archivedBoxes().length > 0}>
              <div class="mail-list-section">
                <Archive size={11} /> Archived
              </div>
              <MailboxRows
                boxes={archivedBoxes()}
                selected={selected()}
                onSelect={(id) => void taskman.openBox(id)}
              />
            </Show>
          </div>

          <div class="mail-thread-wrap">
            <Show when={selected()} fallback={<div class="empty">Select a mailbox.</div>}>
              <div class="mail-thread">
                <Show when={visibleThread().length === 0}>
                  <div class="empty">No messages yet.</div>
                </Show>
                <For each={visibleThread()}>
                  {(msg) => (
                    <div class="mail-msg" classList={{ 'is-user': msg.from === 'user' }}>
                      <div class="mail-msg-head">
                        <span class="mail-msg-from">{actorName(msg.from)}</span>
                        <span class="col-mono mail-msg-at">{msg.sent_at}</span>
                        <Show when={msg.task}>
                          <span class="col-mono mail-msg-task">re {msg.task}</span>
                        </Show>
                        <Show when={selected() === 'user' && !msg.acked_at}>
                          <Badge tone="accent">new</Badge>
                        </Show>
                      </div>
                      <div class="mail-msg-body">{msg.body}</div>
                    </div>
                  )}
                </For>
              </div>
              <Show when={selected() !== 'user' && !selectedArchived()}>
                <div class="mail-compose">
                  <input
                    class="finput mail-compose-input"
                    placeholder={`Message ${selectedName()}…`}
                    value={draft()}
                    onInput={(e) => setDraft(e.currentTarget.value)}
                    onKeyDown={(e) => e.key === 'Enter' && void send()}
                  />
                  <Button variant="secondary" size="sm" icon={Send} onClick={() => void send()}>
                    Send
                  </Button>
                </div>
              </Show>
            </Show>
          </div>
        </div>
      </Show>
      <ToastHost toast={toast} />
    </div>
  );
}

type MailBoxRow = {
  id: string;
  name: string;
  unread: number;
  archived: boolean;
  online: boolean;
};

function MailboxRows(props: {
  boxes: MailBoxRow[];
  selected: string | null;
  onSelect: (id: string) => void;
  user?: boolean;
}) {
  return (
    <For each={props.boxes}>
      {(box) => (
        <a
          class="mail-box"
          classList={{ 'is-active': props.selected === box.id, 'is-archived': box.archived }}
          onClick={() => props.onSelect(box.id)}
        >
          <Show when={props.user}>
            <User size={14} strokeWidth={1.5} />
          </Show>
          <span class="mail-box-name">{box.name}</span>
          <Show when={!props.user && !box.archived}>
            <span class="mail-box-presence" classList={{ 'is-online': box.online }} />
          </Show>
          <Show when={box.unread > 0}>
            <Badge tone="accent">{box.unread}</Badge>
          </Show>
        </a>
      )}
    </For>
  );
}
