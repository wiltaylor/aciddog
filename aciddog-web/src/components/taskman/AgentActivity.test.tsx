import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { ChatLogManifest, ChatLogRecord, TaskAgent, TaskWorklogEntry } from '../../api/types';

// Only the two chat-log reads are stubbed; the rest of the client (and the real
// `taskAgentBadge`, whose mapping the offline case asserts) stays genuine.
const hoisted = vi.hoisted(() => ({
  chatLogs: vi.fn(),
  chatLogRead: vi.fn(),
}));

vi.mock('../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/client')>()),
  chatLogs: hoisted.chatLogs,
  chatLogRead: hoisted.chatLogRead,
}));

import AgentActivity from './AgentActivity';
// `?raw` for the read-only assertion at the bottom: the invariant is what the
// checked-in file declares, not what one render happens to do.
import source from './AgentActivity.tsx?raw';

const agent = (over: Partial<TaskAgent> = {}): TaskAgent => ({
  id: 'a-1',
  name: 'coder-1',
  definition: 'coder',
  status: 'online',
  run_state: 'working',
  run_pid: 4242,
  registered_at: '2026-01-01T00:00:00Z',
  last_seen_at: '2026-01-01T00:00:00Z',
  ...over,
});

const manifest = (over: Partial<ChatLogManifest> = {}): ChatLogManifest => ({
  id: 'chat-1-4242',
  harness: 'claude',
  cwd: '/work/ws',
  pid: 4242,
  started_at: '2026-07-30T05:18:14Z',
  status: 'active',
  events: 0,
  ...over,
});

// One claude assistant turn, in the shape `foldClaude` reads.
const say = (seq: number, text: string): ChatLogRecord => ({
  record: 'event',
  seq,
  at: '2026-07-30T05:18:20Z',
  source: '/home/o/.claude/projects/ws/session.jsonl',
  raw: {
    type: 'assistant',
    message: { id: `msg-${seq}`, content: [{ type: 'text', text }] },
  },
});

// A tool call, so the collapsed tool row is covered too.
const tool = (seq: number, name: string, input: Record<string, unknown>): ChatLogRecord => ({
  record: 'event',
  seq,
  at: '2026-07-30T05:18:21Z',
  source: '/home/o/.claude/projects/ws/session.jsonl',
  raw: {
    type: 'assistant',
    message: { id: `msg-${seq}`, content: [{ type: 'tool_use', id: `t${seq}`, name, input }] },
  },
});

const worklog: TaskWorklogEntry[] = [
  { at: '2026-07-30T04:00:00Z', author: 'user', text: 'first note' },
  { at: '2026-07-30T05:00:00Z', author: 'a-1', text: 'picked the ticket up' },
];

let dispose: (() => void) | undefined;

beforeEach(() => {
  hoisted.chatLogs.mockReset();
  hoisted.chatLogRead.mockReset();
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  vi.useRealTimers();
  document.body.replaceChildren();
});

const flush = () => new Promise((resolve) => setTimeout(resolve, 20));

interface MountOptions {
  assignee?: TaskAgent;
  attachable?: boolean;
  worklog?: TaskWorklogEntry[];
}

const mount = (options: MountOptions = {}) => {
  const onAttach = vi.fn();
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(
    () => (
      <AgentActivity
        workspaceId="ws-1"
        taskId="t-1"
        assignee={options.assignee}
        worklog={options.worklog ?? worklog}
        attachable={options.attachable ?? true}
        attachLabel="Attach"
        onAttach={onAttach}
        actorName={(actor) => (actor === 'a-1' ? 'coder' : actor)}
      />
    ),
    host,
  );
  return { host, onAttach };
};

const rows = (host: HTMLElement) => [...host.querySelectorAll('.agent-activity-row')];
const head = (host: HTMLElement) => host.querySelector<HTMLButtonElement>('.agent-activity-head')!;

