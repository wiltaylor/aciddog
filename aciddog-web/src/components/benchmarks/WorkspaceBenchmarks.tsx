// The workspace Benchmarks section: model benchmarks (workspace.wcl
// `benchmark` blocks) run case by case — deploy a local model config, run the
// command, gather metrics, destroy it — with a live-streaming log, run
// history and a per-case results table for the selected run. Definitions ride
// on the state snapshot (Workspace.benchmarks); runs/output come from the
// benchmarks store (bus events + cursor-polled /api/benchmark/output).
// Layout model: the Tests two-pane reader.

import { createEffect, createMemo, createSignal, For, on, onCleanup, Show } from 'solid-js';
import { Badge, Button } from '@forge/ui';
import {
  Box,
  ChevronDown,
  ChevronRight,
  Cpu,
  Gauge,
  GitBranch,
  KeyRound,
  Play,
  Settings as SettingsIcon,
  Square,
  X,
} from 'lucide-solid';

import type { SessionStore } from '../../state/session';
import {
  benchCaseBadge,
  benchmarksStore,
  caseSummary,
  formatMetricValue,
} from '../../state/benchmarks';
import { formatDuration, stripAnsi, testRunBadge } from '../../state/tests';
import type { BenchCaseResult, BenchRun, BenchmarkDef } from '../../api/types';

