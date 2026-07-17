import { beforeEach, describe, expect, it, vi } from 'vitest';

import {
  benchCaseBadge,
  caseSummary,
  createBenchmarksStore,
  formatMetricValue,
} from './benchmarks';
import type { BenchCaseResult, BenchRun } from '../api/types';

const caseResult = (over: Partial<BenchCaseResult>): BenchCaseResult => ({
  name: 'case-a',
  status: 'passed',
  ...over,
});

const run = (over: Partial<BenchRun>): BenchRun => ({
  id: 'br-1',
  workspace_id: 'w-1',
  benchmark: 'models',
  status: 'running',
  started_at: 1000,
  cases: [],
  ...over,
});

describe('helpers', () => {
  it('benchCaseBadge maps pending and delegates the rest', () => {
    expect(benchCaseBadge('pending')).toEqual({ label: 'pending', tone: 'neutral' });
    expect(benchCaseBadge('running').tone).toBe('info');
    expect(benchCaseBadge('passed').tone).toBe('success');
    expect(benchCaseBadge('failed').tone).toBe('danger');
    expect(benchCaseBadge('timeout').tone).toBe('warning');
    expect(benchCaseBadge('cancelled').tone).toBe('neutral');
  });

  it('caseSummary counts passed cases', () => {
    const r = run({
      cases: [
        caseResult({ name: 'a', status: 'passed' }),
        caseResult({ name: 'b', status: 'failed' }),
        caseResult({ name: 'c', status: 'passed' }),
      ],
    });
    expect(caseSummary(r)).toBe('2/3 passed');
    expect(caseSummary(run({}))).toBe('0/0 passed');
  });

  it('formatMetricValue renders numbers, strings and structures', () => {
    expect(formatMetricValue(42)).toBe('42');
    expect(formatMetricValue(42.5)).toBe('42.5');
    expect(formatMetricValue(0.123456)).toBe('0.123');
    expect(formatMetricValue('fast')).toBe('fast');
    expect(formatMetricValue(null)).toBe('');
    expect(formatMetricValue({ p50: 1 })).toBe('{"p50":1}');
  });
});

// --- store behaviour over a stubbed fetch -----------------------------------

function stubFetch(overrides: Record<string, unknown> = {}) {
  const fixture = (url: string): unknown => {
    for (const [suffix, body] of Object.entries(overrides)) {
      if (url.includes(suffix)) return body;
    }
    if (url.includes('/api/benchmark/runs'))
      return { runs: [run({ status: 'passed', cases: [caseResult({})] })] };
    if (url.includes('/api/benchmark/output'))
      return { data: 'replayed', cursor: 42, done: false, status: 'running' };
    if (url.includes('/api/benchmark/run')) return { run: run({ id: 'br-2' }) };
    return {};
  };
  const mock = vi.fn(
    async (url: unknown, _init?: RequestInit) =>
      new Response(JSON.stringify(fixture(String(url))), { status: 200 }),
  );
  vi.stubGlobal('fetch', mock);
  return mock;
}

describe('benchmarks store', () => {
  beforeEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it('setWorkspace loads runs and resets selection', async () => {
    stubFetch();
    const store = createBenchmarksStore();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    expect(store.state.runs).toHaveLength(1);
    expect(store.lastRun('models')?.status).toBe('passed');
    store.setWorkspace('w-2');
    expect(store.state.runs).toHaveLength(0);
    expect(store.state.selectedRunId).toBeNull();
  });

  it('appends contiguous output chunks and refetches on a gap', async () => {
    const mock = stubFetch();
    const store = createBenchmarksStore();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    store.selectRun('br-1');
    await vi.waitFor(() => expect(store.state.output).toBe('replayed'));
    expect(store.state.outputCursor).toBe(42);

    // Contiguous: cursor 42 + 5 bytes = 47.
    store.notifyBenchOutput({
      workspace_id: 'w-1',
      run_id: 'br-1',
      case: 'case-a',
      cursor: 47,
      data: 'hello',
    });
    expect(store.state.output).toBe('replayedhello');
    expect(store.state.outputCursor).toBe(47);

    // Gap: cursor jumps ahead — a refetch fires instead of appending.
    const before = mock.mock.calls.length;
    store.notifyBenchOutput({ workspace_id: 'w-1', run_id: 'br-1', cursor: 999, data: 'lost' });
    expect(store.state.output).toBe('replayedhello');
    await vi.waitFor(() => expect(mock.mock.calls.length).toBeGreaterThan(before));
  });

  it('ignores output for other workspaces and unselected runs', async () => {
    stubFetch();
    const store = createBenchmarksStore();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    store.notifyBenchOutput({ workspace_id: 'w-2', run_id: 'br-1', cursor: 5, data: 'nope' });
    store.notifyBenchOutput({ workspace_id: 'w-1', run_id: 'br-9', cursor: 5, data: 'nope' });
    expect(store.state.output).toBe('');
  });

  it('benchmark_changed upserts the run status and debounces a refetch', async () => {
    const mock = stubFetch();
    const store = createBenchmarksStore();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    const before = mock.mock.calls.filter((c) =>
      String(c[0]).includes('/api/benchmark/runs'),
    ).length;
    store.notifyBenchChanged({
      workspace_id: 'w-1',
      benchmark: 'models',
      run_id: 'br-1',
      status: 'failed',
    });
    expect(store.state.runs[0].status).toBe('failed');
    await vi.waitFor(() => {
      const after = mock.mock.calls.filter((c) =>
        String(c[0]).includes('/api/benchmark/runs'),
      ).length;
      expect(after).toBeGreaterThan(before);
    });
  });

  it('run() starts a run, prepends it and selects it', async () => {
    stubFetch();
    const store = createBenchmarksStore();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    await store.run('models');
    expect(store.state.runs[0].id).toBe('br-2');
    expect(store.state.selectedRunId).toBe('br-2');
  });
});
