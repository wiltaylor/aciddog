import { createEffect, createMemo, createSignal, on, onCleanup, Show } from 'solid-js';

import { ChatComposer, ChatView } from '@forge/chat';
import type { ChatItem, ChatParticipant } from '@forge/chat';
import { agentInput, chatLogRead, chatLogs } from '../../api/client';
import type { AgentState, ChatLogManifest } from '../../api/types';
import {
  appendRecords,
  AUTHOR_AGENT,
  AUTHOR_USER,
  emptyTranscript,
  sealTranscript,
} from './transcript';
import type { TranscriptState } from './transcript';

// How often we pull new transcript records while the session is live. The
// chat log is a tailed file, not a stream, so there is nothing to subscribe
// to — but the reads are cursored, so a poll is cheap.
const POLL_MS = 1500;
// The bridge clamps `limit` here; a full page means there is more waiting.
const PAGE_LIMIT = 2000;

// One running agent, rendered as a conversation instead of a terminal: the
// harness's own transcript (`.aciddog/chat-logs/<id>`) mapped onto the forge
// chat channel look, with tool calls as collapsible bubbles. Sending types the
// message into the agent's PTY, so it works for headless agents too.
export default function AgentChat(props: {
  workspaceId: string;
  pid: number;
  harness?: string;
  agentName?: string;
  state?: AgentState;
  onOpenTerminal?: () => void;
}) {
  const [manifest, setManifest] = createSignal<ChatLogManifest | null>(null);
  const [transcript, setTranscript] = createSignal<TranscriptState>(emptyTranscript());
  const [error, setError] = createSignal('');
  const [draft, setDraft] = createSignal('');
  const [sending, setSending] = createSignal(false);
  // Shown until the harness echoes the message back into the transcript.
  const [outgoing, setOutgoing] = createSignal<ChatItem[]>([]);

  // The session pid is the chat log's pid: aciddog-run stamps its own into the
  // manifest when it starts capturing.
  const findLog = async () => {
    const logs = await chatLogs(props.workspaceId);
    const mine = logs.filter((log) => log.pid === props.pid);
    return mine.find((log) => log.status === 'active') ?? mine[0] ?? null;
  };

  // A slow read must not stack up behind the interval.
  let polling = false;
  const poll = async () => {
    // The pane can go while a read is in flight; a pid-less tick is a no-op
    // rather than a request for log `undefined`.
    if (polling || !props.pid) return;
    polling = true;
    try {
      let log = manifest();
      if (!log) {
        log = await findLog();
        if (!log) return;
        setManifest(log);
      }
      // Keep pulling while a page comes back full — a busy agent can outrun
      // one tick's worth of records.
      for (;;) {
        const before = transcript().cursor;
        const page = await chatLogRead(props.workspaceId, log.id, before);
        setManifest(page.manifest);
        if (page.records.length === 0) break;
        setTranscript((prev) => appendRecords(prev, page.records, { harness: log!.harness }));
        if (transcript().cursor === before || page.records.length < PAGE_LIMIT) break;
      }
      if (manifest()?.status === 'complete') setTranscript(sealTranscript);
      setError('');
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      polling = false;
    }
  };

  // Restart cleanly when the pane is pointed at a different session. `on`
  // with explicit sources is load-bearing: poll() both reads and writes
  // `manifest`, so a plainly-tracked effect would re-run itself forever.
  createEffect(
    on(
      () => [props.workspaceId, props.pid],
      () => {
        setManifest(null);
        setTranscript(emptyTranscript());
        setOutgoing([]);
        void poll();
      },
    ),
  );

  const timer = window.setInterval(() => void poll(), POLL_MS);
  onCleanup(() => window.clearInterval(timer));

  const agentLabel = () => props.agentName || props.harness || 'agent';
  // Presence dot on the avatar. A latched `auth` agent is running but mute,
  // so it must not read as healthy.
  const presence = (): ChatParticipant['status'] => {
    switch (props.state) {
      case undefined:
        return 'neutral';
      case 'auth':
      case 'error':
        return 'danger';
      case 'blocked':
        return 'warning';
      default:
        return 'success';
    }
  };
  const participants = createMemo<ChatParticipant[]>(() => [
    { id: AUTHOR_USER, name: 'you' },
    { id: AUTHOR_AGENT, name: agentLabel(), status: presence() },
  ]);

  const items = createMemo<ChatItem[]>(() => [...transcript().items, ...outgoing()]);
  const live = () => manifest()?.status !== 'complete';

  // Drop the optimistic copy once the same text lands in the real transcript.
  createEffect(() => {
    const real = transcript().items;
    setOutgoing((pending) =>
      pending.filter(
        (item) =>
          !real.some((existing) => existing.id === `sent-${item.id}` || sameText(existing, item)),
      ),
    );
  });

  const send = async (text: string) => {
    if (sending()) return;
    setSending(true);
    const id = `sent-${Date.now()}`;
    setOutgoing((pending) => [
      ...pending,
      { type: 'message', id, author: AUTHOR_USER, at: new Date().toISOString(), text },
    ]);
    try {
      await agentInput(props.workspaceId, props.pid, text);
      setDraft('');
    } catch (e) {
      const message = e instanceof Error ? e.message : String(e);
      setOutgoing((pending) =>
        pending.map((item) => (item.id === id ? { ...item, error: message } : item)),
      );
    } finally {
      setSending(false);
      // The harness echoes the message back within a tick or two.
      void poll();
    }
  };

  return (
    <div class="agent-chat">
      <Show when={error()}>
        <div class="main-error agent-chat-error">{error()}</div>
      </Show>
      {/* A manifest with no records is as empty as no manifest at all —
          a capture that hasn't started (or never matched the harness's
          transcript) would otherwise draw a featureless blank pane. */}
      <Show
        when={manifest() && items().length > 0}
        fallback={
          <div class="empty agent-chat-empty">
            <span>No transcript yet — this agent hasn't written its first record.</span>
            <Show when={props.onOpenTerminal}>
              <button class="agent-chat-fallback" onClick={() => props.onOpenTerminal?.()}>
                Open the terminal instead
              </button>
            </Show>
          </div>
        }
      >
        {/* `room` labels every author: the transcript mixes the user, the
            agent and its tools, so an unlabelled 1:1 layout would read wrong. */}
        <ChatView
          class="agent-chat-view"
          items={items()}
          participants={participants()}
          self={AUTHOR_USER}
          variant="room"
        />
      </Show>
      <ChatComposer
        value={draft()}
        onChange={setDraft}
        onSend={(text) => void send(text)}
        disabled={!live() || sending()}
        placeholder={live() ? `Message ${agentLabel()}…` : 'This session has ended'}
      />
    </div>
  );
}

// The harness records the user's turn verbatim, so matching on the text is
// enough to retire the optimistic bubble.
function sameText(existing: ChatItem, sent: ChatItem): boolean {
  if (existing.type === 'event' || existing.type === 'divider') return false;
  if (sent.type === 'event' || sent.type === 'divider') return false;
  if (existing.author !== sent.author) return false;
  const body = (item: typeof existing) =>
    item.text ??
    (item.blocks ?? [])
      .map((block) => (block.kind === 'text' ? block.text : ''))
      .join('')
      .trim();
  return !!sent.text && body(existing).trim() === sent.text.trim();
}
