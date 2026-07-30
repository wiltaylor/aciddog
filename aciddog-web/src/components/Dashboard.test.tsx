import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type {
  OverviewAgent,
  OverviewBoard,
  OverviewResources,
  SubmanUsageReport,
} from '../api/types';
import type { OverviewState } from '../state/overview';

// The dashboard reads two module singletons. Stub them so the test renders a
// fixed snapshot instead of dragging the bridge fetches in. vi.mock factories
// are hoisted above the file, so the shared fixtures must be too.
const { state, start, stop, usage } = vi.hoisted(() => ({
  state: {
    loaded: true,
    error: null,
    workspaces: [],
    agents: [],
    agentsAvailable: true,
    agentsUnavailable: null,
    tasks: { available: true, boards: [] },
    resources: { cpu: null, memory: null, disks: [], unavailable: [] },
  } as OverviewState,
  start: vi.fn(),
  stop: vi.fn(),
  usage: { reports: [] as SubmanUsageReport[], available: true },
}));

vi.mock('../state/overview', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../state/overview')>();
  return { ...actual, overviewStore: { state, start, stop } };
});
vi.mock('../state/subman', () => ({
  startUsagePolling: vi.fn(),
  usageAvailable: () => usage.available,
  usageReports: () => usage.reports,
}));

import Dashboard from './Dashboard';

let dispose: (() => void) | undefined;

const agent = (overrides: Partial<OverviewAgent> = {}): OverviewAgent => ({
  workspace_id: 'ws-1',
  pid: 1,
  harness: 'claude',
  agent_name: null,
  state: 'working',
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

// Every metric unavailable with no reason: the shape an old bridge (or a
// snapshot that has not landed) produces.
const noResources: OverviewResources = { cpu: null, memory: null, disks: [], unavailable: [] };

function mount(snapshot: Partial<OverviewState> = {}) {
  Object.assign(state, {
    loaded: true,
    error: null,
    workspaces: [{ id: 'ws-1', name: 'One' }],
    agents: [],
    agentsAvailable: true,
    agentsUnavailable: null,
    tasks: { available: true, boards: [] },
    resources: noResources,
    ...snapshot,
  });
  const host = document.createElement('div');
  document.body.append(host);
  const onOpenAgents = vi.fn();
  const onOpenBoard = vi.fn();
  const onOpenSubscriptions = vi.fn();
  dispose = render(
    () => (
      <Dashboard
        onOpenAgents={onOpenAgents}
        onOpenBoard={onOpenBoard}
        onOpenSubscriptions={onOpenSubscriptions}
      />
    ),
    host,
  );
  return { host, onOpenAgents, onOpenBoard, onOpenSubscriptions };
}

const cardByTitle = (host: HTMLElement, title: string) =>
  [...host.querySelectorAll<HTMLElement>('.fcard')].find((c) =>
    c.querySelector('.fcard-title')?.textContent?.includes(title),
  )!;

const statValue = (host: HTMLElement, title: string) =>
  cardByTitle(host, title).querySelector('.fstat-value')?.textContent?.trim();

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
  usage.reports = [];
  usage.available = true;
  vi.clearAllMocks();
});

describe('Dashboard lifecycle', () => {
  it('starts polling on mount and stops on cleanup', () => {
    mount();
    expect(start).toHaveBeenCalledTimes(1);
    expect(stop).not.toHaveBeenCalled();
    dispose?.();
    dispose = undefined;
    expect(stop).toHaveBeenCalledTimes(1);
  });
});

