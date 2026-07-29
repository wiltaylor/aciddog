import { afterEach, describe, expect, it, vi } from 'vitest';

import type { OverviewAgent, OverviewBoard, OverviewSnapshot } from '../api/types';
import {
  agentStateCounts,
  createOverviewStore,
  taskBucketTotals,
  totalActiveTasks,
  totalAgents,
  totalDoneTasks,
  workspaceAgentRows,
  workspaceTaskRows,
  type OverviewState,
} from './overview';

const agent = (overrides: Partial<OverviewAgent> = {}): OverviewAgent => ({
  workspace_id: 'ws-1',
  pid: 1,
  harness: 'claude',
  agent_name: null,
  state: 'idle',
  pinned: false,
  mail_worker: false,
  chat: false,
  cwd: '/work/one',
  ...overrides,
});

const board = (overrides: Partial<OverviewBoard> = {}): OverviewBoard => ({
  id: 'ws-1',
  workspace: 'ws-1',
  name: 'Main',
  active: 0,
  done: 0,
  blocked: 0,
  queued: 0,
  working: 0,
  waiting: 0,
  ...overrides,
});

const snapshot = (overrides: Partial<OverviewState> = {}): OverviewState => ({
  loaded: true,
  error: null,
  workspaces: [
    { id: 'ws-1', name: 'One' },
    { id: 'ws-2', name: 'Two' },
  ],
  agents: [],
  tasks: { available: true, boards: [] },
  ...overrides,
});

describe('agentStateCounts', () => {
  it('groups by live state, most common first', () => {
    const counts = agentStateCounts([
      agent({ pid: 1, state: 'working' }),
      agent({ pid: 2, state: 'working' }),
      agent({ pid: 3, state: 'idle' }),
    ]);
    expect(counts).toEqual([
      { label: 'working', tone: 'info', count: 2 },
      { label: 'idle', tone: 'success', count: 1 },
    ]);
  });

  it('groups sessions with no reported state as unknown', () => {
    expect(agentStateCounts([agent({ state: null })])).toEqual([
      { label: 'unknown', tone: 'neutral', count: 1 },
    ]);
  });

  it('breaks count ties by label so the order is stable across refreshes', () => {
    const counts = agentStateCounts([
      agent({ pid: 1, state: 'working' }),
      agent({ pid: 2, state: 'blocked' }),
      agent({ pid: 3, state: 'error' }),
    ]);
    expect(counts.map((c) => c.label)).toEqual(['blocked', 'error', 'working']);
  });
});

describe('workspaceAgentRows', () => {
  it('lists one row per workspace that has sessions, in snapshot order', () => {
    const rows = workspaceAgentRows(
      snapshot({
        agents: [
          agent({ pid: 1, workspace_id: 'ws-2', state: 'working' }),
          agent({ pid: 2, workspace_id: 'ws-1' }),
          agent({ pid: 3, workspace_id: 'ws-2', state: 'working' }),
        ],
      }),
    );
    expect(rows.map((r) => [r.name, r.count])).toEqual([
      ['One', 1],
      ['Two', 2],
    ]);
    expect(rows[1].states).toEqual([{ label: 'working', tone: 'info', count: 2 }]);
  });

  it('skips workspaces with no sessions', () => {
    const rows = workspaceAgentRows(snapshot({ agents: [agent({ workspace_id: 'ws-1' })] }));
    expect(rows.map((r) => r.workspaceId)).toEqual(['ws-1']);
  });

  it('groups sessions outside every workspace into a trailing row', () => {
    const rows = workspaceAgentRows(
      snapshot({
        agents: [
          agent({ pid: 1, workspace_id: 'ws-1' }),
          agent({ pid: 2, workspace_id: null, cwd: '/tmp' }),
          // A workspace the snapshot no longer lists counts as outside too.
          agent({ pid: 3, workspace_id: 'ws-gone' }),
        ],
      }),
    );
    expect(rows.map((r) => r.workspaceId)).toEqual(['ws-1', null]);
    expect(rows[1]).toMatchObject({ name: 'outside a workspace', count: 2 });
  });

  it('has no rows at all when nothing is running', () => {
    expect(workspaceAgentRows(snapshot())).toEqual([]);
  });
});

