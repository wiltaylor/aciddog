import { createMemo, createSignal, For, Show } from 'solid-js';
import { Send, User } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import { taskMailSend } from '../../api/client';
import { taskman } from '../../state/taskman';
import type { Notify } from './Tasks';

// Mailboxes: your inbox plus one thread per agent. Opening your inbox marks
// it read; agent threads show both directions and take a compose box
// (user → agent — the agent's idle driver types it into its terminal).
export default function MailboxesPanel(props: { notify: Notify }) {
  const state = taskman.state;
  const [draft, setDraft] = createSignal('');

  const boxes = createMemo(() => [
    { id: 'user', name: 'You', unread: state.unread['user'] ?? 0 },
    ...state.agents.map((a) => ({
      id: a.id,
      name: a.name,
      unread: state.unread[a.id] ?? 0,
    })),
  ]);

  const selected = () => state.selectedBox;
  const selectedName = () => boxes().find((b) => b.id === selected())?.name ?? '';

  const actorName = (actor: string) => {
    if (actor === 'user') return 'you';
    if (actor === 'system') return 'system';
    return state.agents.find((a) => a.id === actor)?.name ?? actor;
  };

  const send = async () => {
    const to = selected();
    const body = draft().trim();
    if (!to || to === 'user' || !body) return;
    const sent = await taskman.mutate(() => taskMailSend(to, body));
    if (sent) {
      setDraft('');
      props.notify('success', `Sent to ${selectedName()}`);
    }
  };

  return (
    <div class="mail-layout">
      <div class="mail-list">
        <div class="eyebrow">Mailboxes</div>
        <For each={boxes()}>
          {(box) => (
            <a
              class="mail-box"
              classList={{ 'is-active': selected() === box.id }}
              onClick={() => void taskman.openBox(box.id)}
            >
              <Show when={box.id === 'user'}>
                <User size={14} strokeWidth={1.5} />
              </Show>
              <span class="mail-box-name">{box.name}</span>
              <Show when={box.unread > 0}>
                <Badge tone="accent">{box.unread}</Badge>
              </Show>
            </a>
          )}
        </For>
      </div>

      <div class="mail-thread-wrap">
        <Show when={selected()} fallback={<div class="empty">Select a mailbox.</div>}>
          <div class="mail-thread">
            <Show when={state.thread.length === 0}>
              <div class="empty">No messages yet.</div>
            </Show>
            <For each={state.thread}>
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
          <Show when={selected() !== 'user'}>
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
  );
}