describe('Dashboard agents card', () => {
  it('headlines the running session count and one row per workspace', () => {
    const { host } = mount({
      workspaces: [
        { id: 'ws-1', name: 'One' },
        { id: 'ws-2', name: 'Two' },
      ],
      agents: [
        agent({ pid: 1 }),
        agent({ pid: 2, workspace_id: 'ws-2', state: 'idle' }),
        agent({ pid: 3, workspace_id: null, cwd: '/tmp' }),
      ],
    });
    expect(statValue(host, 'Agents')).toBe('3');
    const rows = [...cardByTitle(host, 'Agents').querySelectorAll('.dashboard-row-name')].map(
      (n) => n.textContent,
    );
    expect(rows).toEqual(['One', 'Two', 'outside a workspace']);
  });

  it('opens the workspace agents page when a row is clicked', () => {
    const { host, onOpenAgents } = mount({ agents: [agent()] });
    cardByTitle(host, 'Agents').querySelector<HTMLElement>('.dashboard-row.is-link')!.click();
    expect(onOpenAgents).toHaveBeenCalledWith('ws-1');
  });

  it('does not link the outside-a-workspace row', () => {
    const { host } = mount({ agents: [agent({ workspace_id: null, cwd: '/tmp' })] });
    const rows = cardByTitle(host, 'Agents').querySelectorAll('.dashboard-row');
    expect(rows).toHaveLength(1);
    expect(rows[0].classList.contains('is-link')).toBe(false);
  });

  it('says so when nothing is running', () => {
    const { host } = mount();
    expect(cardByTitle(host, 'Agents').textContent).toContain('No agent sessions are running');
  });

  // "we could not ask aciddog-run" is a different claim from "nothing is
  // running", and the card used to render the first as the second.
  it("shows the bridge's reason instead of a zero when the runner is unavailable", () => {
    const { host } = mount({
      agents: [],
      agentsAvailable: false,
      agentsUnavailable: "'aciddog-run' is not installed",
    });
    const card = cardByTitle(host, 'Agents');
    expect(statValue(host, 'Agents')).toBe('—');
    expect(card.textContent).toContain("'aciddog-run' is not installed");
    expect(card.textContent).not.toContain('No agent sessions are running');
    // The cards next to it are untouched — this is the whole contract.
    expect(cardByTitle(host, 'Tasks').textContent).not.toContain('aciddog-run');
  });
});

describe('Dashboard tasks card', () => {
  it('headlines active cards and shows the four buckets plus done', () => {
    const { host } = mount({
      tasks: {
        available: true,
        boards: [board({ active: 4, done: 7, blocked: 1, queued: 1, working: 1, waiting: 1 })],
      },
    });
    expect(statValue(host, 'Tasks')).toBe('4');
    const text = cardByTitle(host, 'Tasks').textContent ?? '';
    expect(text).toContain('blocked · 1');
    expect(text).toContain('queued · 1');
    expect(text).toContain('working · 1');
    expect(text).toContain('waiting · 1');
    expect(text).toContain('7 done');
  });

  it('opens a workspace board, and a sub-line opens that exact board', () => {
    const { host, onOpenBoard } = mount({
      tasks: {
        available: true,
        boards: [board({ active: 1 }), board({ id: 'b-review', name: 'Review', active: 2 })],
      },
    });
    const card = cardByTitle(host, 'Tasks');
    card.querySelector<HTMLElement>('.dashboard-row.is-link')!.click();
    expect(onOpenBoard).toHaveBeenCalledWith('ws-1');

    const subrows = card.querySelectorAll<HTMLElement>('.dashboard-subrow');
    expect([...subrows].map((r) => r.textContent)).toEqual([
      expect.stringContaining('Main'),
      expect.stringContaining('Review'),
    ]);
    subrows[1].click();
    expect(onOpenBoard).toHaveBeenCalledWith('ws-1', 'b-review');
  });

  it('shows no sub-lines for a workspace with a single board', () => {
    const { host } = mount({ tasks: { available: true, boards: [board({ active: 1 })] } });
    expect(cardByTitle(host, 'Tasks').querySelectorAll('.dashboard-subrow')).toHaveLength(0);
  });

  it('shows the offline hint instead of counts when taskd is down', () => {
    const { host } = mount({ tasks: { available: false, boards: [] } });
    const card = cardByTitle(host, 'Tasks');
    expect(card.textContent).toContain('aciddog-task daemon is not running');
    expect(card.textContent).not.toContain('blocked ·');
    // Never an error banner for a missing daemon.
    expect(card.querySelector('.dashboard-card-error')).toBeNull();
  });
});

