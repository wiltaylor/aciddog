// Benchmark-runner state: the active workspace's benchmark runs (history +
// the live output buffer of the selected run), served by the bridge's
// /api/benchmark/* routes. Definitions ride on the state snapshot
// (Workspace.benchmarks) — this store only tracks runs. Live updates arrive
// as `benchmark_changed` (status transitions → upsert + debounced refetch)
// and `benchmark_output` (cursor-based chunks appended to the selected run's
// buffer, with a gap-refetch fallback) bus events, wired in session.ts.
// Precedent: tests.ts.

import { createStore } from 'solid-js/store';

import { benchCancel, benchOutput, benchRun, benchRuns } from '../api/client';
import type { BenchCaseStatus, BenchRun, TestRunStatus } from '../api/types';
import { stripAnsi, testRunBadge } from './tests';
import type { BadgeTone } from './tests';

// Cap on the client-side live output buffer (trim the front, keep the tail).
const MAX_OUTPUT_CHARS = 512 * 1024;
const TRIMMED_OUTPUT_CHARS = 448 * 1024;

// Case badges: pending is the only status the run badge mapper lacks.
export function benchCaseBadge(status: BenchCaseStatus): { label: string; tone: BadgeTone } {
  if (status === 'pending') return { label: 'pending', tone: 'neutral' };
  return testRunBadge(status);
}

// "2/3 passed" summary for a run's case list.
export function caseSummary(run: BenchRun): string {
  const passed = run.cases.filter((c) => c.status === 'passed').length;
  return `${passed}/${run.cases.length} passed`;
}

// Render one metric value compactly (numbers keep up to 3 decimals; objects
// fall back to JSON).
export function formatMetricValue(value: unknown): string {
  if (typeof value === 'number') {
    return Number.isInteger(value) ? String(value) : value.toFixed(3).replace(/\.?0+$/, '');
  }
  if (typeof value === 'string') return value;
  if (value === null || value === undefined) return '';
  return JSON.stringify(value);
}

export interface BenchmarksState {
  workspace: string | null;
  loaded: boolean;
  error: string | null;
  // This workspace's runs, newest first (all benchmarks).
  runs: BenchRun[];
  // The run whose output is shown in the detail pane.
  selectedRunId: string | null;
  // Live output buffer for selectedRunId (ANSI-stripped).
  output: string;
  // Byte cursor for gap-free appends (server-side counter).
  outputCursor: number;
  // Front of the buffer was dropped (client cap) — show a notice line.
  outputTrimmed: boolean;
}

