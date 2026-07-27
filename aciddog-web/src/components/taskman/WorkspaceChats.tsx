import {
  createEffect,
  createMemo,
  createResource,
  createSignal,
  For,
  onMount,
  Show,
} from 'solid-js';
import { MessagesSquare, Plus, Square, User, X } from 'lucide-solid';

import { ChatComposer, ChatView } from '@forge/chat';
import type { ChatItem, ChatParticipant } from '@forge/chat';
import { Badge, Button } from '@forge/ui';
import { taskChatClose, taskChatCreate, taskChatPost, workspaceAgents } from '../../api/client';
import type { TaskChat } from '../../api/types';
import { taskman } from '../../state/taskman';
import { OfflineHint, ToastHost, createToast } from './notify';

// The active workspace's chat sessions: multi-agent conversations between the
// user and workspace agent definitions. Chat is its own delivery channel —
// each participant reads the thread through its own cursor, never a mailbox —
// so any definition can take part and chat never queues behind that
// definition's mail or ticket work. Every non-pinned participant gets a
// dedicated instance per chat, reaped when the chat closes; pinned ones
// answer from their standing instance. Agents reply only when they have
// something to add, so quiet threads are normal.
export default function WorkspaceChats() {
  const state = taskman.state;
  const { notify, toast } = createToast();
  const [draft, setDraft] = createSignal('');
  const [creating, setCreating] = createSignal(false);

  onMount(() => void taskman.recheck());

  const openChats = createMemo(() => state.chats.filter((c) => c.status === 'open'));
  const closedChats = createMemo(() => state.chats.filter((c) => c.status === 'closed'));
  const selected = createMemo(() => state.chats.find((c) => c.id === state.chatId) ?? null);

  // Participants and message authors are definition names already; only the
  // human needs relabelling.
  const agentName = (actor: string) => (actor === 'user' ? 'you' : actor);

  // Live participant instances, for the presence dot. Chat instances hold no
  // daemon identity, so their liveness comes from the runner session list
  // rather than the agent registry: one session per (chat, definition).
  const [sessions, { refetch: refetchSessions }] = createResource(
    () => state.workspace,
    (ws) => workspaceAgents(ws).then((r) => r.sessions),
  );
  createEffect(() => {
    // Opening or closing a chat spawns/reaps instances; resync presence.
    void state.chatId;
    void openChats().length;
    void refetchSessions();
  });

  const participants = createMemo<ChatParticipant[]>(() => {
    const chat = selected();
    const live = sessions() ?? [];
    return [
      { id: 'user', name: 'you' },
      ...(chat?.participants ?? []).map((name) => {
        // A pinned participant answers from its standing instance; everyone
        // else has one dedicated to this chat.
        const session = live.find(
          (s) => s.agent_name === name && (s.chat_id === chat?.id || s.pinned),
        );
        // A participant latched on a failed login is running but mute — it
        // must not read as healthy.
        const status: ChatParticipant['status'] = !session
          ? 'neutral'
          : session.state === 'auth'
            ? 'danger'
            : 'success';
        return { id: name, name, status };
      }),
    ];
  });

  const items = createMemo<ChatItem[]>(() =>
    state.chatThread.map((msg) => ({
      id: msg.id,
      author: msg.from,
      at: msg.sent_at,
      text: msg.body,
    })),
  );

  const send = async (body: string) => {
    const chat = selected();
    if (!chat || chat.status !== 'open' || !body.trim()) return;
    const sent = await taskman.mutate(() => taskChatPost(chat.id, body.trim()));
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
    <div class="chat-page">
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
        <div class="chat-layout">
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

          <div class="chat-thread-wrap">
            <Show when={selected()} fallback={<div class="empty">Select a chat.</div>}>
              {(chat) => (
                <>
                  <div class="chat-thread-head">
                    <MessagesSquare size={14} strokeWidth={1.5} />
                    <span class="chat-thread-title">{chat().title}</span>
                    <span class="chat-thread-members">
                      <For each={participants().slice(1)}>
                        {(p) => (
                          <Badge tone={p.status ?? 'neutral'} dot>
                            {p.name}
                            <Show when={p.status === 'danger'}> · login</Show>
                          </Badge>
                        )}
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
                  <Show
                    when={state.chatThread.length > 0}
                    fallback={
                      <div class="empty chat-thread-empty">
                        No messages yet. Agents reply only when they have something to add.
                      </div>
                    }
                  >
                    {/* `room` shows an avatar + name per author — this is a
                        multi-agent thread, not a 1:1. */}
                    <ChatView
                      class="chat-thread-view"
                      items={items()}
                      participants={participants()}
                      self="user"
                      variant="room"
                    />
                  </Show>
                  <Show when={chat().status === 'open'}>
                    <ChatComposer
                      value={draft()}
                      onChange={setDraft}
                      onSend={(text) => void send(text)}
                      placeholder="Message all participants…"
                    />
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

// Title + participant picker. Every agent definition is eligible — chat needs
// no mailbox — so this lists them all.
export function NewChatForm(props: { onDone: (createdId: string | null) => void }) {
  const [title, setTitle] = createSignal('');
  const [picked, setPicked] = createSignal<string[]>([]);
  const [busy, setBusy] = createSignal(false);
  const workspace = () => taskman.state.workspace;

  const [agents] = createResource(workspace, (ws) => workspaceAgents(ws));
  const candidates = createMemo(() => agents()?.defs ?? []);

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
          fallback={<div class="chat-new-hint">No agent definitions in this workspace yet.</div>}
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
