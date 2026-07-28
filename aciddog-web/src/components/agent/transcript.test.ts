import { describe, expect, it } from 'vitest';

import type { ChatLogRecord } from '../../api/types';
import type { ChatMessageData, ChatToolCallData } from '@forge/chat';
import {
  appendRecords,
  buildTranscript,
  clip,
  emptyTranscript,
  sealTranscript,
  toolLabel,
  toolSummary,
} from './transcript';

let seq = 0;
const event = (raw: unknown, extra?: Partial<ChatLogRecord>): ChatLogRecord => ({
  record: 'event',
  seq: ++seq,
  at: '2026-07-28T10:00:00Z',
  source: '/home/u/.claude/projects/p/main.jsonl',
  raw,
  ...extra,
});

const claude = {
  userText: () => event({ type: 'user', message: { role: 'user', content: 'fix the parser' } }),
  meta: () =>
    event({ type: 'user', isMeta: true, message: { role: 'user', content: 'skill preamble' } }),
  attachment: () => event({ type: 'attachment', attachment: { type: 'task_reminder' } }),
  turn: (id: string) =>
    event({
      type: 'assistant',
      message: {
        id,
        role: 'assistant',
        content: [
          { type: 'thinking', thinking: 'the parser splits on the wrong token\nmore' },
          { type: 'text', text: 'Found it.' },
          {
            type: 'tool_use',
            id: 'toolu_1',
            name: 'Read',
            input: { file_path: '/repo/src/parse.rs', offset: 40 },
          },
        ],
      },
    }),
  result: (isError: boolean) =>
    event({
      type: 'user',
      message: {
        role: 'user',
        content: [
          { type: 'tool_result', tool_use_id: 'toolu_1', is_error: isError, content: 'line one' },
        ],
      },
    }),
};

const items = (records: ChatLogRecord[]) => buildTranscript(records).items;
const message = (item: unknown) => item as ChatMessageData;
const tool = (item: unknown, index = 0) =>
  (message(item).blocks![index] as { kind: 'tool'; tool: ChatToolCallData }).tool;

describe('claude transcripts', () => {
  it('renders a user turn as a bubble and skips UI plumbing', () => {
    const out = items([claude.attachment(), claude.userText(), claude.meta()]);
    expect(out).toHaveLength(1);
    expect(message(out[0]).author).toBe('user');
    expect(message(out[0]).blocks).toEqual([
      { kind: 'text', text: 'fix the parser', markdown: true },
    ]);
  });

  it('folds one assistant turn into a single bubble', () => {
    const out = items([claude.turn('msg_1')]);
    expect(out).toHaveLength(1);
    const blocks = message(out[0]).blocks!;
    expect(blocks.map((b) => b.kind)).toEqual(['tool', 'text', 'tool']);
    expect(tool(out[0], 0).name).toBe('thinking');
    expect(tool(out[0], 2)).toMatchObject({
      name: 'Read',
      status: 'running',
      summary: 'parse.rs:40',
    });
  });

  it('pairs a tool result back onto its call', () => {
    const out = items([claude.turn('msg_1'), claude.result(false)]);
    expect(out).toHaveLength(1);
    expect(tool(out[0], 2)).toMatchObject({ status: 'success', result: 'line one' });
  });

  it('marks an is_error result as failed', () => {
    const out = items([claude.turn('msg_1'), claude.result(true)]);
    expect(tool(out[0], 2).status).toBe('error');
  });

  it('leaves an unanswered call running until the session is sealed', () => {
    const open = buildTranscript([claude.turn('msg_1')]);
    expect(tool(open.items[0], 2).status).toBe('running');
    const sealed = sealTranscript(open);
    expect(tool(sealed.items[0], 2).status).toBe('error');
    expect(sealed.pending.size).toBe(0);
  });

  it('keeps an orphan result rather than dropping the output', () => {
    const out = items([claude.result(false)]);
    expect(tool(out[0])).toMatchObject({ name: 'tool result', result: 'line one' });
  });

  it('announces a concurrent sub-agent session once', () => {
    const other = { source: '/home/u/.claude/projects/p/sub.jsonl' };
    const out = items([
      claude.userText(),
      event({ type: 'assistant', message: { id: 'x', content: [] } }, other),
      event({ type: 'assistant', message: { id: 'y', content: [] } }, other),
    ]);
    expect(out.filter((i) => i.type === 'event')).toHaveLength(1);
  });
});

describe('generic fallback', () => {
  it('uses the normalized fields when the raw shape is unknown', () => {
    const out = items([
      { record: 'event', seq: 900, kind: 'message', role: 'user', content: 'hi', raw: {} },
      { record: 'event', seq: 901, kind: 'tool', content: 'ran something', raw: { name: 'shell' } },
      { record: 'event', seq: 902, kind: 'system', content: '', raw: {} },
    ]);
    expect(message(out[0]).author).toBe('user');
    expect(tool(out[1])).toMatchObject({ name: 'shell', status: 'success' });
    expect(out[2].type).toBe('event');
  });
});

describe('incremental folding', () => {
  const records = [
    claude.userText(),
    claude.turn('msg_a'),
    claude.result(false),
    claude.userText(),
    claude.turn('msg_b'),
  ];

  it.each([1, 2, records.length])('matches a single fold at chunk size %i', (size) => {
    let state = emptyTranscript();
    for (let i = 0; i < records.length; i += size) {
      state = appendRecords(state, records.slice(i, i + size));
    }
    expect(state.items).toEqual(buildTranscript(records).items);
    expect(state.cursor).toBe(records[records.length - 1].seq);
  });

  it('ignores replays and non-event records', () => {
    const state = buildTranscript(records);
    const again = appendRecords(state, [...records, { record: 'footer', seq: 9999 }]);
    expect(again.items).toEqual(state.items);
  });

  it('does not mutate the previous state', () => {
    const first = buildTranscript([claude.turn('msg_1')]);
    const before = first.items.slice();
    appendRecords(first, [claude.result(false)]);
    expect(first.items).toEqual(before);
    expect(tool(first.items[0], 2).status).toBe('running');
  });
});

describe('presentation helpers', () => {
  it('shortens mcp tool names', () => {
    expect(toolLabel('mcp__chrome__computer')).toBe('chrome/computer');
    expect(toolLabel('Bash')).toBe('Bash');
  });

  it('summarizes the common tools', () => {
    expect(toolSummary('Bash', { command: 'ls -la', description: 'List files' })).toBe(
      'List files',
    );
    expect(toolSummary('Edit', { file_path: '/a/b.ts', replace_all: true })).toBe('b.ts · all');
    expect(toolSummary('Agent', { subagent_type: 'Explore', description: 'find it' })).toBe(
      'Explore: find it',
    );
    expect(toolSummary('Whatever', { thing: 'value' })).toBe('thing=value');
  });

  it('clips from both ends', () => {
    const out = clip('x'.repeat(200), 50);
    expect(out.startsWith('x'.repeat(35))).toBe(true);
    expect(out).toContain('150 chars elided');
  });
});