export function createBenchmarksStore() {
  const [state, setState] = createStore<BenchmarksState>({
    workspace: null,
    loaded: false,
    error: null,
    runs: [],
    selectedRunId: null,
    output: '',
    outputCursor: 0,
    outputTrimmed: false,
  });

  let refreshTimer: number | undefined;
  // Serializes output fetches so a gap-refetch and a poll can't interleave.
  let outputFetch: Promise<void> = Promise.resolve();

  async function guard<T>(fn: () => Promise<T>): Promise<T | undefined> {
    try {
      const result = await fn();
      setState('error', null);
      return result;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      if (!message.includes('unauthorized')) setState('error', message);
      return undefined;
    }
  }

  async function loadRuns() {
    const ws = state.workspace;
    if (!ws) return;
    const runs = await guard(() => benchRuns(ws));
    if (runs && state.workspace === ws) setState({ runs, loaded: true });
  }

  // Point the store at a workspace (App.tsx effect on activeWorkspaceId).
  function setWorkspace(id: string | null) {
    if (state.workspace === id) return;
    setState({
      workspace: id,
      loaded: false,
      runs: [],
      selectedRunId: null,
      output: '',
      outputCursor: 0,
      outputTrimmed: false,
    });
    if (id) void loadRuns();
  }

  function appendOutput(chunk: string, cursor: number) {
    let next = state.output + stripAnsi(chunk);
    let trimmed = state.outputTrimmed;
    if (next.length > MAX_OUTPUT_CHARS) {
      next = next.slice(next.length - TRIMMED_OUTPUT_CHARS);
      trimmed = true;
    }
    setState({ output: next, outputCursor: cursor, outputTrimmed: trimmed });
  }

  // Fetch output for the selected run from the stored cursor (0 = replace).
  function fetchOutput(reset = false) {
    const ws = state.workspace;
    const runId = state.selectedRunId;
    if (!ws || !runId) return outputFetch;
    outputFetch = outputFetch.then(async () => {
      if (state.selectedRunId !== runId) return;
      const cursor = reset ? 0 : state.outputCursor;
      const chunk = await guard(() => benchOutput(ws, runId, cursor));
      if (!chunk || state.selectedRunId !== runId) return;
      if (reset || chunk.done) {
        setState({
          output: stripAnsi(chunk.data),
          outputCursor: chunk.cursor,
          outputTrimmed: false,
        });
      } else {
        appendOutput(chunk.data, chunk.cursor);
      }
    });
    return outputFetch;
  }

  function selectRun(runId: string | null) {
    if (state.selectedRunId === runId) return;
    setState({ selectedRunId: runId, output: '', outputCursor: 0, outputTrimmed: false });
    if (runId) void fetchOutput(true);
  }

  // A `benchmark_changed` bus event: upsert immediately (low latency), then a
  // debounced refetch reconciles (bursts collapse into one round).
  function notifyBenchChanged(data: unknown) {
    const ev = (data ?? {}) as Record<string, unknown>;
    if (ev.workspace_id !== state.workspace) return;
    const runId = typeof ev.run_id === 'string' ? ev.run_id : null;
    const status = typeof ev.status === 'string' ? (ev.status as TestRunStatus) : null;
    if (runId && status) {
      const idx = state.runs.findIndex((r) => r.id === runId);
      if (idx >= 0) setState('runs', idx, 'status', status);
    }
    if (refreshTimer != null) return;
    refreshTimer = window.setTimeout(() => {
      refreshTimer = undefined;
      void loadRuns();
      // A terminal transition of the selected run: pick up the final tail
      // (covers any output the event stream missed).
      if (state.selectedRunId) void fetchOutput();
    }, 500);
  }

  // A `benchmark_output` bus event: append when contiguous with our cursor;
  // on a gap (missed events, trimmed server buffer) refetch from the cursor.
  function notifyBenchOutput(data: unknown) {
    const ev = (data ?? {}) as Record<string, unknown>;
    if (ev.workspace_id !== state.workspace) return;
    if (typeof ev.run_id !== 'string' || ev.run_id !== state.selectedRunId) return;
    const chunk = typeof ev.data === 'string' ? ev.data : '';
    const cursor = typeof ev.cursor === 'number' ? ev.cursor : NaN;
    if (!Number.isFinite(cursor)) return;
    // Byte-length of the UTF-8 chunk, matching the server's byte cursor.
    const chunkBytes = new TextEncoder().encode(chunk).length;
    if (cursor - chunkBytes === state.outputCursor) {
      appendOutput(chunk, cursor);
    } else if (cursor > state.outputCursor) {
      void fetchOutput();
    }
  }

  // Socket reconnects can miss events; refetch (wired in session.ts).
  function refetch() {
    if (!state.workspace) return;
    void loadRuns();
    if (state.selectedRunId) void fetchOutput();
  }

  async function run(benchmark: string): Promise<BenchRun | undefined> {
    const ws = state.workspace;
    if (!ws) return undefined;
    const started = await guard(() => benchRun(ws, benchmark));
    if (started && state.workspace === ws) {
      setState('runs', (runs) => [started, ...runs.filter((r) => r.id !== started.id)]);
      selectRun(started.id);
    }
    return started;
  }

  async function cancel(runId: string) {
    const ws = state.workspace;
    if (!ws) return;
    await guard(() => benchCancel(ws, runId));
  }

  // Newest run of a benchmark definition (list badges).
  function lastRun(benchmark: string): BenchRun | undefined {
    return state.runs.find((r) => r.benchmark === benchmark);
  }

  function activeRun(benchmark: string): BenchRun | undefined {
    return state.runs.find((r) => r.benchmark === benchmark && r.status === 'running');
  }

  function clearError() {
    setState('error', null);
  }

  return {
    state,
    setWorkspace,
    selectRun,
    fetchOutput,
    notifyBenchChanged,
    notifyBenchOutput,
    refetch,
    run,
    cancel,
    lastRun,
    activeRun,
    clearError,
  };
}

export type BenchmarksStore = ReturnType<typeof createBenchmarksStore>;

// The app-wide instance (Benchmarks view + sidebar badge).
export const benchmarksStore = createBenchmarksStore();
