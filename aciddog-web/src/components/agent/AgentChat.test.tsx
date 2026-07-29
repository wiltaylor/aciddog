import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../../api/client', () => ({
  agentInput: vi.fn(),
  chatLogs: vi.fn(),
  chatLogRead: vi.fn(),
}));

import { chatLogRead, chatLogs } from '../../api/client';
import type { ChatLogManifest, ChatLogRecord } from '../../api/types';
import AgentChat from './AgentChat';

const manifest = (over: Partial<ChatLogManifest> = {}): ChatLogManifest => ({
  id: 'chat-1-542',
  harness: 'omp',
  cwd: '/work/ws',
  pid: 542,
  started_at: '2026-07-29T05:18:14Z',
  status: 'active',
  events: 0,
  native_session: '019fac4f-21d2-7000-bb0f-cc0008899d9e',
  ...over,
});

// One omp assistant turn, in the shape `foldPi` reads.
const record: ChatLogRecord = {
  record: 'event',
  seq: 1,
  at: '2026-07-29T05:18:20Z',
  source: '/home/o/.omp/agent/sessions/ws/2026-07-29T05-18-14-994Z_019fac4f.jsonl',
  raw: {
    type: 'message',
    id: 'a6f01e3a',
    message: { role: 'assistant', content: [{ type: 'text', text: 'on it' }] },
  },
};

let dispose: (() => void) | undefined;

beforeEach(() => {
  vi.mocked(chatLogs).mockReset();
  vi.mocked(chatLogRead).mockReset();
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
});

const flush = () => new Promise((resolve) => setTimeout(resolve, 20));

const mount = async (records: ChatLogRecord[]) => {
  const log = manifest({ events: records.length });
  vi.mocked(chatLogs).mockResolvedValue([log]);
  vi.mocked(chatLogRead).mockResolvedValue({ manifest: log, records });
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(() => <AgentChat workspaceId="ws-1" pid={542} harness="omp" />, host);
  await flush();
  return host;
};

describe('AgentChat', () => {
  // Regression: the empty-state was gated on the manifest alone, so a bundle
  // that captured nothing (every omp session, before the chatlog fix) rendered
  // an empty ChatView — a featureless black pane with no explanation.
  it('shows the empty state when the manifest has no records', async () => {
    const host = await mount([]);
    expect(host.querySelector('.agent-chat-empty')).not.toBeNull();
    expect(host.querySelector('.agent-chat-view')).toBeNull();
  });

  it('renders the transcript once records arrive', async () => {
    const host = await mount([record]);
    expect(host.querySelector('.agent-chat-empty')).toBeNull();
    expect(host.querySelector('.agent-chat-view')).not.toBeNull();
    expect(host.textContent).toContain('on it');
  });
});