describe('AgentActivity', () => {
  it('shows the badge and the latest worklog entry for an offline assignee, reading nothing', async () => {
    const { host } = mount({ assignee: agent({ status: 'offline', run_state: null }) });
    await flush();

    expect(host.querySelector('.fbadge')!.textContent!.trim()).toBe('offline');
    const entry = host.querySelector('.agent-activity-worklog')!;
    expect(entry.textContent).toContain('picked the ticket up');
    // With its timestamp — the fallback's whole job is saying when.
    expect(entry.textContent).toContain('2026-07-30T05:00:00Z');
    expect(hoisted.chatLogs).not.toHaveBeenCalled();
    expect(hoisted.chatLogRead).not.toHaveBeenCalled();
  });

  it('renders an unassigned card without error and issues no requests', async () => {
    const { host } = mount({ assignee: undefined, attachable: false });
    await flush();

    expect(host.querySelector('.agent-activity')).not.toBeNull();
    expect(host.querySelector('.fbadge')).toBeNull();
    expect(host.querySelector('.agent-activity-worklog')!.textContent).toContain('picked the');
    expect(hoisted.chatLogs).not.toHaveBeenCalled();
    expect(hoisted.chatLogRead).not.toHaveBeenCalled();
  });

  it('offers the attach escalation when the online assignee has no chat log', async () => {
    hoisted.chatLogs.mockResolvedValue([manifest({ pid: 99 })]);
    const { host, onAttach } = mount({ assignee: agent() });
    await flush();

    expect(host.textContent).toContain('No chat log for this session');
    expect(hoisted.chatLogRead).not.toHaveBeenCalled();
    const button = host.querySelector<HTMLButtonElement>('.agent-activity-actions button')!;
    expect(button.textContent).toContain('Attach');
    button.click();
    expect(onAttach).toHaveBeenCalled();
  });

  // A manifest that captured nothing must not render as a blank panel.
  it('shows the empty state for a log with zero events', async () => {
    const log = manifest();
    hoisted.chatLogs.mockResolvedValue([log]);
    hoisted.chatLogRead.mockResolvedValue({ manifest: log, records: [] });
    const { host } = mount({ assignee: agent() });
    await flush();

    expect(host.textContent).toContain('No transcript yet');
    expect(host.querySelector('.agent-activity-list')).toBeNull();
  });

  it('renders the transcript tail, newest last, with tool calls collapsed', async () => {
    const log = manifest({ events: 3 });
    hoisted.chatLogs.mockResolvedValue([log]);
    hoisted.chatLogRead.mockResolvedValue({
      manifest: log,
      records: [
        say(1, 'looking at it'),
        tool(2, 'Read', { file_path: '/w/TaskDetail.tsx' }),
        say(3, 'found it'),
      ],
    });
    const { host } = mount({ assignee: agent() });
    await flush();

    const list = rows(host);
    expect(list).toHaveLength(3);
    expect(list[0].textContent).toContain('looking at it');
    expect(list[2].textContent).toContain('found it');
    expect(list[1].querySelector('.agent-activity-tool-name')!.textContent).toBe('Read');
    expect(list[1].querySelector('.agent-activity-tool-summary')!.textContent).toContain(
      'TaskDetail.tsx',
    );
    // The author label is the definition name, not the instance name.
    expect(list[0].querySelector('.agent-activity-author')!.textContent).toBe('coder');
  });

  // Regression guard: AgentChat reads from cursor 0 because it renders the
  // whole conversation. The drawer wants the tail, and a 5000-event log paged
  // from zero is three full 2000-record pages before the first row appears.
  it('seeks to the tail instead of paging a long log from zero', async () => {
    const log = manifest({ events: 5000 });
    hoisted.chatLogs.mockResolvedValue([log]);
    hoisted.chatLogRead.mockResolvedValue({ manifest: log, records: [] });
    mount({ assignee: agent() });
    await flush();

    expect(hoisted.chatLogRead).toHaveBeenCalledWith('ws-1', 'chat-1-4242', 4800);
    expect(hoisted.chatLogRead).not.toHaveBeenCalledWith('ws-1', 'chat-1-4242', 0);
  });

  it('trims the buffer to the row cap when fed more', async () => {
    const records = Array.from({ length: 40 }, (_, i) => say(i + 1, `line ${i + 1}`));
    const log = manifest({ events: records.length });
    hoisted.chatLogs.mockResolvedValue([log]);
    hoisted.chatLogRead.mockResolvedValue({ manifest: log, records });
    const { host } = mount({ assignee: agent() });
    await flush();

    const list = rows(host);
    expect(list).toHaveLength(30);
    // The oldest ten are dropped, so the window is lines 11..40.
    expect(list[0].textContent).toContain('line 11');
    expect(list[29].textContent).toContain('line 40');
    expect(host.textContent).not.toContain('line 10');
  });

  it('stops polling on unmount and on collapse', async () => {
    vi.useFakeTimers();
    const log = manifest({ events: 1 });
    hoisted.chatLogs.mockResolvedValue([log]);
    hoisted.chatLogRead.mockResolvedValue({ manifest: log, records: [say(1, 'working')] });
    const { host } = mount({ assignee: agent() });
    await vi.advanceTimersByTimeAsync(1000);
    const whileOpen = hoisted.chatLogRead.mock.calls.length;
    expect(whileOpen).toBeGreaterThan(0);

    // Collapsing tears the interval down and drops the buffer.
    head(host).click();
    await vi.advanceTimersByTimeAsync(5000);
    expect(hoisted.chatLogRead.mock.calls.length).toBe(whileOpen);
    expect(host.querySelector('.agent-activity-list')).toBeNull();

    // Re-expanding starts again; unmounting stops for good.
    head(host).click();
    await vi.advanceTimersByTimeAsync(1000);
    const whileReopened = hoisted.chatLogRead.mock.calls.length;
    expect(whileReopened).toBeGreaterThan(whileOpen);
    dispose?.();
    dispose = undefined;
    await vi.advanceTimersByTimeAsync(5000);
    expect(hoisted.chatLogRead.mock.calls.length).toBe(whileReopened);
  });

  it('gives up after repeated read failures and offers a manual retry', async () => {
    vi.useFakeTimers();
    hoisted.chatLogs.mockRejectedValue(new Error('taskd unavailable'));
    const { host } = mount({ assignee: agent() });
    // Five consecutive failures: the first from the mount, then one a tick.
    await vi.advanceTimersByTimeAsync(6000);
    const attempts = hoisted.chatLogs.mock.calls.length;
    expect(attempts).toBe(5);
    expect(host.querySelector('.agent-activity-error')!.textContent).toContain('taskd unavailable');

    // The interval is gone — a stale pid must not be polled for forever.
    await vi.advanceTimersByTimeAsync(10_000);
    expect(hoisted.chatLogs.mock.calls.length).toBe(attempts);

    const retry = [...host.querySelectorAll<HTMLButtonElement>('.agent-activity-actions button')];
    const button = retry.find((b) => /Retry/.test(b.textContent ?? ''))!;
    const log = manifest({ events: 1 });
    hoisted.chatLogs.mockResolvedValue([log]);
    hoisted.chatLogRead.mockResolvedValue({ manifest: log, records: [say(1, 'back')] });
    button.click();
    await vi.advanceTimersByTimeAsync(1000);
    expect(host.textContent).toContain('back');
  });

  it('skips ticks while the tab is in the background', async () => {
    vi.useFakeTimers();
    const log = manifest({ events: 1 });
    hoisted.chatLogs.mockResolvedValue([log]);
    hoisted.chatLogRead.mockResolvedValue({ manifest: log, records: [say(1, 'working')] });
    mount({ assignee: agent() });
    await vi.advanceTimersByTimeAsync(1000);
    const whileVisible = hoisted.chatLogRead.mock.calls.length;

    Object.defineProperty(document, 'hidden', { configurable: true, get: () => true });
    try {
      await vi.advanceTimersByTimeAsync(10_000);
      expect(hoisted.chatLogRead.mock.calls.length).toBe(whileVisible);
    } finally {
      Reflect.deleteProperty(document, 'hidden');
    }
    // Back in the foreground it catches up on the next tick.
    await vi.advanceTimersByTimeAsync(1000);
    expect(hoisted.chatLogRead.mock.calls.length).toBeGreaterThan(whileVisible);
  });

  /* The preview is read-only by construction, and that is a stated acceptance
     criterion rather than a style preference: this component is a fork of
     AgentChat's polling loop, and AgentChat's other half types into the
     agent's PTY. Asserted over the source because a stray import is exactly
     how the write path would come back. */
  it('has no write path of any kind', () => {
    // Comments stripped: the component's own comments name `agentInput` to say
    // it is the thing deliberately not used.
    const code = source.replace(/\/\*[\s\S]*?\*\//g, '').replace(/\/\/.*$/gm, '');
    expect(code).not.toMatch(/agentInput/);
    expect(code).not.toMatch(/ChatComposer/);
    expect(code).not.toMatch(/onKeyDown|onInput|onSubmit/);
    // No terminal socket either — the whole point of reading the chat log is
    // that detached ticket agents have no pane to connect to.
    expect(code).not.toMatch(/WebSocket|termSocketUrl/);
  });
});
