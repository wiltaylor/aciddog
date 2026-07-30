import { afterEach, describe, expect, it, vi } from 'vitest';

import type {
  OverviewAgent,
  OverviewBoard,
  OverviewResources,
  OverviewSnapshot,
  SubmanAccount,
} from '../api/types';
import {
  agentCountDetail,
  agentCountLabel,
  agentCountsBySubscription,
  agentHint,
  agentStateCounts,
  createOverviewStore,
  formatBytes,
  formatCores,
  resourceBars,
  resourceHints,
  resourceScopeBadge,
  resourceTone,
  scopeLabel,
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

const noResources: OverviewResources = { cpu: null, memory: null, disks: [], unavailable: [] };

const resources = (overrides: Partial<OverviewResources> = {}): OverviewResources => ({
  ...noResources,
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
  agentsAvailable: true,
  agentsUnavailable: null,
  tasks: { available: true, boards: [] },
  resources: noResources,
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

describe('agentHint', () => {
  it('says nothing while the runner is answering', () => {
    expect(agentHint(snapshot())).toBeNull();
  });

  it("uses the bridge's own reason so the card can say what is wrong", () => {
    expect(
      agentHint(
        snapshot({
          agentsAvailable: false,
          agentsUnavailable: "'aciddog-run' is not installed",
        }),
      ),
    ).toBe("'aciddog-run' is not installed");
  });

  it('falls back to a generic line when unavailability came with no reason', () => {
    expect(agentHint(snapshot({ agentsAvailable: false }))).toBe(
      'Live agent sessions are unavailable.',
    );
  });
});

const account = (over: Partial<SubmanAccount> = {}): SubmanAccount => ({
  provider: 'claude',
  name: 'work',
  active: false,
  label: null,
  plan: null,
  models: [],
  harnesses: ['claude', 'pi', 'omp'],
  created_at: '',
  last_used_at: '',
  ...over,
});

describe('agentCountsBySubscription', () => {
  const alt = account({ name: 'alt', active: true });
  const work = account({ name: 'work' });
  const copilot = account({ provider: 'copilot', name: 'main', harnesses: ['copilot'] });
  const accounts = [alt, work, copilot];

  it('counts sessions launched with an explicit ref against that account', () => {
    const counts = agentCountsBySubscription(
      [
        agent({ pid: 1, subscription: 'claude/work' }),
        agent({ pid: 2, subscription: 'claude/work' }),
        agent({ pid: 3, harness: 'pi', subscription: 'claude/alt' }),
      ],
      accounts,
    );
    expect(counts.byKey.get('claude/work')).toEqual({ explicit: 2, activeLogin: 0, total: 2 });
    expect(counts.byKey.get('claude/alt')).toEqual({ explicit: 1, activeLogin: 0, total: 1 });
    expect(counts.unattributable).toBe(0);
  });

  // The D3 rule: no ref = whatever credentials the harness's files hold right
  // now, which is the provider's active account — kept as its own sub-count
  // because that is a rule, not an observation.
  it('attributes ref-less sessions to the active account of the harness provider', () => {
    const counts = agentCountsBySubscription(
      [
        agent({ pid: 1, subscription: null }),
        // An older bridge omits the field entirely.
        agent({ pid: 2 }),
        agent({ pid: 3, subscription: 'claude/alt' }),
      ],
      accounts,
    );
    expect(counts.byKey.get('claude/alt')).toEqual({ explicit: 1, activeLogin: 2, total: 3 });
    expect(counts.unattributable).toBe(0);
  });

  it('cannot attribute a ref-less pi/omp session to any account', () => {
    const counts = agentCountsBySubscription(
      [agent({ pid: 1, harness: 'pi' }), agent({ pid: 2, harness: 'omp', subscription: '' })],
      accounts,
    );
    expect(counts.byKey.size).toBe(0);
    expect(counts.unattributable).toBe(2);
  });

  it('cannot attribute a ref-less session whose provider has no active account', () => {
    const counts = agentCountsBySubscription(
      [agent({ pid: 1, harness: 'copilot' })],
      // copilot/main is stored but parked.
      accounts,
    );
    expect(counts.byKey.size).toBe(0);
    expect(counts.unattributable).toBe(1);
  });

  // A session started by a pre-fix aciddog-run reports the bare name on the
  // copilot global-switch path, and survives a bridge hot-swap.
  it('qualifies a bare ref before keying on provider/name', () => {
    const counts = agentCountsBySubscription(
      [agent({ pid: 1, harness: 'copilot', subscription: 'main' })],
      accounts,
    );
    expect(counts.byKey.get('copilot/main')).toEqual({ explicit: 1, activeLogin: 0, total: 1 });
    expect(counts.unattributable).toBe(0);
  });

  it('counts a ref no stored account answers as unattributable, not as a phantom row', () => {
    const counts = agentCountsBySubscription(
      [
        agent({ pid: 1, subscription: 'claude/removed' }),
        // Bare and ambiguous: two claude accounts, neither named 'either'.
        agent({ pid: 2, harness: 'pi', subscription: 'either' }),
      ],
      accounts,
    );
    expect(counts.byKey.size).toBe(0);
    expect(counts.unattributable).toBe(2);
  });

  it('counts every session kind — pinned, mail worker, chat and ticket alike', () => {
    const counts = agentCountsBySubscription(
      [
        agent({ pid: 1, subscription: 'claude/work', pinned: true }),
        agent({ pid: 2, subscription: 'claude/work', mail_worker: true }),
        agent({ pid: 3, subscription: 'claude/work', chat: true }),
      ],
      accounts,
    );
    expect(counts.byKey.get('claude/work')?.total).toBe(3);
  });

  it('has nothing to say when nothing is running', () => {
    const counts = agentCountsBySubscription([], accounts);
    expect(counts.byKey.size).toBe(0);
    expect(counts.unattributable).toBe(0);
  });
});

describe('agent count badge text', () => {
  it('is singular for one session', () => {
    expect(agentCountLabel({ explicit: 1, activeLogin: 0, total: 1 })).toBe('1 agent');
    expect(agentCountLabel({ explicit: 1, activeLogin: 1, total: 2 })).toBe('2 agents');
  });

  it('spells out the split so an attributed session is never read as a pinned one', () => {
    expect(agentCountDetail({ explicit: 2, activeLogin: 1, total: 3 })).toBe(
      '2 launched on this account · 1 on the active login',
    );
    expect(agentCountDetail({ explicit: 0, activeLogin: 3, total: 3 })).toBe(
      '3 on the active login',
    );
    expect(agentCountDetail({ explicit: 2, activeLogin: 0, total: 2 })).toBe(
      '2 launched on this account',
    );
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

// --- machine resources -------------------------------------------------------

describe('formatBytes', () => {
  it('uses binary units, because every figure behind the card is a power of two', () => {
    // Labelling these "GB" would misstate the numbers by 7 %: the disk figures
    // come from statvfs and the memory ones from /proc/meminfo, whose "kB" is
    // really a KiB.
    expect(formatBytes(0)).toBe('0 B');
    expect(formatBytes(512)).toBe('512 B');
    expect(formatBytes(1536)).toBe('1.5 KiB');
    // This machine's MemTotal, 195421624 kB.
    expect(formatBytes(195_421_624 * 1024)).toBe('186.4 GiB');
    // …and its filesystem, statvfs blocks=975676877 frsize=4096.
    expect(formatBytes(975_676_877 * 4096)).toBe('3.6 TiB');
  });

  it('drops a trailing .0 so a label does not gain a digit as the value moves', () => {
    expect(formatBytes(1024)).toBe('1 KiB');
    expect(formatBytes(110 * 1024 ** 3)).toBe('110 GiB');
    expect(formatBytes(1024 ** 4)).toBe('1 TiB');
  });

  it('renders a dash rather than a nonsense size', () => {
    expect(formatBytes(-1)).toBe('—');
    expect(formatBytes(Number.NaN)).toBe('—');
  });
});

describe('formatCores', () => {
  it('keeps a fractional cgroup quota fractional', () => {
    // `cpu.max = 150000 100000` is a legal 1.5-CPU quota, so this cannot just
    // be an integer with an `s`.
    expect(formatCores(1.5)).toBe('1.5 cores');
    expect(formatCores(32)).toBe('32 cores');
    expect(formatCores(1)).toBe('1 core');
  });

  it('is a dash when there is no usable core count', () => {
    expect(formatCores(0)).toBe('—');
    expect(formatCores(Number.NaN)).toBe('—');
  });
});

describe('resourceTone', () => {
  it('matches the subscription usage thresholds', () => {
    // A full disk and a spent quota read the same way on the same screen.
    expect(resourceTone(0)).toBe('accent');
    expect(resourceTone(69.9)).toBe('accent');
    expect(resourceTone(70)).toBe('warning');
    expect(resourceTone(89.9)).toBe('warning');
    expect(resourceTone(90)).toBe('danger');
  });
});

describe('scopeLabel', () => {
  // The whole point of publishing the scope: the two bases differ by ~3x on a
  // machine with no cgroup limits, so the card has to say which one it used.
  it('names the basis the percentage was measured against', () => {
    expect(scopeLabel('host')).toBe('host');
    expect(scopeLabel('container')).toBe('container limit');
  });
});

describe('resourceBars', () => {
  const cpu = { used_pct: 42.4, cores: 32, scope: 'host' as const };
  const memory = {
    // This machine: MemTotal - MemAvailable over MemTotal, the host's own view.
    used_bytes: 22_009_204 * 1024,
    total_bytes: 195_421_624 * 1024,
    used_pct: 11.3,
    scope: 'host' as const,
  };
  const disk = (label: string, used_pct: number, mount = label) => ({
    label,
    mount,
    fstype: 'btrfs',
    used_bytes: 399_371_072 * 4096,
    total_bytes: 975_676_877 * 4096,
    used_pct,
  });

  it('orders CPU, memory then one bar per filesystem, each stating its basis', () => {
    const bars = resourceBars(
      snapshot({ resources: resources({ cpu, memory, disks: [disk('/home/overseer', 40.9)] }) }),
    );
    expect(bars).toEqual([
      { key: 'cpu', label: 'CPU', detail: '32 cores · host', pct: 42.4, tone: 'accent' },
      {
        key: 'memory',
        label: 'Memory',
        detail: '21 GiB of 186.4 GiB · host',
        pct: 11.3,
        tone: 'accent',
      },
      {
        key: 'disk:/home/overseer',
        label: '/home/overseer',
        detail: '1.5 TiB of 3.6 TiB · btrfs',
        pct: 40.9,
        tone: 'accent',
      },
    ]);
  });

  it('says "container limit" when the figures came from a cgroup', () => {
    const bars = resourceBars(
      snapshot({
        resources: resources({
          cpu: { used_pct: 95, cores: 1.5, scope: 'container' },
          memory: {
            used_bytes: 2 * 1024 ** 3,
            total_bytes: 8 * 1024 ** 3,
            used_pct: 25,
            scope: 'container',
          },
        }),
      }),
    );
    expect(bars.map((b) => b.detail)).toEqual([
      '1.5 cores · container limit',
      '2 GiB of 8 GiB · container limit',
    ]);
    expect(bars[0].tone).toBe('danger');
  });

  // A bar at 0 % would claim the machine is idle, and there is a real
  // difference between "idle" and "no predecessor sample to take a delta
  // against".
  it('omits a metric the bridge could not measure rather than drawing it at 0 %', () => {
    expect(resourceBars(snapshot())).toEqual([]);
    const bars = resourceBars(snapshot({ resources: resources({ memory }) }));
    expect(bars.map((b) => b.key)).toEqual(['memory']);
  });

  it('keys disk bars by mount, so a relabelled row does not remount every bar', () => {
    // Label and mount are separate on the wire: the label is a choice among the
    // mounts that collapsed into the row, the mount is the fact.
    const bars = resourceBars(
      snapshot({ resources: resources({ disks: [disk('/home/overseer', 41, '/')] }) }),
    );
    expect(bars[0]).toMatchObject({ key: 'disk:/', label: '/home/overseer' });
  });

  it('tones a nearly full filesystem as danger, and keeps every row distinct', () => {
    const bars = resourceBars(
      snapshot({
        resources: resources({ disks: [disk('/', 5), disk('/mnt/full', 96)] }),
      }),
    );
    expect(bars.map((b) => b.tone)).toEqual(['accent', 'danger']);
    expect(new Set(bars.map((b) => b.key)).size).toBe(2);
  });

  it('clamps a percentage outside 0-100 whatever the bridge sent', () => {
    const bars = resourceBars(
      snapshot({
        resources: resources({
          cpu: { ...cpu, used_pct: 140 },
          memory: { ...memory, used_pct: -3 },
          disks: [disk('/', Number.NaN)],
        }),
      }),
    );
    expect(bars.map((b) => b.pct)).toEqual([100, 0, 0]);
  });
});

describe('resourceScopeBadge', () => {
  const host = { used_pct: 10, cores: 32, scope: 'host' as const };
  const mem = (scope: 'host' | 'container') => ({
    used_bytes: 1,
    total_bytes: 2,
    used_pct: 50,
    scope,
  });

  it('badges the shared basis when CPU and memory agree', () => {
    expect(
      resourceScopeBadge(snapshot({ resources: resources({ cpu: host, memory: mem('host') }) })),
    ).toBe('host');
  });

  // One metric limited and the other not is a real configuration (`cpu.max`
  // set, `memory.max` unset). A single badge would then lie about one of them,
  // so only the per-bar details may speak.
  it('has no badge when the two metrics disagree about their basis', () => {
    expect(
      resourceScopeBadge(
        snapshot({
          resources: resources({
            cpu: { ...host, scope: 'container' },
            memory: mem('host'),
          }),
        }),
      ),
    ).toBeNull();
  });

  it('follows whichever metric is present on its own', () => {
    expect(resourceScopeBadge(snapshot({ resources: resources({ cpu: host }) }))).toBe('host');
    expect(
      resourceScopeBadge(snapshot({ resources: resources({ memory: mem('container') }) })),
    ).toBe('container limit');
    expect(resourceScopeBadge(snapshot())).toBeNull();
  });
});

describe('resourceHints', () => {
  it('uses the bridge reasons verbatim, one per metric it could not read', () => {
    const hints = resourceHints(
      snapshot({
        resources: resources({
          unavailable: [
            'CPU: no sample to compare against yet',
            'Disk: /proc/self/mountinfo is unreadable',
          ],
        }),
      }),
    );
    expect(hints).toEqual([
      'CPU: no sample to compare against yet',
      'Disk: /proc/self/mountinfo is unreadable',
    ]);
  });

  // A bridge too old to send the block at all, and a snapshot that has not
  // landed yet, both report no reasons — but the card still owes the user a
  // line saying why there are no bars.
  it('falls back to a generic line per absent metric when no reason was sent', () => {
    expect(resourceHints(snapshot())).toEqual([
      'CPU: unavailable',
      'Memory: unavailable',
      'Disk: unavailable',
    ]);
  });

  it('is empty when every metric reported a number', () => {
    expect(
      resourceHints(
        snapshot({
          resources: resources({
            cpu: { used_pct: 1, cores: 32, scope: 'host' },
            memory: { used_bytes: 1, total_bytes: 2, used_pct: 50, scope: 'host' },
            disks: [
              {
                label: '/',
                mount: '/',
                fstype: 'ext4',
                used_bytes: 1,
                total_bytes: 2,
                used_pct: 50,
              },
            ],
          }),
        }),
      ),
    ).toEqual([]);
  });
});

// --- the store ---------------------------------------------------------------

const body: OverviewSnapshot = {
  workspaces: [{ id: 'ws-1', name: 'One' }],
  agents: { available: true, sessions: [agent()], unavailable: null },
  tasks: { available: true, boards: [board({ active: 1 })] },
  resources: {
    cpu: { used_pct: 12.5, cores: 32, scope: 'host' },
    memory: { used_bytes: 1024 ** 3, total_bytes: 8 * 1024 ** 3, used_pct: 12.5, scope: 'host' },
    disks: [
      {
        label: '/home/overseer',
        mount: '/home/overseer',
        fstype: 'btrfs',
        used_bytes: 1024 ** 3,
        total_bytes: 4 * 1024 ** 3,
        used_pct: 25,
      },
    ],
    unavailable: [],
  },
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

    // A second start takes a reference and nothing more — no extra fetch, no
    // duplicate interval.
    store.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(mock).toHaveBeenCalledTimes(1);

    await vi.advanceTimersByTimeAsync(30_000);
    expect(mock).toHaveBeenCalledTimes(2);

    // Stopped by both consumers: the shell-out must not keep running for a
    // user in a workspace.
    store.stop();
    store.stop();
    await vi.advanceTimersByTimeAsync(90_000);
    expect(mock).toHaveBeenCalledTimes(2);
  });

  // The Dashboard and Settings → Subscriptions are mounted at the same time
  // (App.tsx keeps both scopes mounted, Settings is a layer over them), so
  // closing Settings must not stop the Dashboard's polling.
  it('keeps polling while a second consumer is still mounted', async () => {
    vi.useFakeTimers();
    const mock = stubOverview();
    const store = createOverviewStore();

    store.start(); // Dashboard
    store.start(); // Settings → Subscriptions
    await vi.advanceTimersByTimeAsync(0);
    expect(mock).toHaveBeenCalledTimes(1);

    store.stop(); // Settings closed
    await vi.advanceTimersByTimeAsync(30_000);
    expect(mock).toHaveBeenCalledTimes(2);
    // Event-driven refreshes keep working too.
    store.scheduleRefresh();
    await vi.advanceTimersByTimeAsync(500);
    expect(mock).toHaveBeenCalledTimes(3);

    store.stop(); // Dashboard unmounted: nothing left to feed.
    await vi.advanceTimersByTimeAsync(90_000);
    expect(mock).toHaveBeenCalledTimes(3);

    // An unbalanced extra stop must not leave the count negative, or the next
    // start() would take two mounts to begin polling.
    store.stop();
    store.start();
    await vi.advanceTimersByTimeAsync(0);
    expect(mock).toHaveBeenCalledTimes(4);
    store.stop();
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

  it('loads the resources block and keeps its derivations working', async () => {
    stubOverview();
    const store = createOverviewStore();
    await store.refresh();
    expect(resourceBars(store.state).map((b) => [b.key, b.detail, b.pct])).toEqual([
      ['cpu', '32 cores · host', 12.5],
      ['memory', '1 GiB of 8 GiB · host', 12.5],
      ['disk:/home/overseer', '1 GiB of 4 GiB · btrfs', 25],
    ]);
    expect(resourceHints(store.state)).toEqual([]);
  });

  it('treats a payload with no resources block as unavailable, not an error', async () => {
    // An older bridge, or one whose /proc reads all failed. Spelled out rather
    // than destructured: an unused rest sibling is a lint error here.
    stubOverview({ workspaces: body.workspaces, agents: body.agents, tasks: body.tasks });
    const store = createOverviewStore();
    await store.refresh();
    expect(store.state.resources).toEqual({
      cpu: null,
      memory: null,
      disks: [],
      unavailable: [],
    });
    expect(store.state.error).toBeNull();
    expect(store.state.loaded).toBe(true);
  });

  it('flattens the agents block and keeps the other cards when the runner is down', async () => {
    // The runner half of the same contract: the bridge answers 200 with the
    // reason, so the tasks and resource cards must be untouched by it.
    stubOverview({
      ...body,
      agents: { available: false, sessions: [], unavailable: "'aciddog-run' is not installed" },
    });
    const store = createOverviewStore();
    await store.refresh();
    expect(store.state.agentsAvailable).toBe(false);
    expect(agentHint(store.state)).toBe("'aciddog-run' is not installed");
    expect(store.state.agents).toEqual([]);
    expect(store.state.error).toBeNull();
    expect(store.state.tasks.available).toBe(true);
    expect(resourceBars(store.state).map((b) => b.key)).toEqual([
      'cpu',
      'memory',
      'disk:/home/overseer',
    ]);
  });

  it('keeps the resource cards working when taskd is down', async () => {
    // The whole point of the 200-with-{available:false} contract: killing the
    // daemon must not take the resource gauges with it.
    stubOverview({ ...body, tasks: { available: false, boards: [] } });
    const store = createOverviewStore();
    await store.refresh();
    expect(store.state.tasks.available).toBe(false);
    expect(resourceBars(store.state).map((b) => b.key)).toEqual([
      'cpu',
      'memory',
      'disk:/home/overseer',
    ]);
    expect(resourceHints(store.state)).toEqual([]);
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
