// Agent chat-log records -> `@forge/chat` transcript items.
//
// A chat log's normalized `kind`/`content` fields are a lossy convenience
// layer: aciddog-run classifies by substring-matching the lowercased blob and
// leaves `content` null for array-shaped messages. So every harness we know
// is mapped off `record.raw` — the native transcript line, kept verbatim —
// and only unknown harnesses fall back to the normalized fields.
//
// Folding is incremental: the caller keeps a `TranscriptState`, polls
// `chatLogRead(ws, id, state.cursor)` and folds each page with
// `appendRecords`. That matters because a tool call and its result routinely
// land in different pages, and re-deriving would mean retaining every record
// (tool results run to tens of KB).

import type { ChatBlock, ChatItem, ChatMessageData, ChatToolCallData } from '@forge/chat';
import type { ChatLogRecord } from '../../api/types';

export const AUTHOR_USER = 'user';
export const AUTHOR_AGENT = 'agent';

export type Harness = 'claude' | 'codex' | 'copilot' | 'pi' | 'omp' | 'generic';

export interface TranscriptOptions {
  /** Manifest harness; unknown or absent falls back to per-record detection. */
  harness?: string;
  /** Chars kept of a tool result before head/tail elision. */
  maxResult?: number;
  /** Chars kept of rendered tool arguments. */
  maxArgs?: number;
  /** Render thinking/reasoning as collapsed boxes. Default true. */
  thinking?: boolean;
  /** Inline base64 images above this many chars are dropped. */
  maxInlineImage?: number;
}

const DEFAULTS = {
  maxResult: 4000,
  maxArgs: 2000,
  thinking: true,
  maxInlineImage: 4_000_000,
};

type Opts = TranscriptOptions & typeof DEFAULTS;

interface ToolSlot {
  item: number;
  block: number;
}

export interface TranscriptState {
  /** New array identity per fold — hand straight to `<ChatView items>`. */
  items: ChatItem[];
  /** Highest folded seq; feed back as `chatLogRead(..., after)`. */
  cursor: number;
  /** `<source>#<tool id>` -> where that call's block lives. */
  pending: Map<string, ToolSlot>;
  /** Assistant-turn key -> item index, so one turn is one bubble. */
  open: Map<string, number>;
  /** First `record.source` seen; others are concurrent sub-agent sessions. */
  primary: string | null;
  /** Sources already announced with a "sub-agent session" event. */
  announced: Set<string>;
}

export function emptyTranscript(): TranscriptState {
  return {
    items: [],
    cursor: 0,
    pending: new Map(),
    open: new Map(),
    primary: null,
    announced: new Set(),
  };
}

/** Fold one page of records onto `prev`. `prev` is not mutated. */
export function appendRecords(
  prev: TranscriptState,
  records: ChatLogRecord[],
  options?: TranscriptOptions,
): TranscriptState {
  const opts: Opts = { ...DEFAULTS, ...options };
  const next: TranscriptState = {
    items: prev.items.slice(),
    cursor: prev.cursor,
    pending: new Map(prev.pending),
    open: new Map(prev.open),
    primary: prev.primary,
    announced: new Set(prev.announced),
  };
  for (const record of records) {
    const seq = record.seq ?? 0;
    // The bridge already filters to events; be idempotent about replays too.
    if (record.record !== 'event' || seq <= next.cursor) continue;
    next.cursor = seq;
    if (next.primary === null && record.source) next.primary = record.source;
    fold(next, record, opts);
  }
  return next;
}

export function buildTranscript(
  records: ChatLogRecord[],
  options?: TranscriptOptions,
): TranscriptState {
  return appendRecords(emptyTranscript(), records, options);
}

/** The session ended: nothing will resolve the still-running calls. */
export function sealTranscript(prev: TranscriptState): TranscriptState {
  if (prev.pending.size === 0) return prev;
  const next: TranscriptState = { ...prev, items: prev.items.slice(), pending: new Map() };
  for (const slot of prev.pending.values()) {
    patchTool(next, slot, (tool) => ({
      ...tool,
      status: 'error',
      result: tool.result ?? '(no result recorded — the session ended first)',
    }));
  }
  return next;
}

/* ---------------- dispatch ---------------------------------------------- */

