// Test-runner state: the active workspace's test runs (history + the live
// output buffer of the selected run), served by the bridge's /api/test/*
// routes. Definitions ride on the state snapshot (Workspace.tests) — this
// store only tracks runs. Live updates arrive as `test_changed` (status
// transitions → upsert + debounced refetch) and `test_output` (cursor-based
// chunks appended to the selected run's buffer, with a gap-refetch fallback)
// bus events, wired in session.ts. Precedent: taskman.ts.

import { createStore } from 'solid-js/store';

import { testCancel, testOutput, testRun, testRuns } from '../api/client';
import type { TestRun, TestRunStatus } from '../api/types';

// Cap on the client-side live output buffer (trim the front, keep the tail).
const MAX_OUTPUT_CHARS = 512 * 1024;
const TRIMMED_OUTPUT_CHARS = 448 * 1024;

const ANSI_RE = /\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-_]/g;

// Command output arrives raw from a PTY/pipe; strip ANSI escapes for the
// plain <pre> log view.
export function stripAnsi(s: string): string {
  return s.replace(ANSI_RE, '');
}

export type BadgeTone = 'neutral' | 'success' | 'warning' | 'danger' | 'info' | 'accent';

export function testRunBadge(status: TestRunStatus): { label: string; tone: BadgeTone } {
  switch (status) {
    case 'running':
      return { label: 'running', tone: 'info' };
    case 'passed':
      return { label: 'passed', tone: 'success' };
    case 'failed':
      return { label: 'failed', tone: 'danger' };
    case 'error':
      return { label: 'error', tone: 'danger' };
    case 'timeout':
      return { label: 'timeout', tone: 'warning' };
    case 'cancelled':
      return { label: 'cancelled', tone: 'neutral' };
  }
}

export function formatDuration(ms: number | null | undefined): string {
  if (ms == null) return '';
  const secs = Math.round(ms / 1000);
  if (secs < 60) return `${secs}s`;
  const mins = Math.floor(secs / 60);
  if (mins < 60) return `${mins}m ${secs % 60}s`;
  return `${Math.floor(mins / 60)}h ${mins % 60}m`;
}

export interface TestsState {
  workspace: string | null;
  loaded: boolean;
  error: string | null;
  // This workspace's runs, newest first (all tests).
  runs: TestRun[];
  // The run whose output is shown in the detail pane.
  selectedRunId: string | null;
  // Live output buffer for selectedRunId (ANSI-stripped).
  output: string;
  // Byte cursor for gap-free appends (server-side counter).
  outputCursor: number;
  // Front of the buffer was dropped (client cap) — show a notice line.
  outputTrimmed: boolean;
}

export function createTestsStore() {
  const [state, setState] = createStore<TestsState>({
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
    const runs = await guard(() => testRuns(ws));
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
      const chunk = await guard(() => testOutput(ws, runId, cursor));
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

  // A `test_changed` bus event: upsert immediately (low latency), then a
  // debounced refetch reconciles (bursts collapse into one round).
  function notifyTestChanged(data: unknown) {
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

  // A `test_output` bus event: append when contiguous with our cursor; on a
  // gap (missed events, trimmed server buffer) refetch from the cursor.
  function notifyTestOutput(data: unknown) {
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

  async function run(test: string): Promise<TestRun | undefined> {
    const ws = state.workspace;
    if (!ws) return undefined;
    const started = await guard(() => testRun(ws, test));
    if (started && state.workspace === ws) {
      setState('runs', (runs) => [started, ...runs.filter((r) => r.id !== started.id)]);
      selectRun(started.id);
    }
    return started;
  }

  async function cancel(runId: string) {
    const ws = state.workspace;
    if (!ws) return;
    await guard(() => testCancel(ws, runId));
  }

  // Newest run of a test definition (list badges).
  function lastRun(test: string): TestRun | undefined {
    return state.runs.find((r) => r.test === test);
  }

  function activeRun(test: string): TestRun | undefined {
    return state.runs.find((r) => r.test === test && r.status === 'running');
  }

  function clearError() {
    setState('error', null);
  }

  return {
    state,
    setWorkspace,
    selectRun,
    fetchOutput,
    notifyTestChanged,
    notifyTestOutput,
    refetch,
    run,
    cancel,
    lastRun,
    activeRun,
    clearError,
  };
}

export type TestsStore = ReturnType<typeof createTestsStore>;

// The app-wide instance (Tests view + sidebar badge).
export const testsStore = createTestsStore();
