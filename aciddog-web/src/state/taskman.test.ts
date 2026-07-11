import { beforeEach, describe, expect, it, vi } from 'vitest';

import { canMove, createTaskmanStore, taskAgentBadge } from './taskman';
import type { TaskAgent, TaskColumn } from '../api/types';

const col = (id: string, to: string[], terminal = false): TaskColumn => ({
  id,
  name: id,
  order: 0,
  transitions_to: to,
  terminal,
});

const columns = [col('c-a', ['c-b']), col('c-b', ['c-a', 'c-done']), col('c-done', [], true)];

describe('canMove', () => {
  it('follows the transition rules', () => {
    expect(canMove(columns, 'c-a', 'c-b')).toBe(true);
    expect(canMove(columns, 'c-b', 'c-a')).toBe(true);
    expect(canMove(columns, 'c-a', 'c-done')).toBe(false);
  });

  it('empty rules mean no moves out (not allow-all)', () => {
    expect(canMove(columns, 'c-done', 'c-a')).toBe(false);
  });

  it('same column is always a legal no-op', () => {
    expect(canMove(columns, 'c-done', 'c-done')).toBe(true);
  });

  it('unknown columns are never legal', () => {
    expect(canMove(columns, 'c-a', 'c-nope')).toBe(false);
    expect(canMove(columns, 'c-nope', 'c-a')).toBe(false);
  });
});

describe('taskAgentBadge', () => {
  const agent = (over: Partial<TaskAgent>): TaskAgent => ({
    id: 'a-1',
    name: 'dev',
    kind: 'persistent',
    status: 'online',
    registered_at: 't',
    last_seen_at: 't',
    ...over,
  });

  it('offline wins over any run state', () => {
    expect(taskAgentBadge(agent({ status: 'offline', run_state: 'working' })).label).toBe(
      'offline',
    );
  });

  it('maps live run states and falls back to online', () => {
    expect(taskAgentBadge(agent({ run_state: 'working' }))).toEqual({
      label: 'working',
      tone: 'info',
    });
    expect(taskAgentBadge(agent({ run_state: 'blocked' })).tone).toBe('warning');
    expect(taskAgentBadge(agent({})).label).toBe('online');
  });
});

// --- store behaviour over a stubbed fetch -------------------------------------

const board = {
  columns,
  tasks: [
    {
      id: 't-1',
      title: 'do it',
      description: '',
      column: 'c-a',
      worklog: [],
      created_at: 'x',
      updated_at: 'x',
    },
  ],
  agents: [],
  seq: 3,
};

function stubFetch(overrides: Record<string, unknown> = {}, status = 200) {
  const fixture = (url: string): unknown => {
    for (const [suffix, body] of Object.entries(overrides)) {
      if (url.includes(suffix)) return body;
    }
    if (url.includes('/api/task/info')) return { available: true };
    if (url.includes('/api/task/board')) return board;
    if (url.includes('/api/task/templates')) return { templates: [] };
    if (url.includes('/api/task/mailboxes')) return { counts: { user: 2 } };
    if (url.includes('/api/task/mailbox')) return { messages: [] };
    return {};
  };
  const mock = vi.fn(
    async (url: unknown, _init?: RequestInit) =>
      new Response(JSON.stringify(fixture(String(url))), { status }),
  );
  vi.stubGlobal('fetch', mock);
  return mock;
}