function fold(state: TranscriptState, record: ChatLogRecord, opts: Opts) {
  const raw = asObject(record.raw);
  // Concurrent sub-agent sessions share the workspace cwd, so aciddog-run
  // tails them into the same log. Announce them once; their detail lives in
  // their own chat log.
  if (raw && record.source && state.primary && record.source !== state.primary) {
    if (!state.announced.has(record.source)) {
      state.announced.add(record.source);
      pushEvent(state, record, 'sub-agent session running alongside this one');
    }
    return;
  }
  if (!raw) return foldGeneric(state, record, opts);
  switch (detectHarness(raw, opts.harness)) {
    case 'claude':
      return foldClaude(state, record, raw, opts);
    case 'codex':
      return foldCodex(state, record, raw, opts);
    case 'pi':
    case 'omp':
      return foldPi(state, record, raw, opts);
    case 'copilot':
      return foldCopilot(state, record, raw, opts);
    default:
      return foldGeneric(state, record, opts);
  }
}

// The manifest's harness is authoritative when we recognize it; otherwise
// sniff the record, so a log written by a harness we've never seen still
// renders through whichever shape it happens to match.
function detectHarness(raw: Record<string, unknown>, harness?: string): Harness {
  if (harness === 'claude' || harness === 'codex' || harness === 'copilot') return harness;
  if (harness === 'pi' || harness === 'omp') return harness;
  const type = str(raw.type);
  if (type === 'response_item' || type === 'event_msg') return 'codex';
  if (type && type.includes('.')) return 'copilot';
  if (type === 'message' && asObject(raw.message)) return 'pi';
  if (type === 'user' || type === 'assistant' || type === 'system') return 'claude';
  if (type && CLAUDE_SKIP.has(type)) return 'claude';
  return 'generic';
}

/* ---------------- claude -------------------------------------------------- */

// Records that exist only to drive Claude Code's own UI. None of them carry
// transcript content.
const CLAUDE_SKIP = new Set([
  'attachment',
  'ai-title',
  'mode',
  'last-prompt',
  'permission-mode',
  'queue-operation',
  'file-history-snapshot',
  'file-history-delta',
  'pr-link',
  'summary',
]);

// Wrappers the CLI injects around a user turn: transcript plumbing, not
// something the user said.
const WRAPPED_PREFIXES = [
  '<local-command-caveat>',
  '<local-command-stdout>',
  '<system-reminder>',
  '<bash-input>',
  '<bash-stdout>',
];

function foldClaude(
  state: TranscriptState,
  record: ChatLogRecord,
  raw: Record<string, unknown>,
  opts: Opts,
) {
  const type = str(raw.type) ?? '';
  if (CLAUDE_SKIP.has(type) || raw.isSidechain === true) return;

  if (type === 'system') {
    const subtype = str(raw.subtype) ?? 'system';
    if (subtype === 'turn_duration' || subtype === 'stop_hook_summary') return;
    const content = str(raw.content) ?? '';
    if (subtype === 'local_command' && !stripTags(content)) return;
    pushEvent(state, record, [subtype, clip(stripTags(content), 200)].filter(Boolean).join(' · '));
    return;
  }

  const message = asObject(raw.message);
  const content = message?.content;

  if (type === 'user') {
    if (raw.isMeta === true) return;
    const blocks = Array.isArray(content) ? content.map(asObject) : [];
    const results = blocks.filter((b) => b && str(b.type) === 'tool_result');
    if (results.length > 0) {
      for (const result of results) resolveClaudeResult(state, record, raw, result!, opts);
      return;
    }
    const text = typeof content === 'string' ? content : joinText(blocks);
    if (WRAPPED_PREFIXES.some((prefix) => text.trimStart().startsWith(prefix))) return;
    if (text.trimStart().startsWith('<command-name>')) {
      pushEvent(state, record, tagInner(text, 'command-name') ?? 'command');
      return;
    }
    if (text.trimStart().startsWith('<task-notification>')) {
      pushEvent(state, record, clip(stripTags(text), 200));
      return;
    }
    // A user turn ends whatever assistant turn was open.
    state.open.clear();
    const out: ChatBlock[] = [];
    const body = stripTrailingReminder(text).trim();
    if (body) out.push({ kind: 'text', text: body, markdown: true });
    for (const block of blocks) {
      if (block && str(block.type) === 'image') {
        const image = imageBlock(block, opts);
        if (image) out.push(image);
      }
    }
    if (out.length === 0) return;
    pushMessage(state, record, AUTHOR_USER, out);
    return;
  }

  if (type !== 'assistant' || !Array.isArray(content)) return;
  // One assistant turn is split across several lines sharing `message.id`;
  // they belong in a single bubble.
  const key = str(message?.id) ?? `seq-${record.seq ?? 0}`;
  for (const entry of content) {
    const block = asObject(entry);
    if (!block) continue;
    switch (str(block.type)) {
      case 'text': {
        const text = (str(block.text) ?? '').trim();
        if (text) appendBlock(state, record, key, { kind: 'text', text, markdown: true });
        break;
      }
      case 'thinking': {
        const thinking = (str(block.thinking) ?? '').trim();
        if (!opts.thinking || !thinking) break;
        appendBlock(state, record, key, thinkingBlock(thinking, opts));
        break;
      }
      case 'tool_use': {
        const name = str(block.name) ?? 'tool';
        const tool: ChatToolCallData = {
          id: str(block.id),
          name: toolLabel(name),
          status: 'running',
          summary: toolSummary(name, block.input),
          args: renderArgs(name, block.input, opts),
        };
        const slot = appendBlock(state, record, key, { kind: 'tool', tool });
        const id = str(block.id);
        if (id) state.pending.set(toolKey(record, id), slot);
        break;
      }
      case 'fallback': {
        pushEvent(state, record, 'model fallback');
        break;
      }
    }
  }
}

