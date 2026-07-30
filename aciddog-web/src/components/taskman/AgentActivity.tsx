import { createEffect, createMemo, createSignal, For, on, onCleanup, Show } from 'solid-js';
import { Cable, ChevronDown, ChevronRight, RotateCcw } from 'lucide-solid';

import type { ChatItem, ChatToolCallData } from '@forge/chat';
import { Badge, Button } from '@forge/ui';
import { chatLogRead, chatLogs } from '../../api/client';
import type { ChatLogManifest, TaskAgent, TaskWorklogEntry } from '../../api/types';
import {
  appendRecords,
  AUTHOR_USER,
  clip,
  emptyTranscript,
  sealTranscript,
} from '../agent/transcript';
import type { TranscriptState } from '../agent/transcript';
import { taskAgentBadge } from '../../state/taskman';

// How often the tail is pulled while the section is open. The chat log is a
// tailed file, not a stream, so there is nothing to subscribe to — but the
// reads are cursored, so a poll is cheap (the same mechanism AgentChat ships
// on, at 1500ms; the drawer's acceptance is "within ~a second").
const POLL_MS = 1000;
// Rendered rows kept in the buffer. This is a peek, not a transcript: the
// attach button is the way to read the whole conversation, and a drawer left
// open on a chatty session must not grow without bound.
const TAIL_ITEMS = 30;
// Events sought back on the first read: `after = max(0, events - TAIL_EVENTS)`.
// Records fold many-to-one (a tool call and its result are two records inside
// one row, and harness plumbing folds to nothing at all), so the seek reaches
// further back than the row cap to leave the fold enough material to work
// with. What it exists for is that a 5000-event log is never paged from zero at
// 2000 records a request.
const TAIL_EVENTS = 200;
// The bridge clamps `limit` here; a full page means there is more waiting.
const PAGE_LIMIT = 2000;
// Consecutive failed reads before the poll gives up and offers manual retry.
// A session whose pid changed under us must not spin forever.
const MAX_FAILURES = 5;
// Chars of one text block kept in a row.
const ROW_CHARS = 400;

/** One rendered line of a row: a text fragment or a collapsed tool call. */
export type ActivityLine =
  | { kind: 'text'; text: string }
  | { kind: 'tool'; name: string; summary?: string; status: ChatToolCallData['status'] };

/** One rendered row. No `author` = a transcript event rather than a turn. */
export interface ActivityRow {
  id: string;
  author?: string;
  at?: string;
  lines: ActivityLine[];
}