describe('Dashboard resources card', () => {
  const full: OverviewResources = {
    cpu: { used_pct: 23.4, cores: 32, scope: 'host' },
    memory: {
      // This machine: MemTotal - MemAvailable over MemTotal.
      used_bytes: (195_421_624 - 173_412_420) * 1024,
      total_bytes: 195_421_624 * 1024,
      used_pct: 11.3,
      scope: 'host',
    },
    disks: [
      {
        label: '/home/overseer',
        mount: '/home/overseer',
        fstype: 'btrfs',
        used_bytes: 399_371_072 * 4096,
        total_bytes: 975_676_877 * 4096,
        used_pct: 40.9,
      },
    ],
    unavailable: [],
  };

  const barRows = (host: HTMLElement) => [
    ...cardByTitle(host, 'Resources').querySelectorAll<HTMLElement>('.dashboard-resource'),
  ];

  it('draws one bar per metric, with the absolute figures under each', () => {
    const { host } = mount({ resources: full });
    const rows = barRows(host);
    // CPU, memory, one filesystem.
    expect(rows.map((r) => r.dataset.resource)).toEqual(['cpu', 'memory', 'disk:/home/overseer']);
    // A percentage alone does not say how much room is left in bytes.
    expect(rows[0].textContent).toContain('32 cores · host');
    expect(rows[1].textContent).toContain('21 GiB of 186.4 GiB · host');
    expect(rows[2].textContent).toContain('1.5 TiB of 3.6 TiB · btrfs');
    expect(rows[2].textContent).toContain('41 %');
    // Nothing was unavailable, so there is no hint line.
    expect(cardByTitle(host, 'Resources').querySelectorAll('p.dashboard-muted')).toHaveLength(0);
  });

  it('badges the basis on the card when both metrics agree', () => {
    // The host and cgroup views of one machine differ by ~3x, so a percentage
    // with no stated basis reads plausible and wrong.
    const { host } = mount({ resources: full });
    expect(cardByTitle(host, 'Resources').querySelector('.fbadge')?.textContent).toBe('host');
  });

  it('labels a cgroup-limited reading as the container limit', () => {
    const { host } = mount({
      resources: {
        ...full,
        cpu: { used_pct: 50, cores: 1.5, scope: 'container' },
        memory: {
          used_bytes: 2 * 1024 ** 3,
          total_bytes: 8 * 1024 ** 3,
          used_pct: 25,
          scope: 'container',
        },
      },
    });
    const rows = barRows(host);
    // A fractional quota (`cpu.max = 150000 100000`) stays fractional.
    expect(rows[0].textContent).toContain('1.5 cores · container limit');
    expect(rows[1].textContent).toContain('2 GiB of 8 GiB · container limit');
    expect(cardByTitle(host, 'Resources').querySelector('.fbadge')?.textContent).toBe(
      'container limit',
    );
  });

  it('drops the card badge when the two metrics disagree about their basis', () => {
    // `cpu.max` set and `memory.max` unset is a real configuration; one badge
    // would then lie about one of the two.
    const { host } = mount({
      resources: { ...full, cpu: { used_pct: 50, cores: 1.5, scope: 'container' } },
    });
    expect(cardByTitle(host, 'Resources').querySelector('.fbadge')).toBeNull();
    // The per-bar details still say it, one metric at a time.
    expect(barRows(host)[0].textContent).toContain('container limit');
    expect(barRows(host)[1].textContent).toContain('host');
  });

  it('renders one bar per filesystem, not one per mount', () => {
    // The bridge collapses `/`, `/home/overseer` and `/var/lib/docker` — one
    // filesystem here — into a single row before it reaches the card. Three
    // bars would triple-count the same 1.5 TiB.
    const { host } = mount({ resources: full });
    expect(barRows(host).filter((r) => r.dataset.resource?.startsWith('disk:'))).toHaveLength(1);
  });

  it('tones a nearly-full filesystem as danger', () => {
    const { host } = mount({
      resources: { ...full, disks: [{ ...full.disks[0], used_pct: 95 }] },
    });
    expect(
      cardByTitle(host, 'Resources').querySelectorAll('.fprogress-fill.tone-danger'),
    ).toHaveLength(1);
  });

  // The contract this card is held to: an unreadable /proc costs one gauge,
  // never the route and never the cards beside it.
  it('replaces each unavailable metric with the bridge reason and keeps the rest', () => {
    const { host } = mount({
      resources: {
        ...full,
        cpu: null,
        disks: [],
        unavailable: [
          'CPU: no sample to compare against yet',
          'Disk: /proc/self/mountinfo is unreadable',
        ],
      },
    });
    const card = cardByTitle(host, 'Resources');
    // Memory read cleanly, so its bar is the only one left.
    expect(barRows(host).map((r) => r.dataset.resource)).toEqual(['memory']);
    const hints = [...card.querySelectorAll('p.dashboard-muted')].map((p) => p.textContent);
    expect(hints).toEqual([
      'CPU: no sample to compare against yet',
      'Disk: /proc/self/mountinfo is unreadable',
    ]);
    // A missing reading is not an error, and never a page banner.
    expect(card.querySelector('.dashboard-card-error')).toBeNull();
    expect(host.querySelector('.main-error')).toBeNull();
  });

  it('falls back to a generic line per metric when the bridge sends no reasons', () => {
    // An old bridge with no resources block at all, and a snapshot that has not
    // landed yet, both look like this.
    const { host } = mount({ resources: noResources });
    const card = cardByTitle(host, 'Resources');
    expect(barRows(host)).toHaveLength(0);
    expect([...card.querySelectorAll('p.dashboard-muted')].map((p) => p.textContent)).toEqual([
      'CPU: unavailable',
      'Memory: unavailable',
      'Disk: unavailable',
    ]);
    expect(card.querySelector('.dashboard-card-error')).toBeNull();
  });

  it('keeps its gauges when taskd is down', () => {
    // The whole point of the 200-with-{available:false} contract: killing the
    // daemon must not take the resource bars with it.
    const { host } = mount({ resources: full, tasks: { available: false, boards: [] } });
    expect(cardByTitle(host, 'Tasks').textContent).toContain('aciddog-task daemon is not running');
    expect(barRows(host)).toHaveLength(3);
    expect(barRows(host)[0].textContent).toContain('23 %');
  });
});