function resolveClaudeResult(
  state: TranscriptState,
  record: ChatLogRecord,
  raw: Record<string, unknown>,
  block: Record<string, unknown>,
  opts: Opts,
) {
  const id = str(block.tool_use_id);
  const toolResult = raw.toolUseResult;
  // `is_error` is null on async launches; only an explicit true is a failure.
  const failed =
    block.is_error === true || (typeof toolResult === 'string' && toolResult.startsWith('Error:'));
  const text = resultText(block.content ?? toolResult);
  const images: ChatBlock[] = [];
  if (Array.isArray(block.content)) {
    for (const entry of block.content) {
      const inner = asObject(entry);
      if (inner && str(inner.type) === 'image') {
        const image = imageBlock(inner, opts);
        if (image) images.push(image);
      }
    }
  }
  resolve(state, record, id, failed, text, images, opts);
}

/* ---------------- codex --------------------------------------------------- */

const CODEX_SKIP_EVENTS = new Set([
  'token_count',
  'thread_settings_applied',
  'task_started',
  'item_completed',
]);

function foldCodex(
  state: TranscriptState,
  record: ChatLogRecord,
  raw: Record<string, unknown>,
  opts: Opts,
) {
  const payload = asObject(raw.payload);
  if (!payload) return;
  const type = str(payload.type) ?? '';
  const key = `seq-${record.seq ?? 0}`;

  if (str(raw.type) === 'event_msg') {
    if (CODEX_SKIP_EVENTS.has(type)) return;
    // `agent_message`/`user_message` duplicate the `response_item` records;
    // the latter carry the tool calls, so they are the ones we render.
    if (type === 'agent_message' || type === 'user_message') return;
    pushEvent(state, record, type.replace(/_/g, ' '));
    return;
  }

  switch (type) {
    case 'message': {
      const role = str(payload.role);
      if (role === 'developer' || role === 'system') return;
      const parts = Array.isArray(payload.content) ? payload.content.map(asObject) : [];
      const text = joinText(parts);
      if (!text.trim()) return;
      if (role === 'user') {
        state.open.clear();
        pushMessage(state, record, AUTHOR_USER, [{ kind: 'text', text, markdown: true }]);
      } else {
        appendBlock(state, record, key, { kind: 'text', text, markdown: true });
      }
      return;
    }
    case 'reasoning': {
      const summary = Array.isArray(payload.summary) ? joinText(payload.summary.map(asObject)) : '';
      if (!opts.thinking || !summary.trim()) return;
      appendBlock(state, record, key, thinkingBlock(summary, opts));
      return;
    }
    case 'function_call':
    case 'custom_tool_call': {
      const name = str(payload.name) ?? 'tool';
      const args = str(payload.arguments) ?? str(payload.input) ?? '';
      const tool: ChatToolCallData = {
        name: toolLabel(name),
        status: 'running',
        summary: toolSummary(name, parseJson(args)),
        args: args ? clip(args, opts.maxArgs) : undefined,
      };
      const slot = appendBlock(state, record, key, { kind: 'tool', tool });
      const id = str(payload.call_id) ?? str(payload.id);
      if (id) state.pending.set(toolKey(record, id), slot);
      return;
    }
    case 'function_call_output':
    case 'custom_tool_call_output': {
      const output = payload.output;
      const text = resultText(output);
      const parsed = typeof output === 'string' ? parseJson(output) : undefined;
      const failed = asObject(parsed)?.success === false || /^error\b/i.test(text.trimStart());
      resolve(state, record, str(payload.call_id), failed, text, [], opts);
      return;
    }
  }
}