// A read-only peek at the assigned agent's transcript, inline in the task
// drawer. The data path is the chat log the pane's chat view already polls
// (`/api/chatlogs` + `/api/chatlogs/read`), NOT the pane terminal: ticket
// agents are spawned with `aciddog-run run --detach` and have no pane at all
// until somebody attaches one, which is the navigate-away this section exists
// to avoid. `TaskAgent.run_pid` is the chat log's own pid, so a detached agent
// is addressable with what the drawer already holds.
//
// Deliberately writes nothing: no composer, no `agentInput`, no keydown. That
// is the one way it diverges from `AgentChat`, which does send input.
export default function AgentActivity(props: {
  workspaceId: string | null;
  taskId: string;
  assignee?: TaskAgent;
  worklog: TaskWorklogEntry[];
  // The drawer's existing escalation path (attach/focus the agent as a pane).
  attachable: boolean;
  attachLabel: string;
  onAttach: () => void;
  // Renders an actor id as a name, for the worklog fallback.
  actorName: (actor: string) => string;
}) {
  // Per-drawer-session, not persisted: expanded by default so a card whose
  // agent is working shows output on open.
  const [expanded, setExpanded] = createSignal(true);
  const [manifest, setManifest] = createSignal<ChatLogManifest | null>(null);
  const [transcript, setTranscript] = createSignal<TranscriptState>(emptyTranscript());
  const [error, setError] = createSignal('');
  // No manifest matched this session's pid — the capture hasn't started, or
  // the agent registered without a runner session of its own.
  const [missing, setMissing] = createSignal(false);
  const [stopped, setStopped] = createSignal(false);
  let failures = 0;

  // Only an online assignee with a runner pid has a log to read, and only then
  // in a workspace we can scope the request to.
  const livePid = createMemo(() => {
    if (!props.workspaceId) return null;
    if (props.assignee?.status !== 'online') return null;
    return props.assignee?.run_pid ?? null;
  });
  const polls = () => expanded() && livePid() != null && !stopped();

  const agentLabel = () => props.assignee?.definition ?? props.assignee?.name ?? 'agent';
  const latestWorklog = createMemo(() => props.worklog[props.worklog.length - 1]);

  // The session pid is the chat log's pid: aciddog-run stamps its own into the
  // manifest when it starts capturing.
  const findLog = async (workspaceId: string, pid: number) => {
    const logs = await chatLogs(workspaceId);
    const mine = logs.filter((log) => log.pid === pid);
    return mine.find((log) => log.status === 'active') ?? mine[0] ?? null;
  };

  // A slow read must not stack up behind the interval.
  let polling = false;
  const poll = async () => {
    const workspaceId = props.workspaceId;
    const pid = livePid();
    // The assignee can go while a read is in flight; a pid-less tick is a
    // no-op rather than a request for log `undefined`.
    if (polling || !workspaceId || pid == null) return;
    polling = true;
    try {
      let log = manifest();
      if (!log) {
        log = await findLog(workspaceId, pid);
        if (!log) {
          setMissing(true);
          return;
        }
        setMissing(false);
        setManifest(log);
        // Tail seek. `after` filters `seq > after` server-side and seq is dense
        // from 1, so starting the cursor near the end is what keeps a long log
        // from being paged from zero.
        setTranscript((prev) => ({
          ...prev,
          cursor: Math.max(0, (log!.events ?? 0) - TAIL_EVENTS),
        }));
      }
      // Keep pulling while a page comes back full — a busy agent can outrun
      // one tick's worth of records.
      for (;;) {
        const before = transcript().cursor;
        const page = await chatLogRead(workspaceId, log.id, before);
        setManifest(page.manifest);
        if (page.records.length === 0) break;
        setTranscript((prev) =>
          trimItems(appendRecords(prev, page.records, { harness: log!.harness }), TAIL_ITEMS),
        );
        if (transcript().cursor === before || page.records.length < PAGE_LIMIT) break;
      }
      if (manifest()?.status === 'complete') setTranscript(sealTranscript);
      setError('');
      failures = 0;
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
      // Bounded retry: a pid that changed under us (session restart) would
      // otherwise be polled for as long as the drawer stays open. The last
      // good buffer is kept — a failed read must not clear the view.
      failures += 1;
      if (failures >= MAX_FAILURES) setStopped(true);
    } finally {
      polling = false;
    }
  };

  const retry = () => {
    failures = 0;
    setStopped(false);
    setError('');
    void poll();
  };

  // Start over whenever the section is pointed at a different session or card,
  // and whenever it is collapsed (the buffer goes with the poll — "costs
  // nothing while not visible"). `on` with explicit sources is load-bearing:
  // poll() both reads and writes `manifest`, so a plainly-tracked effect would
  // re-run itself forever.
  createEffect(
    on(
      () => [props.workspaceId, props.taskId, livePid(), expanded()],
      () => {
        setManifest(null);
        setTranscript(emptyTranscript());
        setMissing(false);
        setError('');
        failures = 0;
        setStopped(false);
        if (expanded() && livePid() != null) void poll();
      },
    ),
  );

  // The interval exists only while there is something to poll for, so a
  // collapsed section, an offline assignee or a tripped retry cap leaves no
  // timer behind at all. Reads inside the callback are untracked (it runs
  // outside the effect's tracking scope), so poll() cannot re-trigger this.
  createEffect(() => {
    if (!polls()) return;
    const timer = window.setInterval(() => {
      // A backgrounded tab stops polling; the next visible tick catches up.
      if (!document.hidden) void poll();
    }, POLL_MS);
    onCleanup(() => window.clearInterval(timer));
  });

  const rows = createMemo(() => activityRows(transcript().items, agentLabel()));

  // Auto-scroll only while the user is already at the bottom, so scrolling
  // back through the peek does not fight the poll.
  let list: HTMLDivElement | undefined;
  let pinned = true;
  const onScroll = () => {
    if (!list) return;
    pinned = list.scrollHeight - list.scrollTop - list.clientHeight < 24;
  };
  createEffect(
    on(rows, () => {
      if (pinned && list) list.scrollTop = list.scrollHeight;
    }),
  );

  // The last thing the card was told, timestamp included — the fallback for
  // every state that has no live transcript to show.
  const WorklogLine = () => (
    <Show when={latestWorklog()}>
      {(entry) => (
        <div class="agent-activity-worklog">
          <span class="col-mono agent-activity-at">{entry().at}</span>
          <span class="agent-activity-author">{props.actorName(entry().author)}</span>
          <span class="agent-activity-text">{entry().text}</span>
        </div>
      )}
    </Show>
  );

  return (
    <div class="task-detail-section agent-activity">
      <button
        type="button"
        class="agent-activity-head"
        aria-expanded={expanded()}
        onClick={() => setExpanded((v) => !v)}
      >
        <Show when={expanded()} fallback={<ChevronRight size={12} strokeWidth={1.5} />}>
          <ChevronDown size={12} strokeWidth={1.5} />
        </Show>
        <span class="eyebrow">Recent activity</span>
      </button>

      <Show when={expanded()}>
        <Show when={error()}>
          <div class="agent-activity-error">{error()}</div>
        </Show>

        <Show
          when={livePid() != null}
          fallback={
            /* Offline or unassigned: the badge state and the last thing the
               card was told, which is all there is to say. No requests. */
            <div class="agent-activity-fallback">
              <Show when={props.assignee}>
                {(agent) => (
                  <Badge tone={taskAgentBadge(agent()).tone} dot>
                    {taskAgentBadge(agent()).label}
                  </Badge>
                )}
              </Show>
              <Show
                when={latestWorklog()}
                fallback={<span class="agent-activity-hint">No worklog entries yet.</span>}
              >
                <WorklogLine />
              </Show>
            </div>
          }
        >
          <Show
            when={rows().length > 0}
            fallback={
              <div class="agent-activity-fallback">
                <span class="agent-activity-hint">
                  {emptyHint(missing(), !!manifest(), stopped())}
                </span>
                <WorklogLine />
              </div>
            }
          >
            <div class="agent-activity-list" ref={list} onScroll={onScroll}>
              <For each={rows()}>
                {(row) => (
                  <div class="agent-activity-row" classList={{ 'is-event': !row.author }}>
                    <div class="agent-activity-rowhead">
                      <Show when={row.author}>
                        <span class="agent-activity-author">{row.author}</span>
                      </Show>
                      <Show when={row.at}>
                        {(at) => <span class="col-mono agent-activity-at">{timeLabel(at())}</span>}
                      </Show>
                    </div>
                    <For each={row.lines}>{(line) => <ActivityLineView line={line} />}</For>
                  </div>
                )}
              </For>
            </div>
          </Show>
        </Show>

        <div class="agent-activity-actions">
          <Show when={stopped()}>
            <Button variant="ghost" size="sm" icon={RotateCcw} onClick={retry}>
              Retry
            </Button>
          </Show>
          <Show when={props.attachable}>
            <Button variant="secondary" size="sm" onClick={() => props.onAttach()}>
              <Cable size={13} /> {props.attachLabel}
            </Button>
          </Show>
        </div>
      </Show>
    </div>
  );
}