export default function WorkspaceBenchmarks(props: {
  session: SessionStore;
  onOpenSettings?: () => void;
}) {
  const state = props.session.state;
  const bench = benchmarksStore;

  const defs = createMemo<BenchmarkDef[]>(
    () => state.workspaces.find((w) => w.id === state.activeWorkspaceId)?.benchmarks ?? [],
  );

  const [selectedBench, setSelectedBench] = createSignal<string | null>(null);
  // Keep a valid selection as defs load/change (first def by default).
  createEffect(() => {
    const names = defs().map((d) => d.name);
    const current = selectedBench();
    if (current && names.includes(current)) return;
    setSelectedBench(names[0] ?? null);
  });

  const selectedDef = createMemo(() => defs().find((d) => d.name === selectedBench()) ?? null);
  const benchHistory = createMemo(() =>
    bench.state.runs.filter((r) => r.benchmark === selectedBench()),
  );
  const selectedRun = createMemo(
    () => bench.state.runs.find((r) => r.id === bench.state.selectedRunId) ?? null,
  );

  // Selecting a benchmark focuses its newest run's output.
  const selectBench = (name: string) => {
    setSelectedBench(name);
    const newest = bench.state.runs.find((r) => r.benchmark === name);
    bench.selectRun(newest?.id ?? null);
  };
  // Runs land async (events); adopt the newest run when none is selected.
  createEffect(() => {
    if (bench.state.selectedRunId) return;
    const newest = benchHistory()[0];
    if (newest) bench.selectRun(newest.id);
  });

  // Belt and braces for long runs: poll the output cursor while the selected
  // run is live, so the log stays current even if bus events drop.
  const poll = window.setInterval(() => {
    if (selectedRun()?.status === 'running') void bench.fetchOutput();
  }, 2000);
  onCleanup(() => window.clearInterval(poll));

  // Auto-scroll the log while the user hasn't scrolled up.
  let logEl: HTMLPreElement | undefined;
  let pinned = true;
  const onLogScroll = () => {
    if (!logEl) return;
    pinned = logEl.scrollTop + logEl.clientHeight >= logEl.scrollHeight - 24;
  };
  createEffect(
    on(
      () => bench.state.output,
      () => {
        if (logEl && pinned) logEl.scrollTop = logEl.scrollHeight;
      },
    ),
  );

  // Per-case expandable output tails (reset when the selected run changes).
  const [expandedCase, setExpandedCase] = createSignal<string | null>(null);
  createEffect(
    on(
      () => bench.state.selectedRunId,
      () => setExpandedCase(null),
    ),
  );

  const runNow = (name: string) => void bench.run(name);
  const cancelRun = (run: BenchRun) => void bench.cancel(run.id);

  const startedLabel = (run: BenchRun) => new Date(run.started_at * 1000).toLocaleString();

  const caseModeChip = (c: BenchCaseResult, def: BenchmarkDef | null) => {
    const caseDef = def?.cases.find((cd) => cd.name === c.name);
    if (caseDef?.model) {
      return (
        <Badge tone="info">
          <Cpu size={10} /> {caseDef.model.model}
        </Badge>
      );
    }
    if (caseDef?.subscription) {
      return (
        <Badge tone="accent">
          <KeyRound size={10} /> {caseDef.subscription}
        </Badge>
      );
    }
    return <Badge tone="neutral">baseline</Badge>;
  };

  const runButton = (def: BenchmarkDef) => {
    const active = bench.activeRun(def.name);
    return (
      <Show
        when={active}
        fallback={
          <Button
            size="sm"
            variant="secondary"
            title={`Run ${def.name}`}
            onClick={(e: MouseEvent) => {
              e.stopPropagation();
              runNow(def.name);
            }}
          >
            <Play size={12} /> Run
          </Button>
        }
      >
        {(run) => (
          <Button
            size="sm"
            variant="ghost"
            title="Cancel run"
            onClick={(e: MouseEvent) => {
              e.stopPropagation();
              cancelRun(run());
            }}
          >
            <Square size={12} /> Cancel
          </Button>
        )}
      </Show>
    );
  };

  return (
    <div class="tests-page">
      <aside class="tests-index">
        <header>
          <div>
            <div class="eyebrow">Model benchmarks</div>
            <h2>Benchmarks</h2>
          </div>
          <button
            title="Manage benchmark definitions"
            aria-label="Manage benchmark definitions"
            onClick={() => props.onOpenSettings?.()}
          >
            <SettingsIcon size={14} />
          </button>
        </header>
        <Show
          when={defs().length}
          fallback={
            <div class="workspace-empty">
              <Gauge size={28} />
              <strong>No benchmarks defined</strong>
              <span>
                Define model benchmarks (local model cases vs subscriptions) in workspace settings.
              </span>
              <Button size="sm" variant="secondary" onClick={() => props.onOpenSettings?.()}>
                <SettingsIcon size={13} /> Manage benchmarks
              </Button>
            </div>
          }
        >
          <For each={defs()}>
            {(def) => {
              const last = createMemo(() => bench.lastRun(def.name));
              return (
                <div
                  class="test-row"
                  classList={{ 'is-active': selectedBench() === def.name }}
                  role="button"
                  tabIndex={0}
                  onClick={() => selectBench(def.name)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      selectBench(def.name);
                    }
                  }}
                >
                  <div class="test-row-main">
                    <strong>{def.name}</strong>
                    <code title={def.command}>{def.command}</code>
                    <div class="test-row-chips">
                      <Badge tone="neutral">
                        {def.cases.length} case{def.cases.length === 1 ? '' : 's'}
                      </Badge>
                      <Show when={def.repo}>
                        <Badge tone="neutral">
                          <GitBranch size={10} /> {def.repo}
                        </Badge>
                      </Show>
                      <Show when={def.environment}>
                        <Badge tone="info">
                          <Box size={10} /> {def.environment!.template}
                        </Badge>
                      </Show>
                      <Show when={last()}>
                        {(run) => (
                          <>
                            <Badge tone={testRunBadge(run().status).tone}>
                              {testRunBadge(run().status).label}
                            </Badge>
                            <small>{caseSummary(run())}</small>
                          </>
                        )}
                      </Show>
                    </div>
                  </div>
                  <div class="test-row-actions">{runButton(def)}</div>
                </div>
              );
            }}
          </For>
        </Show>
      </aside>

      <section class="tests-detail">
        <Show when={bench.state.error}>
          <div class="workspace-inline-error">
            <span>{bench.state.error}</span>
            <button
              type="button"
              class="workspace-inline-error-dismiss"
              aria-label="Dismiss error"
              onClick={() => bench.clearError()}
            >
              <X size={13} />
            </button>
          </div>
        </Show>
        <Show
          when={selectedDef()}
          fallback={
            <div class="tests-blank">
              <Gauge size={28} />
              <span>Select a benchmark</span>
            </div>
          }
        >
          {(def) => (
            <>
              <header class="test-head">
                <div>
                  <div class="eyebrow">
                    {def().environment
                      ? `environment · ${def().environment!.template}`
                      : `host · ${def().repo ?? 'workspace root'}`}
                  </div>
                  <h2>{def().name}</h2>
                  <p>{def().command}</p>
                </div>
                <div class="test-head-actions">
                  <Show when={selectedRun()}>
                    {(run) => (
                      <Badge tone={testRunBadge(run().status).tone}>
                        {testRunBadge(run().status).label}
                      </Badge>
                    )}
                  </Show>
                  {runButton(def())}
                </div>
              </header>
              <div class="test-history">
                <Show
                  when={benchHistory().length}
                  fallback={<span class="test-history-empty">No runs yet.</span>}
                >
                  <For each={benchHistory()}>
                    {(run) => (
                      <button
                        class="test-history-row"
                        classList={{ 'is-active': bench.state.selectedRunId === run.id }}
                        onClick={() => bench.selectRun(run.id)}
                      >
                        <span class={`test-history-dot is-${run.status}`} />
                        <span class="test-history-when">{startedLabel(run)}</span>
                        <span class="test-history-meta">
                          {caseSummary(run)}
                          {run.duration_ms != null ? ` · ${formatDuration(run.duration_ms)}` : ''}
                        </span>
                      </button>
                    )}
                  </For>
                </Show>
              </div>
              <Show when={selectedRun()?.error}>
                <div class="test-run-error">{selectedRun()!.error}</div>
              </Show>
              {/* Per-case results: status, mode, exit/duration, metrics, and
                  an expandable output tail per case. */}
              <Show when={selectedRun()}>
                {(run) => (
                  <div class="bench-cases">
                    <For each={run().cases}>
                      {(c) => (
                        <div class="bench-case">
                          <button
                            class="bench-case-row"
                            classList={{ 'is-open': expandedCase() === c.name }}
                            onClick={() =>
                              setExpandedCase(expandedCase() === c.name ? null : c.name)
                            }
                          >
                            <Show
                              when={expandedCase() === c.name}
                              fallback={<ChevronRight size={12} />}
                            >
                              <ChevronDown size={12} />
                            </Show>
                            <strong>{c.name}</strong>
                            {caseModeChip(c, def())}
                            <Badge tone={benchCaseBadge(c.status).tone}>
                              {benchCaseBadge(c.status).label}
                            </Badge>
                            <span class="bench-case-meta">
                              {formatDuration(c.duration_ms)}
                              {c.exit_code != null ? ` · exit ${c.exit_code}` : ''}
                            </span>
                            <span class="bench-case-metrics">
                              <For each={Object.entries(c.metrics ?? {})}>
                                {([key, value]) => (
                                  <span class="bench-metric" title={key}>
                                    {key}=<b>{formatMetricValue(value)}</b>
                                  </span>
                                )}
                              </For>
                            </span>
                          </button>
                          <Show when={expandedCase() === c.name}>
                            <div class="bench-case-detail">
                              <Show when={c.error}>
                                <div class="test-run-error">{c.error}</div>
                              </Show>
                              <pre class="bench-case-output">
                                {stripAnsi(c.output_tail ?? '') ||
                                  (c.status === 'running' || c.status === 'pending'
                                    ? '(no output captured yet)'
                                    : '(no output captured)')}
                              </pre>
                            </div>
                          </Show>
                        </div>
                      )}
                    </For>
                  </div>
                )}
              </Show>
              <pre class="test-run-log" ref={logEl} onScroll={onLogScroll}>
                <Show when={bench.state.outputTrimmed}>
                  <span class="test-log-trimmed">[earlier output trimmed]{'\n'}</span>
                </Show>
                {bench.state.output ||
                  (selectedRun() ? '(no output yet)' : 'Run the benchmark to see its output here.')}
              </pre>
            </>
          )}
        </Show>
      </section>
    </div>
  );
}