/* ---------------- pi / omp ------------------------------------------------ */

function foldPi(
  state: TranscriptState,
  record: ChatLogRecord,
  raw: Record<string, unknown>,
  opts: Opts,
) {
  if (str(raw.type) !== 'message') {
    const type = str(raw.type);
    if (type === 'session' || type === 'model_change') pushEvent(state, record, type);
    return;
  }
  const message = asObject(raw.message);
  if (!message) return;
  const role = str(message.role);
  const parts = Array.isArray(message.content) ? message.content.map(asObject) : [];
  const key = str(raw.id) ?? `seq-${record.seq ?? 0}`;

  if (role === 'user') {
    const text = joinText(parts);
    if (!text.trim()) return;
    state.open.clear();
    pushMessage(state, record, AUTHOR_USER, [{ kind: 'text', text, markdown: true }]);
    return;
  }
  if (role === 'toolResult') {
    resolve(
      state,
      record,
      str(message.toolCallId),
      message.isError === true,
      joinText(parts),
      [],
      opts,
    );
    return;
  }
  if (role !== 'assistant') return;
  for (const block of parts) {
    if (!block) continue;
    switch (str(block.type)) {
      case 'text': {
        const text = (str(block.text) ?? '').trim();
        if (text) appendBlock(state, record, key, { kind: 'text', text, markdown: true });
        break;
      }
      case 'thinking': {
        const thinking = (str(block.thinking) ?? '').trim();
        if (opts.thinking && thinking) {
          appendBlock(state, record, key, thinkingBlock(thinking, opts));
        }
        break;
      }
      case 'toolCall': {
        const name = str(block.name) ?? 'tool';
        const slot = appendBlock(state, record, key, {
          kind: 'tool',
          tool: {
            id: str(block.id),
            name: toolLabel(name),
            status: 'running',
            summary: toolSummary(name, block.arguments),
            args: renderArgs(name, block.arguments, opts),
          },
        });
        const id = str(block.id);
        if (id) state.pending.set(toolKey(record, id), slot);
        break;
      }
    }
  }
}

/* ---------------- copilot ------------------------------------------------- */

function foldCopilot(
  state: TranscriptState,
  record: ChatLogRecord,
  raw: Record<string, unknown>,
  opts: Opts,
) {
  const type = str(raw.type) ?? '';
  const data = asObject(raw.data) ?? {};
  const key = str(data.messageId) ?? `seq-${record.seq ?? 0}`;

  if (type === 'user.message') {
    const text = str(data.content) ?? '';
    if (!text.trim()) return;
    state.open.clear();
    pushMessage(state, record, AUTHOR_USER, [{ kind: 'text', text, markdown: true }]);
    return;
  }
  if (type === 'assistant.message') {
    const text = (str(data.content) ?? '').trim();
    if (text) appendBlock(state, record, key, { kind: 'text', text, markdown: true });
    const requests = Array.isArray(data.toolRequests) ? data.toolRequests.map(asObject) : [];
    for (const request of requests) {
      if (!request) continue;
      const name = str(request.name) ?? 'tool';
      const slot = appendBlock(state, record, key, {
        kind: 'tool',
        tool: {
          id: str(request.toolCallId),
          name: toolLabel(name),
          status: 'running',
          summary: toolSummary(name, parseJson(str(request.arguments) ?? '') ?? request.arguments),
          args: renderArgs(name, request.arguments, opts),
        },
      });
      const id = str(request.toolCallId);
      if (id) state.pending.set(toolKey(record, id), slot);
    }
    return;
  }
  if (type === 'tool.execution_complete') {
    const result = asObject(data.result);
    const text = resultText(result?.detailedContent ?? result?.content ?? data.result);
    resolve(state, record, str(data.toolCallId), data.success === false, text, [], opts);
    return;
  }
  if (type === 'subagent.started' || type === 'skill.invoked') {
    pushEvent(state, record, type.replace('.', ' '));
  }
}