describe('taskman store', () => {
  beforeEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it('start() loads availability, board and the unread badge', async () => {
    stubFetch();
    const store = createTaskmanStore();
    await store.start();
    expect(store.state.available).toBe(true);
    expect(store.state.tasks).toHaveLength(1);
    expect(store.state.columns).toHaveLength(3);
    expect(store.unreadUser()).toBe(2);
    expect(store.state.error).toBeNull();
  });

  it('a 503 taskd_unavailable flips available without an error banner', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async () =>
          new Response(
            JSON.stringify({
              ok: false,
              error: 'taskd_unavailable: aciddog-task daemon is not running',
            }),
            { status: 503 },
          ),
      ),
    );
    const store = createTaskmanStore();
    await store.loadAll();
    expect(store.state.available).toBe(false);
    expect(store.state.error).toBeNull();
  });

  it('other errors surface in the error banner', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: unknown) => {
        if (String(url).includes('/api/task/board')) {
          return new Response(JSON.stringify({ ok: false, error: 'boom' }), { status: 500 });
        }
        return new Response(JSON.stringify({ templates: [], counts: {} }), { status: 200 });
      }),
    );
    const store = createTaskmanStore();
    await store.loadAll();
    expect(store.state.error).toContain('boom');
  });

  it('task_changed events debounce into one scoped refetch', async () => {
    vi.useFakeTimers();
    const mock = stubFetch();
    const store = createTaskmanStore();
    store.notifyTaskChanged({ kind: 'task.moved', seq: 4 });
    store.notifyTaskChanged({ kind: 'task.created', seq: 5 });
    expect(mock).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(600);
    const urls = mock.mock.calls.map((c) => String(c[0]));
    // One board fetch for the burst; no template/mail fetches for task events.
    expect(urls.filter((u) => u.includes('/api/task/board'))).toHaveLength(1);
    expect(urls.some((u) => u.includes('/api/task/templates'))).toBe(false);
    expect(urls.some((u) => u.includes('/api/task/mailboxes'))).toBe(false);
  });

  it('message events refresh unread counts', async () => {
    vi.useFakeTimers();
    const mock = stubFetch();
    const store = createTaskmanStore();
    store.notifyTaskChanged({ kind: 'message.sent', seq: 9 });
    await vi.advanceTimersByTimeAsync(600);
    const urls = mock.mock.calls.map((c) => String(c[0]));
    expect(urls.some((u) => u.includes('/api/task/mailboxes'))).toBe(true);
    expect(store.unreadUser()).toBe(2);
  });

  it('a mailbox that drops to zero unread clears from the badge', async () => {
    let counts: Record<string, number> = { user: 2 };
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: unknown) => {
        if (String(url).includes('/api/task/mailboxes')) {
          return new Response(JSON.stringify({ counts }), { status: 200 });
        }
        return new Response(JSON.stringify({}), { status: 200 });
      }),
    );
    const store = createTaskmanStore();
    await store.loadAll();
    expect(store.unreadUser()).toBe(2);
    // Everything read: the key disappears from the response entirely.
    counts = {};
    await store.loadAll();
    expect(store.unreadUser()).toBe(0);
  });

  it('recheck() recovers after the daemon comes back', async () => {
    // Page loaded while the daemon was down…
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async () =>
          new Response(JSON.stringify({ ok: false, error: 'taskd_unavailable: down' }), {
            status: 503,
          }),
      ),
    );
    const store = createTaskmanStore();
    await store.start();
    expect(store.state.available).toBe(false);
    // …then the daemon (or the whole container) came up: a recheck — fired on
    // socket reconnect or opening the Tasks section — recovers everything.
    stubFetch();
    await store.recheck();
    expect(store.state.available).toBe(true);
    expect(store.state.tasks).toHaveLength(1);
  });

  it('a daemon-down event flips availability immediately', () => {
    stubFetch();
    const store = createTaskmanStore();
    store.notifyTaskChanged({ kind: 'daemon', available: false });
    expect(store.state.available).toBe(false);
  });

  it('opening the user inbox acks its unread messages', async () => {
    const mock = stubFetch({
      '/api/task/mailbox?': {
        messages: [
          { id: 'm-1', from: 'a-1', to: 'user', body: 'hi', sent_at: 'x', acked_at: null },
          { id: 'm-2', from: 'a-1', to: 'user', body: 'old', sent_at: 'x', acked_at: 'y' },
        ],
      },
    });
    const store = createTaskmanStore();
    await store.openBox('user');
    const ackCall = mock.mock.calls.find((c) => String(c[0]).includes('/api/task/mailbox/ack'));
    expect(ackCall).toBeTruthy();
    const body = JSON.parse(String(ackCall![1]?.body));
    expect(body.ids).toEqual(['m-1']);
  });
});