describe('Dashboard degraded states', () => {
  it('renders the overview error inside the cards it feeds, not as a banner', () => {
    const { host } = mount({ error: 'overview blew up' });
    expect(cardByTitle(host, 'Agents').querySelector('.dashboard-card-error')?.textContent).toBe(
      'overview blew up',
    );
    expect(cardByTitle(host, 'Tasks').querySelector('.dashboard-card-error')?.textContent).toBe(
      'overview blew up',
    );
    expect(host.querySelector('.main-error')).toBeNull();
  });

  // A zero here would read as "nothing is running", which is a different
  // claim from "we do not know yet".
  it('shows a placeholder instead of a zero before the first snapshot lands', () => {
    const { host } = mount({ loaded: false, workspaces: [], agents: [] });
    expect(statValue(host, 'Agents')).toBe('—');
    expect(statValue(host, 'Tasks')).toBe('—');
    // Not the create-a-workspace prompt either — we have not heard back yet.
    expect(host.querySelector('.empty')).toBeNull();
  });

  it('prompts to create a workspace when there are none', () => {
    const { host } = mount({ workspaces: [] });
    expect(host.querySelector('.empty')?.textContent).toContain('No workspaces yet');
    expect(host.querySelector('.dashboard-grid')).toBeNull();
  });
});

describe('Dashboard subscription usage', () => {
  const report = (overrides: Partial<SubmanUsageReport> = {}): SubmanUsageReport => ({
    provider: 'claude',
    name: 'work',
    active: true,
    ok: true,
    plan: 'max',
    windows: [
      { label: '5h', used_pct: 42.4, resets_at: null },
      { label: 'week', used_pct: 91, resets_at: null },
    ],
    error: null,
    fetched_at: 'x',
    ...overrides,
  });

  it('renders one card per report with a bar per window', () => {
    usage.reports = [report()];
    const { host } = mount();
    const card = cardByTitle(host, 'claude/work');
    const bars = card.querySelectorAll('.fprogress');
    expect(bars).toHaveLength(2);
    expect(card.textContent).toContain('max');
    expect(card.textContent).toContain('42 %');
    // ≥90 % is danger, below 70 % is the plain accent tone.
    expect(card.querySelectorAll('.fprogress-fill.tone-danger')).toHaveLength(1);
  });

  it('marks a warning window between 70 % and 90 %', () => {
    usage.reports = [report({ windows: [{ label: '5h', used_pct: 75, resets_at: null }] })];
    const { host } = mount();
    expect(
      cardByTitle(host, 'claude/work').querySelectorAll('.fprogress-fill.tone-warning'),
    ).toHaveLength(1);
  });

  it('shows the error in place of the bars when the report failed', () => {
    usage.reports = [report({ ok: false, error: 'token expired' })];
    const { host } = mount();
    const card = cardByTitle(host, 'claude/work');
    expect(card.querySelector('.dashboard-card-error')?.textContent).toBe('token expired');
    expect(card.querySelectorAll('.fprogress')).toHaveLength(0);
  });

  it('badges a non-active account and still shows its bars', () => {
    usage.reports = [report({ active: false })];
    const { host } = mount();
    const card = cardByTitle(host, 'claude/work');
    expect(card.textContent).toContain('inactive');
    expect(card.querySelectorAll('.fprogress').length).toBeGreaterThan(0);
  });

  it('opens Settings → Subscriptions when a usage card is clicked', () => {
    usage.reports = [report()];
    const { host, onOpenSubscriptions } = mount();
    cardByTitle(host, 'claude/work').querySelector<HTMLElement>('.dashboard-usage')!.click();
    expect(onOpenSubscriptions).toHaveBeenCalled();
  });

  it('hides the whole group when subman is absent or has no reports', () => {
    usage.available = false;
    usage.reports = [report()];
    const { host } = mount();
    expect(host.querySelectorAll('.dashboard-usage')).toHaveLength(0);
  });
});