/* ---------------- generic fallback ---------------------------------------- */

// No raw shape we recognize: render off the normalized fields so a brand-new
// harness degrades to something readable instead of a blank thread.
function foldGeneric(state: TranscriptState, record: ChatLogRecord, opts: Opts) {
  const content = record.content ?? '';
  const kind = record.kind ?? 'message';
  const role = record.role ?? '';
  if (!content.trim()) {
    pushEvent(state, record, [kind, role].filter(Boolean).join(' · '));
    return;
  }
  switch (kind) {
    case 'message': {
      const mine = role === 'user' || role === 'human';
      if (mine) state.open.clear();
      pushMessage(state, record, mine ? AUTHOR_USER : AUTHOR_AGENT, [
        { kind: 'text', text: content, markdown: true },
      ]);
      return;
    }
    case 'reasoning':
      pushMessage(state, record, AUTHOR_AGENT, [thinkingBlock(content, opts)]);
      return;
    case 'tool': {
      const raw = asObject(record.raw);
      const name =
        str(raw?.name) ??
        str(raw?.tool_name) ??
        str(raw?.toolName) ??
        str(asObject(raw?.data)?.toolName) ??
        'tool';
      pushMessage(state, record, AUTHOR_AGENT, [
        {
          kind: 'tool',
          tool: {
            name: toolLabel(name),
            // The generic path has no pairing information, so a call it can
            // see at all is a call that ran.
            status: 'success',
            summary: firstLine(content, 90),
            result: clip(content, opts.maxResult),
          },
        },
      ]);
      return;
    }
    case 'error':
      pushMessage(
        state,
        record,
        AUTHOR_AGENT,
        [{ kind: 'text', text: content, markdown: false }],
        content,
      );
      return;
    default:
      pushEvent(state, record, `${kind}${content ? ` · ${clip(content, 200)}` : ''}`);
  }
}

/* ---------------- item helpers -------------------------------------------- */

function pushMessage(
  state: TranscriptState,
  record: ChatLogRecord,
  author: string,
  blocks: ChatBlock[],
  error?: string,
) {
  const item = state.items.length;
  state.items.push({
    type: 'message',
    id: itemId(record),
    author,
    at: record.at,
    blocks: blocks.map((block, index) => keyed(block, item, index)),
    error,
  });
}

function pushEvent(state: TranscriptState, record: ChatLogRecord, text: string) {
  state.open.clear();
  state.items.push({ type: 'event', id: itemId(record), text, at: record.at });
}

/** Append to the open assistant turn (opening one if needed); returns its slot. */
function appendBlock(
  state: TranscriptState,
  record: ChatLogRecord,
  key: string,
  block: ChatBlock,
): ToolSlot {
  let index = state.open.get(key);
  if (index === undefined || !isMessage(state.items[index])) {
    // Only the newest turn is ever appended to, so the map stays at one entry
    // instead of growing for the life of the session.
    state.open.clear();
    state.items.push({
      type: 'message',
      id: itemId(record),
      author: AUTHOR_AGENT,
      at: record.at,
      blocks: [],
    });
    index = state.items.length - 1;
    state.open.set(key, index);
  }
  const message = state.items[index] as ChatMessageData;
  const existing = message.blocks ?? [];
  const blocks = [...existing, keyed(block, index, existing.length)];
  state.items[index] = { ...message, blocks };
  return { item: index, block: blocks.length - 1 };
}

/* Tool boxes remember whether the user expanded them, and that state is held
   by ChatView against this key — because folding a page replaces the block,
   its array and the message object, which rebuilds the box itself. Stamped
   here, at the one place blocks are created, so the paths with no tool id of
   their own (codex function calls, thinking, the generic fallback, orphaned
   results) are covered too.

   `<item index>#<block index>` is unique and stable: folding only ever
   appends items and blocks, never reorders or drops them. The item's own id
   is not enough — one record can produce several items (two orphaned tool
   results in a turn share `ev-<seq>`), and those would collide. */
function keyed(block: ChatBlock, item: number, index: number): ChatBlock {
  if (block.kind !== 'tool') return block;
  return { kind: 'tool', tool: { ...block.tool, key: `${item}#${index}` } };
}

