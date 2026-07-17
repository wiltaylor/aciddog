// The workspace Tests section: long-running test suites (workspace.wcl `test`
// blocks) with on-demand runs, a live-streaming log for the selected run and
// a per-test run history. Definitions ride on the state snapshot
// (Workspace.tests); runs/output come from the tests store (bus events +
// cursor-polled /api/test/output). Layout model: the chatlogs two-pane reader.

import { createEffect, createMemo, createSignal, For, on, onCleanup, Show } from 'solid-js';
import { Badge, Button } from '@forge/ui';
import {
  Box,
  FlaskConical,
  GitBranch,
  Play,
  Settings as SettingsIcon,
  Square,
  X,
} from 'lucide-solid';

import type { SessionStore } from '../../state/session';
import { formatDuration, testRunBadge, testsStore } from '../../state/tests';
import type { TestDef, TestRun } from '../../api/types';

export default function WorkspaceTests(props: {
  session: SessionStore;
  onOpenSettings?: () => void;
}) {
  const state = props.session.state;
  const tests = testsStore;

  const defs = createMemo<TestDef[]>(
    () => state.workspaces.find((w) => w.id === state.activeWorkspaceId)?.tests ?? [],
  );

  const [selectedTest, setSelectedTest] = createSignal<string | null>(null);
  // Keep a valid selection as defs load/change (first def by default).
  createEffect(() => {
    const names = defs().map((d) => d.name);
    const current = selectedTest();
    if (current && names.includes(current)) return;
    setSelectedTest(names[0] ?? null);
  });

  const selectedDef = createMemo(() => defs().find((d) => d.name === selectedTest()) ?? null);
  const testHistory = createMemo(() => tests.state.runs.filter((r) => r.test === selectedTest()));
  const selectedRun = createMemo(
    () => tests.state.runs.find((r) => r.id === tests.state.selectedRunId) ?? null,
  );

  // Selecting a test focuses its newest run's output.
  const selectTest = (name: string) => {
    setSelectedTest(name);
    const newest = tests.state.runs.find((r) => r.test === name);
    tests.selectRun(newest?.id ?? null);
  };
  // Runs land async (events); adopt the newest run when none is selected.
  createEffect(() => {
    if (tests.state.selectedRunId) return;
    const newest = testHistory()[0];
    if (newest) tests.selectRun(newest.id);
  });

  // Belt and braces for long runs: poll the output cursor while the selected
  // run is live, so the log stays current even if bus events drop.
  const poll = window.setInterval(() => {
    if (selectedRun()?.status === 'running') void tests.fetchOutput();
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
      () => tests.state.output,
      () => {
        if (logEl && pinned) logEl.scrollTop = logEl.scrollHeight;
      },
    ),
  );

  const runNow = (name: string) => void tests.run(name);
  const cancelRun = (run: TestRun) => void tests.cancel(run.id);

  const startedLabel = (run: TestRun) => new Date(run.started_at * 1000).toLocaleString();

  const runButton = (def: TestDef) => {
    const active = tests.activeRun(def.name);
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
            <div class="eyebrow">Workspace suites</div>
            <h2>Tests</h2>
          </div>
          <button
            title="Manage test definitions"
            aria-label="Manage test definitions"
            onClick={() => props.onOpenSettings?.()}
          >
            <SettingsIcon size={14} />
          </button>
        </header>
        <Show
          when={defs().length}
          fallback={
            <div class="workspace-empty">
              <FlaskConical size={28} />
              <strong>No tests defined</strong>
              <span>
                Define long-running suites (e.g. <code>just e2e</code>) in workspace settings.
              </span>
              <Button size="sm" variant="secondary" onClick={() => props.onOpenSettings?.()}>
                <SettingsIcon size={13} /> Manage tests
              </Button>
            </div>
          }
        >
          <For each={defs()}>
            {(def) => {
              const last = createMemo(() => tests.lastRun(def.name));
              return (
                <div
                  class="test-row"
                  classList={{ 'is-active': selectedTest() === def.name }}
                  role="button"
                  tabIndex={0}
                  onClick={() => selectTest(def.name)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault();
                      selectTest(def.name);
                    }
                  }}
                >
                  <div class="test-row-main">
                    <strong>{def.name}</strong>
                    <code title={def.command}>{def.command}</code>
                    <div class="test-row-chips">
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
                            <small>{formatDuration(run().duration_ms)}</small>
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
        <Show when={tests.state.error}>
          <div class="workspace-inline-error">
            <span>{tests.state.error}</span>
            <button
              type="button"
              class="workspace-inline-error-dismiss"
              aria-label="Dismiss error"
              onClick={() => tests.clearError()}
            >
              <X size={13} />
            </button>
          </div>
        </Show>
        <Show
          when={selectedDef()}
          fallback={
            <div class="tests-blank">
              <FlaskConical size={28} />
              <span>Select a test</span>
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
                  when={testHistory().length}
                  fallback={<span class="test-history-empty">No runs yet.</span>}
                >
                  <For each={testHistory()}>
                    {(run) => (
                      <button
                        class="test-history-row"
                        classList={{ 'is-active': tests.state.selectedRunId === run.id }}
                        onClick={() => tests.selectRun(run.id)}
                      >
                        <span class={`test-history-dot is-${run.status}`} />
                        <span class="test-history-when">{startedLabel(run)}</span>
                        <span class="test-history-meta">
                          {formatDuration(run.duration_ms)}
                          {run.exit_code != null ? ` · exit ${run.exit_code}` : ''}
                        </span>
                      </button>
                    )}
                  </For>
                </Show>
              </div>
              <Show when={selectedRun()?.error}>
                <div class="test-run-error">{selectedRun()!.error}</div>
              </Show>
              <pre class="test-run-log" ref={logEl} onScroll={onLogScroll}>
                <Show when={tests.state.outputTrimmed}>
                  <span class="test-log-trimmed">[earlier output trimmed]{'\n'}</span>
                </Show>
                {tests.state.output ||
                  (selectedRun() ? '(no output yet)' : 'Run the test to see its output here.')}
              </pre>
            </>
          )}
        </Show>
      </section>
    </div>
  );
}
