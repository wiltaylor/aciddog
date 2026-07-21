import { beforeEach, describe, expect, it, vi } from 'vitest';

import {
  allowedTransitions,
  createTaskmanStore,
  doneColumnId,
  mailGroupsFor,
  taskAgentBadge,
} from './taskman';
import type { TaskAgent, TaskColumn } from '../api/types';

const col = (id: string, order = 0, transitions: string[] | null = null): TaskColumn => ({
  id,
  board: 'w-1',
  name: id,
  order,
  description: '',
  transitions,
});

const columns = [col('c-a', 0), col('c-b', 1), col('c-done', 2)];

describe('column helpers', () => {
  it('doneColumnId is the highest-order column', () => {
    expect(doneColumnId(columns)).toBe('c-done');
    expect(doneColumnId([])).toBeNull();
  });

  it('allowedTransitions defaults to adjacency and honors explicit lists', () => {
    expect(allowedTransitions(columns, 'c-a').map((c) => c.id)).toEqual(['c-b']);
    expect(allowedTransitions(columns, 'c-b').map((c) => c.id)).toEqual(['c-a', 'c-done']);
    const custom = [col('c-a', 0, ['c-done']), col('c-b', 1), col('c-done', 2)];
    expect(allowedTransitions(custom, 'c-a').map((c) => c.id)).toEqual(['c-done']);
    expect(allowedTransitions(columns, 'c-nope')).toEqual([]);
  });
});

