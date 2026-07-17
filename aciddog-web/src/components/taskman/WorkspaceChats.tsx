import {
  createEffect,
  createMemo,
  createResource,
  createSignal,
  For,
  onMount,
  Show,
} from 'solid-js';
import { MessagesSquare, Plus, Send, Square, User, X } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import { taskChatClose, taskChatCreate, taskChatPost, workspaceAgents } from '../../api/client';
import type { TaskChat } from '../../api/types';
import { taskman } from '../../state/taskman';
import { OfflineHint, ToastHost, createToast } from './notify';

// The active workspace's chat sessions: multi-agent conversations. Every
// message posted fans out (as mail) to all participating agent definitions;
// pinned participants answer from their standing instance, others get an
// instance spun up for the duration of the chat. Agents reply only when they
// have something to add, so quiet threads are normal.
export default function WorkspaceChats() {
  const state = taskman.state;
  const { notify, toast } = createToast();
  const [draft, setDraft] = createSignal('');
  const [creating, setCreating] = createSignal(false);

  onMount(() => void taskman.recheck());

  const openChats = createMemo(() => state.chats.filter((c) => c.status === 'open'));
  const closedChats = createMemo(() => state.chats.filter((c) => c.status === 'closed'));
  const selected = createMemo(() => state.chats.find((c) => c.id === state.chatId) ?? null);

  // Definition mailboxes carry stable ids; resolve them to names for display.
  const agentName = (actor: string) => {
    if (actor === 'user') return 'you';
    return state.allAgents.find((a) => a.id === actor)?.name ?? actor;
  };

  const send = async () => {
    const chat = selected();
    const body = draft().trim();
    if (!chat || chat.status !== 'open' || !body) return;
    const sent = await taskman.mutate(() => taskChatPost(chat.id, body));
    if (sent) setDraft('');
  };

  const close = async () => {
    const chat = selected();
    if (!chat || !window.confirm(`Close "${chat.title}"? Participants spun up for it stop.`))
      return;
    const closed = await taskman.mutate(() => taskChatClose(chat.id));
    if (closed) notify('success', 'Chat closed');
  };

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
            <div class="chat-list-head">
              <div class="eyebrow">Chats</div>
              <Button variant="ghost" size="sm" icon={Plus} onClick={() => setCreating((v) => !v)}>
                New
              </Button>
            </div>
            <Show when={creating()}>
              <NewChatForm
                onDone={(created) => {
                  setCreating(false);
                  if (created) {
                    notify('success', 'Chat created');
                    void taskman.openChat(created);
                  }
                }}
              />
            </Show>
            <Show when={state.chats.length === 0 && !creating()}>
              <div class="empty chat-empty">No chats yet. Start one to talk to your agents.</div>
            </Show>
            <ChatRows
              chats={openChats()}
              selected={state.chatId}
              onSelect={(id) => void taskman.openChat(id)}
              agentName={agentName}
            />
            <Show when={closedChats().length > 0}>
              <div class="mail-list-section">Closed</div>
              <ChatRows
                chats={closedChats()}
                selected={state.chatId}
                onSelect={(id) => void taskman.openChat(id)}
                agentName={agentName}
              />
            </Show>
          </div>

          <div class="mail-thread-wrap">
            <Show when={selected()} fallback={<div class="empty">Select a chat.</div>}>
              {(chat) => (
                <>
                  <div class="chat-thread-head">
                    <MessagesSquare size={14} strokeWidth={1.5} />
                    <span class="chat-thread-title">{chat().title}</span>
                    <span class="chat-thread-members">
                      <For each={chat().participants}>
                        {(id) => <Badge tone="neutral">{agentName(id)}</Badge>}
                      </For>
                    </span>
                    <Show
                      when={chat().status === 'open'}
                      fallback={<Badge tone="neutral">closed</Badge>}
                    >
                      <Button variant="ghost" size="sm" icon={Square} onClick={() => void close()}>
                        Close
                      </Button>
                    </Show>
                  </div>
                  <div class="mail-thread">
                    <Show when={state.chatThread.length === 0}>
                      <div class="empty">
                        No messages yet. Agents reply only when they have something to add.
                      </div>
                    </Show>
                    <For each={state.chatThread}>
                      {(msg) => (
                        <div class="mail-msg" classList={{ 'is-user': msg.from === 'user' }}>
                          <div class="mail-msg-head">
                            <span class="mail-msg-from">{agentName(msg.from)}</span>
                            <span class="col-mono mail-msg-at">{msg.sent_at}</span>
                          </div>
                          <div class="mail-msg-body">{msg.body}</div>
                        </div>
                      )}
                    </For>
                  </div>
                  <Show when={chat().status === 'open'}>
                    <div class="mail-compose">
                      <input
                        class="finput mail-compose-input"
                        placeholder="Message all participants…"
                        value={draft()}
                        onInput={(e) => setDraft(e.currentTarget.value)}
                        onKeyDown={(e) => e.key === 'Enter' && void send()}
                      />
                      <Button variant="secondary" size="sm" icon={Send} onClick={() => void send()}>
                        Send
                      </Button>
                    </div>
                  </Show>
                </>
              )}
            </Show>
          </div>
        </div>
      </Show>
      <ToastHost toast={toast} />
    </div>
  );
}