// A text fragment, or a tool call collapsed to its name and one-liner.
function ActivityLineView(props: { line: ActivityLine }) {
  const tool = () => (props.line.kind === 'tool' ? props.line : undefined);
  const text = () => (props.line.kind === 'text' ? props.line.text : '');
  return (
    <Show when={tool()} fallback={<div class="agent-activity-text">{text()}</div>}>
      {(call) => (
        <div
          class="agent-activity-tool"
          classList={{
            'is-running': call().status === 'running',
            'is-error': call().status === 'error',
          }}
        >
          <span class="agent-activity-tool-name">{call().name}</span>
          <Show when={call().summary}>
            <span class="agent-activity-tool-summary">{call().summary}</span>
          </Show>
        </div>
      )}
    </Show>
  );
}

/** Flatten transcript items into compact rows for the narrow drawer. */
export function activityRows(items: ChatItem[], agentLabel: string): ActivityRow[] {
  const rows: ActivityRow[] = [];
  for (const item of items) {
    // transcript.ts emits no dividers; nothing to render if that changes.
    if (item.type === 'divider') continue;
    if (item.type === 'event') {
      const text = plain(item.text);
      if (!text) continue;
      rows.push({ id: item.id, at: atText(item.at), lines: [{ kind: 'text', text }] });
      continue;
    }
    const lines: ActivityLine[] = [];
    if (item.text?.trim()) lines.push({ kind: 'text', text: clip(item.text.trim(), ROW_CHARS) });
    for (const block of item.blocks ?? []) {
      switch (block.kind) {
        case 'text': {
          const text = block.text.trim();
          if (text) lines.push({ kind: 'text', text: clip(text, ROW_CHARS) });
          break;
        }
        case 'tool':
          lines.push({
            kind: 'tool',
            name: block.tool.name,
            summary: plain(block.tool.summary),
            status: block.tool.status,
          });
          break;
        case 'image':
          lines.push({ kind: 'text', text: '[image]' });
          break;
      }
    }
    if (item.error) lines.push({ kind: 'text', text: clip(item.error, ROW_CHARS) });
    if (lines.length === 0) continue;
    rows.push({
      id: item.id,
      author: item.author === AUTHOR_USER ? 'you' : agentLabel,
      at: atText(item.at),
      lines,
    });
  }
  return rows;
}

