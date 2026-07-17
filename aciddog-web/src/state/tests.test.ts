import { beforeEach, describe, expect, it, vi } from 'vitest';

import { createTestsStore, formatDuration, stripAnsi, testRunBadge } from './tests';
import type { TestRun } from '../api/types';

const run = (over: Partial<TestRun>): TestRun => ({
  id: 'tr-1',
  workspace_id: 'w-1',
  test: 'e2e',
  status: 'running',
  started_at: 1000,
  ...over,
});

describe('helpers', () => {
  it('stripAnsi removes CSI and OSC sequences', () => {
    expect(stripAnsi('\x1b[32mgreen\x1b[0m plain')).toBe('green plain');
    expect(stripAnsi('\x1b]0;title\x07text')).toBe('text');
    expect(stripAnsi('no escapes')).toBe('no escapes');
  });

  it('testRunBadge maps statuses to tones', () => {
    expect(testRunBadge('running').tone).toBe('info');
    expect(testRunBadge('passed').tone).toBe('success');
    expect(testRunBadge('failed').tone).toBe('danger');
    expect(testRunBadge('timeout').tone).toBe('warning');
    expect(testRunBadge('cancelled').tone).toBe('neutral');
  });

  it('formatDuration scales units', () => {
    expect(formatDuration(4200)).toBe('4s');
    expect(formatDuration(90_000)).toBe('1m 30s');
    expect(formatDuration(3_720_000)).toBe('1h 2m');
    expect(formatDuration(null)).toBe('');
  });
});

// --- store behaviour over a stubbed fetch -----------------------------------

function stubFetch(overrides: Record<string, unknown> = {}) {
  const fixture = (url: string): unknown => {
    for (const [suffix, body] of Object.entries(overrides)) {
      if (url.includes(suffix)) return body;
    }
    if (url.includes('/api/test/runs')) return { runs: [run({ status: 'passed' })] };
    if (url.includes('/api/test/output'))
      return { data: 'replayed', cursor: 42, done: false, status: 'running' };
    if (url.includes('/api/test/run')) return { run: run({ id: 'tr-2' }) };
    return {};
  };
  const mock = vi.fn(
    async (url: unknown, _init?: RequestInit) =>
      new Response(JSON.stringify(fixture(String(url))), { status: 200 }),
  );
  vi.stubGlobal('fetch', mock);
  return mock;
}

describe('tests store', () => {
  beforeEach(() => {
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it('setWorkspace loads runs and resets selection', async () => {
    stubFetch();
    const store = createTestsStore();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    expect(store.state.runs).toHaveLength(1);
    expect(store.lastRun('e2e')?.status).toBe('passed');
    store.setWorkspace('w-2');
    expect(store.state.runs).toHaveLength(0);
    expect(store.state.selectedRunId).toBeNull();
  });

  it('appends contiguous output chunks and refetches on a gap', async () => {
    const mock = stubFetch();
    const store = createTestsStore();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    store.selectRun('tr-1');
    await vi.waitFor(() => expect(store.state.output).toBe('replayed'));
    expect(store.state.outputCursor).toBe(42);

    // Contiguous: cursor 42 + 5 bytes = 47.
    store.notifyTestOutput({ workspace_id: 'w-1', run_id: 'tr-1', cursor: 47, data: 'hello' });
    expect(store.state.output).toBe('replayedhello');
    expect(store.state.outputCursor).toBe(47);

    // Gap: cursor jumps ahead — a refetch fires instead of appending.
    const before = mock.mock.calls.length;
    store.notifyTestOutput({ workspace_id: 'w-1', run_id: 'tr-1', cursor: 999, data: 'lost' });
    expect(store.state.output).toBe('replayedhello');
    await vi.waitFor(() => expect(mock.mock.calls.length).toBeGreaterThan(before));
  });

  it('ignores output for other workspaces and unselected runs', async () => {
    stubFetch();
    const store = createTestsStore();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    store.notifyTestOutput({ workspace_id: 'w-2', run_id: 'tr-1', cursor: 5, data: 'nope' });
    store.notifyTestOutput({ workspace_id: 'w-1', run_id: 'tr-9', cursor: 5, data: 'nope' });
    expect(store.state.output).toBe('');
  });

  it('test_changed upserts the run status and debounces a refetch', async () => {
    const mock = stubFetch();
    const store = createTestsStore();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    const before = mock.mock.calls.filter((c) => String(c[0]).includes('/api/test/runs')).length;
    store.notifyTestChanged({
      workspace_id: 'w-1',
      test: 'e2e',
      run_id: 'tr-1',
      status: 'failed',
    });
    expect(store.state.runs[0].status).toBe('failed');
    await vi.waitFor(() => {
      const after = mock.mock.calls.filter((c) => String(c[0]).includes('/api/test/runs')).length;
      expect(after).toBeGreaterThan(before);
    });
  });

  it('caps the live output buffer and flags the trim', async () => {
    stubFetch({
      '/api/test/output': { data: 'x'.repeat(600 * 1024), cursor: 600 * 1024, done: false },
    });
    const store = createTestsStore();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    store.selectRun('tr-1');
    // The initial replay replaces (no trim); a follow-up append overflows.
    await vi.waitFor(() => expect(store.state.output.length).toBeGreaterThan(0));
    store.notifyTestOutput({
      workspace_id: 'w-1',
      run_id: 'tr-1',
      cursor: 600 * 1024 + 5,
      data: 'tail!',
    });
    expect(store.state.outputTrimmed).toBe(true);
    expect(store.state.output.length).toBeLessThanOrEqual(448 * 1024);
    expect(store.state.output.endsWith('tail!')).toBe(true);
  });

  it('run() starts a run, prepends it and selects it', async () => {
    stubFetch();
    const store = createTestsStore();
    store.setWorkspace('w-1');
    await vi.waitFor(() => expect(store.state.loaded).toBe(true));
    await store.run('e2e');
    expect(store.state.runs[0].id).toBe('tr-2');
    expect(store.state.selectedRunId).toBe('tr-2');
  });
});