describe('workspaceTaskRows', () => {
  it('aggregates every board of a workspace into one row', () => {
    const rows = workspaceTaskRows(
      snapshot({
        tasks: {
          available: true,
          boards: [
            board({ id: 'ws-1', active: 3, done: 4, blocked: 1, working: 2 }),
            board({ id: 'b-review', name: 'Review', active: 2, done: 1, waiting: 2 }),
          ],
        },
      }),
    );
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({
      workspaceId: 'ws-1',
      active: 5,
      done: 5,
      blocked: 1,
      working: 2,
      waiting: 2,
      queued: 0,
    });
  });

  it('orders the sub-lines with the default board first, then by name', () => {
    const rows = workspaceTaskRows(
      snapshot({
        tasks: {
          available: true,
          boards: [
            board({ id: 'b-zeta', name: 'Zeta' }),
            board({ id: 'b-alpha', name: 'Alpha' }),
            board({ id: 'ws-1', name: 'Main' }),
          ],
        },
      }),
    );
    expect(rows[0].boards.map((b) => b.name)).toEqual(['Main', 'Alpha', 'Zeta']);
  });

  it('skips workspaces with no boards and boards with no workspace', () => {
    const rows = workspaceTaskRows(
      snapshot({
        tasks: {
          available: true,
          boards: [board({ id: 'ws-2', workspace: 'ws-2' }), board({ id: 'b-x', workspace: '' })],
        },
      }),
    );
    expect(rows.map((r) => r.workspaceId)).toEqual(['ws-2']);
  });
});

describe('card headline totals', () => {
  it('sums across every board and lists the buckets in priority order', () => {
    const state = snapshot({
      agents: [agent({ pid: 1 }), agent({ pid: 2 })],
      tasks: {
        available: true,
        boards: [
          board({ active: 4, done: 2, blocked: 1, queued: 1, working: 1, waiting: 1 }),
          board({ id: 'ws-2', workspace: 'ws-2', active: 1, done: 3, waiting: 1 }),
        ],
      },
    });
    expect(totalAgents(state)).toBe(2);
    expect(totalActiveTasks(state)).toBe(5);
    expect(totalDoneTasks(state)).toBe(5);
    expect(taskBucketTotals(state)).toEqual([
      { label: 'blocked', count: 1 },
      { label: 'queued', count: 1 },
      { label: 'working', count: 1 },
      { label: 'waiting', count: 2 },
    ]);
    // The buckets always account for exactly the active cards.
    expect(taskBucketTotals(state).reduce((n, b) => n + b.count, 0)).toBe(totalActiveTasks(state));
  });
});

// --- the store ---------------------------------------------------------------

const body: OverviewSnapshot = {
  workspaces: [{ id: 'ws-1', name: 'One' }],
  agents: [agent()],
  tasks: { available: true, boards: [board({ active: 1 })] },
};

const stubOverview = (payload: unknown = body, status = 200) => {
  const mock = vi.fn(
    async (_url: unknown, _init?: RequestInit) => new Response(JSON.stringify(payload), { status }),
  );
  vi.stubGlobal('fetch', mock);
  return mock;
};

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('createOverviewStore', () => {
  it('loads the snapshot on start and polls every 30s until stopped', async () => {
    vi.useFakeTimers();
    const mock = stubOverview();
    const store = createOverviewStore();

    store.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(String(mock.mock.calls[0][0])).toContain('/api/overview');
    expect(store.state.loaded).toBe(true);
    expect(store.state.agents).toHaveLength(1);
    expect(store.state.tasks.available).toBe(true);

    // A second start is a no-op — no duplicate interval.
    store.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(mock).toHaveBeenCalledTimes(1);

    await vi.advanceTimersByTimeAsync(30_000);
    expect(mock).toHaveBeenCalledTimes(2);

    // Stopped: the shell-out must not keep running for a user in a workspace.
    store.stop();
    await vi.advanceTimersByTimeAsync(90_000);
    expect(mock).toHaveBeenCalledTimes(2);
  });

  it('debounces event-driven refreshes and ignores them while stopped', async () => {
    vi.useFakeTimers();
    const mock = stubOverview();
    const store = createOverviewStore();

    // Events before the dashboard is mounted fetch nothing.
    store.scheduleRefresh();
    await vi.advanceTimersByTimeAsync(1_000);
    expect(mock).not.toHaveBeenCalled();

    store.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(mock).toHaveBeenCalledTimes(1);

    // A burst of events collapses into one round trip.
    store.scheduleRefresh();
    store.scheduleRefresh();
    store.scheduleRefresh();
    await vi.advanceTimersByTimeAsync(500);
    expect(mock).toHaveBeenCalledTimes(2);
    store.stop();
  });

  it('surfaces a failure as an inline error and keeps the last snapshot', async () => {
    stubOverview();
    const store = createOverviewStore();
    await store.refresh();
    expect(store.state.agents).toHaveLength(1);

    stubOverview({ ok: false, error: 'overview blew up' }, 500);
    await store.refresh();
    expect(store.state.error).toContain('overview blew up');
    expect(store.state.agents).toHaveLength(1);

    stubOverview();
    await store.refresh();
    expect(store.state.error).toBeNull();
  });

  it('renders the taskd-down shape without an error', async () => {
    stubOverview({ ...body, tasks: { available: false, boards: [] } });
    const store = createOverviewStore();
    await store.refresh();
    expect(store.state.tasks).toEqual({ available: false, boards: [] });
    expect(store.state.error).toBeNull();
    expect(store.state.loaded).toBe(true);
  });
});