describe('taskAgentBadge', () => {
  const agent = (over: Partial<TaskAgent>): TaskAgent => ({
    id: 'a-1',
    name: 'dev',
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

describe('mailGroupsFor', () => {
  const agent = (over: Partial<TaskAgent>): TaskAgent => ({
    id: 'a-1',
    name: 'dev',
    status: 'offline',
    registered_at: '2026-01-01T00:00:00Z',
    last_seen_at: 't',
    ...over,
  });

  it('bundles session agents under their definition mailbox', () => {
    const groups = mailGroupsFor(
      [
        agent({ id: 'a-def', name: 'dev', mailbox_status: 'active' }),
        agent({ id: 'a-s1', name: 'dev-t1', definition: 'dev', status: 'online' }),
        agent({ id: 'a-s2', name: 'dev-t2', definition: 'dev' }),
      ],
      { 'a-def': 1, 'a-s1': 2 },
    );
    expect(groups).toHaveLength(1);
    expect(groups[0]).toMatchObject({
      id: 'a-def',
      name: 'dev',
      unread: 3,
      online: true,
      archived: false,
    });
    expect(groups[0].memberIds).toEqual(['a-def', 'a-s1', 'a-s2']);
  });

  it('session-only groups anchor on the newest member', () => {
    const groups = mailGroupsFor(
      [
        agent({ id: 'a-old', name: 'cli', registered_at: '2026-01-01T00:00:00Z' }),
        agent({ id: 'a-new', name: 'cli', registered_at: '2026-02-01T00:00:00Z' }),
      ],
      {},
    );
    expect(groups).toHaveLength(1);
    expect(groups[0].id).toBe('a-new');
  });

  it('archived mailboxes stay archived unless a session member is live', () => {
    const archived = mailGroupsFor([agent({ id: 'a-1', mailbox_status: 'archived' })], {});
    expect(archived[0].archived).toBe(true);
    const revived = mailGroupsFor(
      [
        agent({ id: 'a-1', mailbox_status: 'archived' }),
        agent({ id: 'a-s', name: 'dev-t1', definition: 'dev', status: 'online' }),
      ],
      {},
    );
    expect(revived[0].archived).toBe(false);
  });

  it('keeps distinct names apart', () => {
    const groups = mailGroupsFor(
      [
        agent({ id: 'a-1', name: 'dev', mailbox_status: 'active' }),
        agent({ id: 'a-2', name: 'review', mailbox_status: 'active' }),
      ],
      {},
    );
    expect(groups.map((g) => g.name).sort()).toEqual(['dev', 'review']);
  });
});

// --- store behaviour over a stubbed fetch -------------------------------------

const board = {
  board: { id: 'w-1' },
  columns,
  tasks: [
    {
      id: 't-1',
      board: 'w-1',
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

const allAgents = [
  {
    id: 'a-1',
    name: 'one',
    workspace: 'w-1',
    status: 'online',
    registered_at: 't',
    last_seen_at: 't',
  },
  {
    id: 'a-2',
    name: 'two',
    workspace: 'w-2',
    status: 'online',
    registered_at: 't',
    last_seen_at: 't',
  },
  {
    id: 'a-3',
    name: 'free',
    workspace: null,
    status: 'offline',
    registered_at: 't',
    last_seen_at: 't',
  },
];

const userInbox = [
  { id: 'm-1', from: 'a-1', to: 'user', body: 'hi from w-1', sent_at: 'x', acked_at: null },
  { id: 'm-2', from: 'a-2', to: 'user', body: 'hi from w-2', sent_at: 'x', acked_at: null },
  { id: 'm-3', from: 'a-1', to: 'user', body: 'old', sent_at: 'x', acked_at: 'y' },
];

function stubFetch(overrides: Record<string, unknown> = {}, status = 200) {
  const fixture = (url: string): unknown => {
    for (const [suffix, body] of Object.entries(overrides)) {
      if (url.includes(suffix)) return body;
    }
    if (url.includes('/api/task/info')) return { available: true };
    if (url.includes('/api/task/board')) return board;
    if (url.includes('/api/task/agents')) return { agents: allAgents };
    if (url.includes('/api/task/mailboxes')) return { counts: { user: 2 } };
    if (url.includes('/api/task/mailbox')) return { messages: userInbox };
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

  it('start() loads availability, agents and the inbox; setWorkspace loads the board', async () => {
    const mock = stubFetch();
    const store = createTaskmanStore();
    await store.start();
    expect(store.state.available).toBe(true);
    expect(store.state.allAgents).toHaveLength(3);
    // No workspace yet — no board fetch.
    expect(mock.mock.calls.some((c) => String(c[0]).includes('/api/task/board'))).toBe(false);
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    const boardUrl = mock.mock.calls
      .map((c) => String(c[0]))
      .find((u) => u.includes('/api/task/board'));
    expect(boardUrl).toContain('workspace=w-1');
    expect(store.state.tasks).toHaveLength(1);
    expect(store.state.columns).toHaveLength(3);
    expect(store.state.error).toBeNull();
  });

  it('switching workspace resets board state and the detail drawer', async () => {
    stubFetch();
    const store = createTaskmanStore();
    await store.start();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    await store.openTask('t-1');
    store.setWorkspace('w-2');
    expect(store.state.loaded).toBe(false);
    expect(store.state.detailId).toBeNull();
    expect(store.state.selectedBox).toBeNull();
  });

  it('agentsFor and unreadForWorkspace scope by agent workspace', async () => {
    stubFetch();
    const store = createTaskmanStore();
    await store.start();
    expect(store.agentsFor('w-1').map((a) => a.id)).toEqual(['a-1', 'a-3']);
    // m-1 (from w-1's agent, unacked) counts; m-2 is w-2's; m-3 is acked.
    expect(store.unreadForWorkspace('w-1')).toBe(1);
    expect(store.unreadForWorkspace('w-2')).toBe(1);
    expect(store.unreadForWorkspace('w-9')).toBe(0);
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
    // Fail the user-inbox fetch (the last load in the batch): a success that
    // resolves after a failure clears the banner by design, so the test pins
    // the error to the final request.
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: unknown) => {
        if (String(url).includes('/api/task/mailbox?')) {
          return new Response(JSON.stringify({ ok: false, error: 'boom' }), { status: 500 });
        }
        return new Response(JSON.stringify({ agents: [], counts: {} }), { status: 200 });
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
    store.setWorkspace('w-1');
    await vi.runOnlyPendingTimersAsync();
    mock.mockClear();
    store.notifyTaskChanged({ kind: 'task.moved', seq: 4 });
    store.notifyTaskChanged({ kind: 'task.created', seq: 5 });
    expect(mock).not.toHaveBeenCalled();
    await vi.advanceTimersByTimeAsync(600);
    const urls = mock.mock.calls.map((c) => String(c[0]));
    // One board fetch for the burst; no agent/mail fetches for task events.
    expect(urls.filter((u) => u.includes('/api/task/board'))).toHaveLength(1);
    expect(urls.some((u) => u.includes('/api/task/agents'))).toBe(false);
    expect(urls.some((u) => u.includes('/api/task/mailboxes'))).toBe(false);
  });

  it('message events refresh unread counts and the user inbox', async () => {
    vi.useFakeTimers();
    const mock = stubFetch();
    const store = createTaskmanStore();
    store.notifyTaskChanged({ kind: 'message.sent', seq: 9 });
    await vi.advanceTimersByTimeAsync(600);
    const urls = mock.mock.calls.map((c) => String(c[0]));
    expect(urls.some((u) => u.includes('/api/task/mailboxes'))).toBe(true);
    expect(urls.some((u) => u.includes('box=user'))).toBe(true);
    expect(store.state.userInbox).toHaveLength(3);
  });

  it('a mailbox that drops to zero unread clears from the counts', async () => {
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
    expect(store.state.unread['user']).toBe(2);
    // Everything read: the key disappears from the response entirely.
    counts = {};
    await store.loadAll();
    expect(store.state.unread['user']).toBeUndefined();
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
    store.setWorkspace('w-1');
    expect(store.state.available).toBe(false);
    // …then the daemon (or the whole container) came up: a recheck — fired on
    // socket reconnect or opening a board view — recovers everything.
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

  it('ackUser acks exactly the given ids and refreshes the inbox', async () => {
    const mock = stubFetch();
    const store = createTaskmanStore();
    await store.ackUser(['m-1']);
    const ackCall = mock.mock.calls.find((c) => String(c[0]).includes('/api/task/mailbox/ack'));
    expect(ackCall).toBeTruthy();
    const body = JSON.parse(String(ackCall![1]?.body));
    expect(body.ids).toEqual(['m-1']);
    // No-op for an empty list.
    mock.mockClear();
    await store.ackUser([]);
    expect(mock).not.toHaveBeenCalled();
  });
});
