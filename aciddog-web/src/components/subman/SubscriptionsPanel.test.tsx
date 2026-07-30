import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { OverviewAgent, SubmanAccount } from '../../api/types';
import type { OverviewState } from '../../state/overview';
import type { SessionStore } from '../../state/session';

// The panel reads three module singletons (the bridge client, the usage store
// and the cross-workspace session snapshot). Stub them so the test renders a
// fixed picture of what is running instead of dragging the bridge in. The
// derivations under test stay real — only `overviewStore` is replaced.
const { state, start, stop, api } = vi.hoisted(() => ({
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
  api: { submanAccounts: vi.fn() },
}));

vi.mock('../../state/overview', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../state/overview')>();
  return { ...actual, overviewStore: { state, start, stop } };
});
vi.mock('../../state/subman', () => ({
  loadUsage: vi.fn().mockResolvedValue(undefined),
  usageLoading: () => false,
  usageReports: () => [],
}));
vi.mock('../../api/client', () => api);

import SubscriptionsPanel from './SubscriptionsPanel';

let dispose: (() => void) | undefined;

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

const agent = (over: Partial<OverviewAgent> = {}): OverviewAgent => ({
  workspace_id: 'ws-1',
  pid: 1,
  harness: 'claude',
  agent_name: null,
  state: 'working',
  pinned: false,
  mail_worker: false,
  chat: false,
  cwd: '/work/one',
  subscription: null,
  ...over,
});

// Mount without waiting, so a test can observe the panel while the accounts
// fetch is still in flight — `mount()` below is the settled-state version.
function renderPanel(agents: OverviewAgent[] = []) {
  Object.assign(state, { agents });
  const host = document.createElement('div');
  document.body.append(host);
  const notify = vi.fn();
  const session = { state: { panes: [] } } as unknown as SessionStore;
  dispose = render(
    () => <SubscriptionsPanel session={session} notify={notify} onClose={vi.fn()} />,
    host,
  );
  return { host, notify };
}

// `load()` is async, so every assertion waits a microtask turn for the
// accounts fetch the panel fires in onMount.
async function mount(accounts: SubmanAccount[], agents: OverviewAgent[] = []) {
  api.submanAccounts.mockResolvedValue(accounts);
  const mounted = renderPanel(agents);
  await Promise.resolve();
  await Promise.resolve();
  return mounted;
}

// The account rows carry no ids, so find them by the name in the Account cell.
const rowFor = (host: HTMLElement, name: string) =>
  [...host.querySelectorAll<HTMLElement>('tr')].find(
    (row) => row.querySelector('.sub-account span')?.textContent === name,
  )!;

const badgeOf = (host: HTMLElement, name: string) =>
  rowFor(host, name).querySelector('.sub-account .fbadge-info');

const buttonOf = (host: HTMLElement, name: string, label: string) =>
  [...rowFor(host, name).querySelectorAll<HTMLButtonElement>('button')].find((b) =>
    b.textContent?.includes(label),
  )!;

const unattributableLine = (host: HTMLElement) =>
  [...host.querySelectorAll('p.sub')]
    .map((p) => p.textContent ?? '')
    .find((text) => text.includes('unidentified account'));

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
  state.agents = [];
  vi.clearAllMocks();
});

describe('SubscriptionsPanel agent counts', () => {
  it('starts the shared snapshot on mount and releases it on cleanup', async () => {
    await mount([account()]);
    expect(start).toHaveBeenCalledTimes(1);
    expect(stop).not.toHaveBeenCalled();
    dispose?.();
    dispose = undefined;
    expect(stop).toHaveBeenCalledTimes(1);
  });

  it('badges each account with what is running on it and omits it at zero', async () => {
    const { host } = await mount(
      [account({ name: 'alt', active: true }), account({ name: 'work' })],
      [
        agent({ pid: 1, subscription: 'claude/alt' }),
        // Ref-less: spends whatever account is active, i.e. alt.
        agent({ pid: 2 }),
        agent({ pid: 3 }),
      ],
    );
    expect(badgeOf(host, 'alt')?.textContent).toBe('3 agents');
    expect(badgeOf(host, 'alt')?.parentElement?.title).toBe(
      '1 launched on this account · 2 on the active login',
    );
    // Idle accounts get no badge at all — a row of grey zeros would bury the
    // signal the badge exists for.
    expect(badgeOf(host, 'work')).toBeNull();
  });

  it('is singular for a single session', async () => {
    const { host } = await mount(
      [account({ name: 'work' })],
      [agent({ subscription: 'claude/work' })],
    );
    expect(badgeOf(host, 'work')?.textContent).toBe('1 agent');
  });

  it('warns on the actions without ever disabling them', async () => {
    const { host } = await mount(
      [
        account({ name: 'alt', active: true }),
        account({ name: 'work' }),
        account({ name: 'parked' }),
      ],
      [agent({ pid: 1 }), agent({ pid: 2, subscription: 'claude/work' })],
    );
    // Switching to `work` swaps the credential files under the session
    // running on the account that is active now.
    const makeActive = buttonOf(host, 'work', 'Make active');
    expect(makeActive.title).toContain('swaps credential files under 1 running session');
    expect(makeActive.title).toContain("'alt'");
    expect(makeActive.disabled).toBe(false);
    // Removing `work` matters to the session on `work` itself.
    const remove = buttonOf(host, 'work', 'Remove');
    expect(remove.title).toContain('1 running session still using it');
    expect(remove.disabled).toBe(false);
    // Nothing runs on `parked`, so its Remove has nothing to warn about — but
    // making it active still endangers the session on `alt`.
    expect(buttonOf(host, 'parked', 'Remove').title).toBe('Delete the stored account snapshot');
    expect(buttonOf(host, 'parked', 'Make active').title).toBe(
      "Make 'parked' the active Claude account — switching swaps credential files under 1 " +
        "running session on 'alt'",
    );
  });

  it('states the sessions no account can claim instead of dropping them', async () => {
    const { host } = await mount(
      [account({ name: 'alt', active: true })],
      // pi with no ref has three candidate providers — genuinely unknown.
      [agent({ pid: 1, harness: 'pi' }), agent({ pid: 2, harness: 'omp' })],
    );
    expect(unattributableLine(host)).toContain('2 running sessions on an unidentified account');
    expect(badgeOf(host, 'alt')).toBeNull();
  });

  // overview.ts is a module singleton whose agents survive the Dashboard's
  // stop(), so on the first open of Settings → Subscriptions the panel has live
  // sessions but no accounts yet — and with `accounts()` still empty every one
  // of them fails both attribution paths. Claiming they are unidentifiable is
  // the one wrong statement this feature could make, so the line waits for the
  // same load the rows do.
  it('says nothing about unidentified sessions while the accounts are loading', async () => {
    let land: (accounts: SubmanAccount[]) => void = () => {};
    api.submanAccounts.mockReturnValue(
      new Promise<SubmanAccount[]>((resolve) => {
        land = resolve;
      }),
    );
    const { host } = renderPanel([
      agent({ pid: 1, subscription: 'claude/alt' }),
      agent({ pid: 2 }),
    ]);
    await Promise.resolve();
    expect(host.textContent).toContain('Loading accounts…');
    expect(unattributableLine(host)).toBeUndefined();

    land([account({ name: 'alt', active: true })]);
    await Promise.resolve();
    await Promise.resolve();
    // Both were attributable all along — one explicitly, one on the active login.
    expect(unattributableLine(host)).toBeUndefined();
    expect(badgeOf(host, 'alt')?.textContent).toBe('2 agents');
  });
});
