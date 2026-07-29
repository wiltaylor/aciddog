import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { OverviewAgent, OverviewBoard, SubmanUsageReport } from '../api/types';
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
    tasks: { available: true, boards: [] },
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

function mount(snapshot: Partial<OverviewState> = {}) {
  Object.assign(state, {
    loaded: true,
    error: null,
    workspaces: [{ id: 'ws-1', name: 'One' }],
    agents: [],
    tasks: { available: true, boards: [] },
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
