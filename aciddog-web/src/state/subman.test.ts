import { afterEach, describe, expect, it, vi } from 'vitest';

import type { SubmanUsageReport } from '../api/types';

// Load-bearing, not a stray import: this pays the cold transform of the graph
// (subman -> api/client -> @forge/client -> solid-js) here, at file scope,
// where no testTimeout applies. Inside a test body a starved worker turns that
// transform into a timeout, and vitest does NOT stop an abandoned test — its
// body keeps running and its later fetch lands on the NEXT test's mock, which
// then fails on a count it never made (t-ea12003ef322). freshSubman() below
// still gets a genuinely fresh module; it just re-executes an already
// transformed one.
await import('./subman');

// subman.ts is a module singleton — the signals, the fetchedAt cache stamp
// and the polling interval all live at module scope — so every test imports
// a fresh copy.
type Subman = typeof import('./subman');
const freshSubman = async (): Promise<Subman> => {
  vi.resetModules();
  return await import('./subman');
};

const report = (name: string): SubmanUsageReport => ({
  provider: 'claude',
  name,
  active: true,
  ok: true,
  plan: 'max',
  windows: [{ label: '5h', used_pct: 40, resets_at: null }],
  error: null,
  fetched_at: 'x',
});

const stubUsage = (reports: SubmanUsageReport[]) => {
  const mock = vi.fn(
    async (_url: unknown, _init?: RequestInit) =>
      new Response(JSON.stringify({ reports }), { status: 200 }),
  );
  vi.stubGlobal('fetch', mock);
  return mock;
};

// The bridge without aciddog-subman (or mid-restart): forge error envelope.
const stubDown = () => {
  const mock = vi.fn(
    async () =>
      new Response(JSON.stringify({ ok: false, error: 'subman_unavailable: no aciddog-subman' }), {
        status: 503,
      }),
  );
  vi.stubGlobal('fetch', mock);
  return mock;
};

afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

describe('loadUsage', () => {
  it('fetches the usage reports and caches them for 60s', async () => {
    vi.useFakeTimers();
    const mock = stubUsage([report('work')]);
    const sm = await freshSubman();

    await sm.loadUsage();
    expect(sm.usageReports()).toHaveLength(1);
    expect(sm.usageReports()[0].name).toBe('work');
    expect(sm.usageAvailable()).toBe(true);
    expect(String(mock.mock.calls[0][0])).toContain('/api/subman/usage');

    // A second load inside the 60s window is served from the cache.
    await vi.advanceTimersByTimeAsync(59_000);
    await sm.loadUsage();
    expect(mock).toHaveBeenCalledTimes(1);

    // Past the window it refetches.
    await vi.advanceTimersByTimeAsync(2_000);
    await sm.loadUsage();
    expect(mock).toHaveBeenCalledTimes(2);
  });

  it('force bypasses the cache window', async () => {
    const mock = stubUsage([report('work')]);
    const sm = await freshSubman();
    await sm.loadUsage();
    await sm.loadUsage(true);
    expect(mock).toHaveBeenCalledTimes(2);
  });

  it('collapses concurrent loads into one fetch', async () => {
    let release!: (r: Response) => void;
    const mock = vi.fn(
      (_url: unknown, _init?: RequestInit) => new Promise<Response>((res) => (release = res)),
    );
    vi.stubGlobal('fetch', mock);
    const sm = await freshSubman();

    const first = sm.loadUsage();
    expect(sm.usageLoading()).toBe(true);
    // Even a forced load is dropped while one is in flight.
    const second = sm.loadUsage(true);
    release(new Response(JSON.stringify({ reports: [report('work')] }), { status: 200 }));
    await Promise.all([first, second]);

    expect(mock).toHaveBeenCalledTimes(1);
    expect(sm.usageLoading()).toBe(false);
    expect(sm.usageReports()).toHaveLength(1);
  });

  it('flips available off when the first load fails, back on after a success', async () => {
    stubDown();
    const sm = await freshSubman();
    await sm.loadUsage();
    // Never got data — hide the pill and the bars.
    expect(sm.usageAvailable()).toBe(false);
    expect(sm.usageReports()).toEqual([]);

    // subman appears (or the bridge finishes restarting).
    stubUsage([report('work')]);
    await sm.loadUsage(true);
    expect(sm.usageAvailable()).toBe(true);
    expect(sm.usageReports()).toHaveLength(1);
  });

  it('keeps the last data and stays available when a refresh fails', async () => {
    stubUsage([report('work')]);
    const sm = await freshSubman();
    await sm.loadUsage();

    stubDown();
    await sm.loadUsage(true);
    expect(sm.usageReports()).toHaveLength(1);
    expect(sm.usageReports()[0].name).toBe('work');
    expect(sm.usageAvailable()).toBe(true);
  });
});

describe('startUsagePolling', () => {
  it('loads immediately, then force-refreshes every 5 minutes; idempotent', async () => {
    vi.useFakeTimers();
    const mock = stubUsage([report('work')]);
    const sm = await freshSubman();

    sm.startUsagePolling();
    await vi.advanceTimersByTimeAsync(0);
    expect(mock).toHaveBeenCalledTimes(1);

    // A second start is a no-op — no duplicate interval, no extra load.
    sm.startUsagePolling();
    await vi.advanceTimersByTimeAsync(0);
    expect(mock).toHaveBeenCalledTimes(1);

    // Each 5-minute tick refetches (force, so the 60s cache doesn't apply).
    await vi.advanceTimersByTimeAsync(5 * 60_000);
    expect(mock).toHaveBeenCalledTimes(2);
    await vi.advanceTimersByTimeAsync(5 * 60_000);
    expect(mock).toHaveBeenCalledTimes(3);
  });
});