/* Drop the oldest rows once the buffer is full. `pending`/`open` hold ITEM
   INDICES into `items`, so they have to be rebased by however many were
   dropped — otherwise a tool result arriving later patches the wrong row.
   Slots whose item is gone are dropped: their tool box no longer exists, so
   nothing can resolve them. */
function trimItems(state: TranscriptState, max: number): TranscriptState {
  const drop = state.items.length - max;
  if (drop <= 0) return state;
  const pending: typeof state.pending = new Map();
  for (const [key, slot] of state.pending) {
    if (slot.item >= drop) pending.set(key, { ...slot, item: slot.item - drop });
  }
  const open: typeof state.open = new Map();
  for (const [key, index] of state.open) {
    if (index >= drop) open.set(key, index - drop);
  }
  return { ...state, items: state.items.slice(drop), pending, open };
}

// A manifest with no records is as empty as no manifest at all — a capture that
// never matched the harness's transcript would otherwise draw a blank box.
function emptyHint(missing: boolean, found: boolean, stopped: boolean): string {
  if (missing) return "No chat log for this session — its transcript isn't being captured.";
  if (found) return "No transcript yet — this agent hasn't written its first record.";
  if (stopped) return 'Not reading this session — the last few reads failed.';
  return 'Reading recent activity…';
}

// `summary`/`text` are typed as JSX so callers can pass elements; transcript.ts
// only ever produces strings.
function plain(value: unknown): string | undefined {
  return typeof value === 'string' && value ? value : undefined;
}

function atText(at?: string | number | Date): string | undefined {
  return typeof at === 'string' ? at : undefined;
}

function timeLabel(at: string): string {
  const stamp = new Date(at);
  if (Number.isNaN(stamp.getTime())) return at;
  return stamp.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' });
}