function resolve(
  state: TranscriptState,
  record: ChatLogRecord,
  id: string | undefined,
  failed: boolean,
  text: string,
  extra: ChatBlock[],
  opts: Opts,
) {
  const status: ChatToolCallData['status'] = failed ? 'error' : 'success';
  const result = clip(text, opts.maxResult);
  const slot = id ? state.pending.get(toolKey(record, id)) : undefined;
  if (!slot) {
    // The call itself never made it into the log (truncated page, or a
    // result echoed by a session we're not following). Show it standalone
    // rather than dropping the output.
    pushMessage(state, record, AUTHOR_AGENT, [
      { kind: 'tool', tool: { name: 'tool result', status, result } },
      ...extra,
    ]);
    return;
  }
  patchTool(state, slot, (tool) => ({ ...tool, status, result }));
  if (extra.length > 0) {
    const message = state.items[slot.item] as ChatMessageData;
    const blocks = message.blocks ?? [];
    state.items[slot.item] = {
      ...message,
      blocks: [...blocks, ...extra.map((block, i) => keyed(block, slot.item, blocks.length + i))],
    };
  }
  state.pending.delete(toolKey(record, id!));
}

function patchTool(
  state: TranscriptState,
  slot: ToolSlot,
  patch: (tool: ChatToolCallData) => ChatToolCallData,
) {
  const message = state.items[slot.item];
  if (!isMessage(message)) return;
  const blocks = (message.blocks ?? []).slice();
  const block = blocks[slot.block];
  if (!block || block.kind !== 'tool') return;
  blocks[slot.block] = { kind: 'tool', tool: patch(block.tool) };
  state.items[slot.item] = { ...message, blocks };
}

function isMessage(item: ChatItem | undefined): item is ChatMessageData {
  return !!item && (item.type === undefined || item.type === 'message');
}

function itemId(record: ChatLogRecord) {
  return `ev-${record.seq ?? 0}`;
}

// Concurrent sessions can hand out the same tool id, so pairing is scoped to
// the transcript the record came from.
function toolKey(record: ChatLogRecord, id: string) {
  return `${record.source ?? ''}#${id}`;
}

function thinkingBlock(text: string, opts: Opts): ChatBlock {
  return {
    kind: 'tool',
    tool: {
      name: 'thinking',
      status: 'success',
      summary: firstLine(text, 90),
      result: clip(text, opts.maxResult),
    },
  };
}

function imageBlock(block: Record<string, unknown>, opts: Opts): ChatBlock | undefined {
  const source = asObject(block.source);
  const data = str(source?.data);
  if (!data) return undefined;
  if (data.length > opts.maxInlineImage) {
    return { kind: 'text', text: `_(image dropped — ${data.length} bytes)_`, markdown: true };
  }
  const media = str(source?.media_type) ?? 'image/png';
  return { kind: 'image', src: `data:${media};base64,${data}` };
}

/* ---------------- tool presentation --------------------------------------- */

/** `mcp__chrome-tools__computer` reads better as `chrome-tools/computer`. */
export function toolLabel(name: string): string {
  const parts = name.split('__');
  if (parts.length >= 3 && parts[0] === 'mcp') return `${parts[1]}/${parts.slice(2).join('__')}`;
  return name;
}

/** The one-liner beside a collapsed tool call. */
export function toolSummary(name: string, input: unknown): string | undefined {
  const args = asObject(input);
  if (!args) return undefined;
  const path = (key: string) => basename(str(args[key]) ?? '');
  switch (name) {
    case 'Bash':
      return clip(str(args.description) ?? firstLine(str(args.command) ?? '', 100), 100);
    case 'Read': {
      const offset = args.offset === undefined ? '' : `:${args.offset}`;
      const limit = args.limit === undefined ? '' : ` (+${args.limit})`;
      return `${path('file_path')}${offset}${limit}`;
    }
    case 'Edit':
      return `${path('file_path')}${args.replace_all === true ? ' · all' : ''}`;
    case 'Write': {
      const size = str(args.content)?.length;
      return `${path('file_path')}${size === undefined ? '' : ` · ${size} chars`}`;
    }
    case 'NotebookEdit':
      return path('notebook_path');
    case 'Grep':
      return `${str(args.pattern) ?? ''}${args.path ? ` in ${path('path')}` : ''}`;
    case 'Glob':
      return str(args.pattern);
    case 'Agent':
    case 'Task':
      return `${str(args.subagent_type) ?? 'agent'}: ${str(args.description) ?? ''}`;
    case 'TaskCreate':
      return str(args.subject);
    case 'TaskUpdate':
      return `${str(args.taskId) ?? ''} → ${str(args.status) ?? ''}`;
    case 'Skill':
      return str(args.skill);
    case 'ToolSearch':
    case 'WebSearch':
      return clip(str(args.query) ?? '', 80);
    case 'WebFetch':
      return str(args.url);
    case 'ExitPlanMode':
      return firstLine(str(args.plan) ?? '', 80);
  }
  // Unknown tool: the first scalar argument is usually the interesting one.
  for (const [key, value] of Object.entries(args)) {
    if (typeof value === 'string' && value) return clip(`${key}=${firstLine(value, 80)}`, 80);
    if (typeof value === 'number') return `${key}=${value}`;
  }
  return undefined;
}