function ChatRows(props: {
  chats: TaskChat[];
  selected: string | null;
  onSelect: (id: string) => void;
  agentName: (id: string) => string;
}) {
  return (
    <For each={props.chats}>
      {(chat) => (
        <a
          class="mail-box chat-row"
          classList={{
            'is-active': props.selected === chat.id,
            'is-archived': chat.status === 'closed',
          }}
          onClick={() => props.onSelect(chat.id)}
        >
          <span class="mail-box-name">{chat.title}</span>
          <span class="chat-row-members col-mono">
            {chat.participants.map(props.agentName).join(', ')}
          </span>
        </a>
      )}
    </For>
  );
}

// Title + participant picker. Participants are agent definitions with an
// enabled mailbox (chat delivery rides the mailbox path).
function NewChatForm(props: { onDone: (createdId: string | null) => void }) {
  const [title, setTitle] = createSignal('');
  const [picked, setPicked] = createSignal<string[]>([]);
  const [busy, setBusy] = createSignal(false);
  const workspace = () => taskman.state.workspace;

  const [agents] = createResource(workspace, (ws) => workspaceAgents(ws));
  const candidates = createMemo(() =>
    (agents()?.defs ?? []).filter((def) => def.mailbox !== false),
  );

  // Definitions may change under the form; drop picks that disappeared.
  createEffect(() => {
    const names = new Set(candidates().map((d) => d.name));
    setPicked((p) => p.filter((name) => names.has(name)));
  });

  const toggle = (name: string) =>
    setPicked((p) => (p.includes(name) ? p.filter((n) => n !== name) : [...p, name]));

  const create = async () => {
    const ws = workspace();
    if (!ws || !title().trim() || picked().length === 0 || busy()) return;
    setBusy(true);
    const created = await taskman.mutate(() => taskChatCreate(ws, title().trim(), picked()));
    setBusy(false);
    props.onDone(created?.chat.id ?? null);
  };

  return (
    <form
      class="chat-new-form"
      onSubmit={(e) => {
        e.preventDefault();
        void create();
      }}
    >
      <input
        class="finput"
        placeholder="Chat title"
        value={title()}
        onInput={(e) => setTitle(e.currentTarget.value)}
      />
      <div class="chat-new-agents">
        <Show
          when={candidates().length > 0}
          fallback={
            <div class="chat-new-hint">
              No mailbox-enabled agent definitions in this workspace yet.
            </div>
          }
        >
          <For each={candidates()}>
            {(def) => (
              <label class="chat-new-agent">
                <input
                  type="checkbox"
                  checked={picked().includes(def.name)}
                  onInput={() => toggle(def.name)}
                />
                <span>{def.name}</span>
                <Show when={def.pinned}>
                  <Badge tone="info">pinned</Badge>
                </Show>
              </label>
            )}
          </For>
        </Show>
      </div>
      <div class="chat-new-actions">
        <Button
          variant="primary"
          size="sm"
          icon={User}
          type="submit"
          disabled={!title().trim() || picked().length === 0 || busy()}
        >
          Create
        </Button>
        <Button variant="ghost" size="sm" onClick={() => props.onDone(null)}>
          Cancel
        </Button>
      </div>
    </form>
  );
}