function renderArgs(name: string, input: unknown, opts: Opts): string | undefined {
  const args = asObject(input);
  if (!args || Object.keys(args).length === 0) {
    return typeof input === 'string' && input ? clip(input, opts.maxArgs) : undefined;
  }
  // Clip the long field, never the file path that says what was touched.
  switch (name) {
    case 'Bash':
      return clip(str(args.command) ?? '', opts.maxArgs);
    case 'Write':
      return `${str(args.file_path) ?? ''}\n\n${clip(str(args.content) ?? '', opts.maxArgs)}`;
    case 'Edit':
      return [
        str(args.file_path) ?? '',
        '--- old',
        clip(str(args.old_string) ?? '', opts.maxArgs / 2),
        '+++ new',
        clip(str(args.new_string) ?? '', opts.maxArgs / 2),
      ].join('\n');
    default:
      return clip(JSON.stringify(args, null, 2), opts.maxArgs);
  }
}

/* ---------------- text helpers -------------------------------------------- */

/** Keep the head and the tail — the ends of a long output are what matter. */
export function clip(text: string, max: number): string {
  if (text.length <= max) return text;
  const head = Math.floor(max * 0.7);
  const tail = max - head;
  return `${text.slice(0, head)}\n… ${text.length - max} chars elided …\n${text.slice(-tail)}`;
}

function firstLine(text: string, max: number): string {
  const line = text.trim().split('\n', 1)[0] ?? '';
  return clip(line, max);
}

function resultText(value: unknown): string {
  if (typeof value === 'string') return value;
  if (Array.isArray(value)) {
    return value
      .map((entry) => {
        const block = asObject(entry);
        if (!block) return String(entry);
        switch (str(block.type)) {
          case 'text':
          case 'input_text':
            return str(block.text) ?? '';
          case 'image':
            return `[image ${str(asObject(block.source)?.media_type) ?? ''}]`.trim();
          case 'tool_reference':
            return `[tool ${str(block.tool_name) ?? ''}]`.trim();
          default:
            return `[${str(block.type) ?? 'block'}]`;
        }
      })
      .join('\n');
  }
  if (value === undefined || value === null) return '';
  return JSON.stringify(value);
}

function joinText(blocks: Array<Record<string, unknown> | undefined>): string {
  return blocks
    .filter((block) => block && (str(block.type) ?? 'text').endsWith('text'))
    .map((block) => str(block!.text) ?? '')
    .filter(Boolean)
    .join('\n');
}

function stripTags(text: string): string {
  return text.replace(/<\/?[a-z][a-z0-9-]*>/gi, '').trim();
}

function tagInner(text: string, tag: string): string | undefined {
  const match = new RegExp(`<${tag}>([\\s\\S]*?)</${tag}>`).exec(text);
  return match?.[1]?.trim() || undefined;
}

// Reminders are appended to the user's own text; they aren't part of it.
function stripTrailingReminder(text: string): string {
  return text.replace(/<system-reminder>[\s\S]*?<\/system-reminder>\s*$/g, '');
}

function parseJson(text: string): unknown {
  try {
    return JSON.parse(text);
  } catch {
    return undefined;
  }
}

function basename(path: string): string {
  return path.split('/').pop() || path;
}

function asObject(value: unknown): Record<string, unknown> | undefined {
  return typeof value === 'object' && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : undefined;
}

function str(value: unknown): string | undefined {
  return typeof value === 'string' ? value : undefined;
}
