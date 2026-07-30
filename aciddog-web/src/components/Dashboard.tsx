import { createMemo, For, onCleanup, onMount, Show } from 'solid-js';
import { Activity, Bot, Gauge, LayoutDashboard, SquareKanban } from 'lucide-solid';
import { Badge, Card, Empty, Grid, Progress, Stat } from '@forge/ui';

import type { SubmanUsageWindow } from '../api/types';
import {
  agentHint,
  agentStateCounts,
  overviewStore,
  resourceBars,
  resourceHints,
  resourceScopeBadge,
  taskBucketTotals,
  totalActiveTasks,
  totalAgents,
  totalDoneTasks,
  workspaceAgentRows,
  workspaceTaskRows,
} from '../state/overview';
import { startUsagePolling, usageAvailable, usageReports } from '../state/subman';

// The app's landing screen: what is running across *every* workspace, plus
// subscription usage. Read-only — rows are click-through into the workspace
// surface that owns the detail. All counting lives in the bridge
// (`/api/overview`) or the store's pure derivations; this file only renders.
export default function Dashboard(props: {
  // Open a workspace's agents page / board.
  onOpenAgents: (workspaceId: string) => void;
  onOpenBoard: (workspaceId: string, boardId?: string) => void;
  onOpenSubscriptions: () => void;
}) {
  const state = overviewStore.state;
  // Only poll while the dashboard is on screen — the bridge shells out to
  // `aciddog-run sessions` for every snapshot.
  onMount(() => {
    overviewStore.start();
    // Shared with the topbar pill; idempotent, 5-minute interval.
    startUsagePolling();
  });
  onCleanup(() => overviewStore.stop());

  const agentRows = createMemo(() => workspaceAgentRows(state));
  const taskRows = createMemo(() => workspaceTaskRows(state));
  const bars = createMemo(() => resourceBars(state));
  const hints = createMemo(() => resourceHints(state));

  const usageTone = (w: SubmanUsageWindow) =>
    w.used_pct >= 90 ? 'danger' : w.used_pct >= 70 ? 'warning' : 'accent';

  return (
    <section class="workspace-index">
      <header class="workspace-index-head">
        <div>
          <span class="eyebrow">Overview</span>
          <h1>Dashboard</h1>
          <p>Everything running across your workspaces, and what it is spending.</p>
        </div>
        <div class="dashboard-mark">
          <LayoutDashboard size={20} strokeWidth={1.5} />
        </div>
      </header>

      <Show
        when={state.workspaces.length > 0 || !state.loaded}
        fallback={
          <Empty title="No workspaces yet">
            Create a workspace from the sidebar to start running agents and tasks here.
          </Empty>
        }
      >
        <Grid class="dashboard-grid">
          {/* --- agents ---------------------------------------------------- */}
          <Card
            title={
              <span class="dashboard-card-title">
                <Bot size={15} strokeWidth={1.5} /> Agents
              </span>
            }
          >
            {/* Not 0 when the runner could not be listed: the headline would
                otherwise state "nothing is running" on no evidence. */}
            <Stat
              label="running"
              value={state.loaded && state.agentsAvailable ? totalAgents(state) : '—'}
            />
            <Show when={state.error}>
              <p class="dashboard-card-error">{state.error}</p>
            </Show>
            <Show
              when={state.agentsAvailable || !state.loaded}
              fallback={<p class="dashboard-muted">{agentHint(state)}</p>}
            >
              <div class="dashboard-chips">
                <For each={agentStateCounts(state.agents)}>
                  {(chip) => (
                    <Badge tone={chip.tone} dot>
                      {chip.label} · {chip.count}
                    </Badge>
                  )}
                </For>
              </div>
              <div class="dashboard-rows">
                <Show
                  when={agentRows().length > 0}
                  fallback={<p class="dashboard-muted">No agent sessions are running.</p>}
                >
                  <For each={agentRows()}>
                    {(row) => (
                      <div
                        class="dashboard-row"
                        classList={{ 'is-link': row.workspaceId !== null }}
                        role={row.workspaceId ? 'button' : undefined}
                        tabIndex={row.workspaceId ? 0 : undefined}
                        onClick={() => row.workspaceId && props.onOpenAgents(row.workspaceId)}
                        onKeyDown={(e) => {
                          if (row.workspaceId && (e.key === 'Enter' || e.key === ' ')) {
                            e.preventDefault();
                            props.onOpenAgents(row.workspaceId);
                          }
                        }}
                      >
                        <span class="dashboard-row-name">{row.name}</span>
                        <span class="dashboard-row-count col-mono">{row.count}</span>
                        <span class="dashboard-chips">
                          <For each={row.states}>
                            {(s) => (
                              <Badge tone={s.tone}>
                                {s.label} · {s.count}
                              </Badge>
                            )}
                          </For>
                        </span>
                      </div>
                    )}
                  </For>
                </Show>
              </div>
            </Show>
          </Card>

          {/* --- tasks ------------------------------------------------------ */}
          <Card
            title={
              <span class="dashboard-card-title">
                <SquareKanban size={15} strokeWidth={1.5} /> Tasks
              </span>
            }
          >
            <Stat label="active" value={state.loaded ? totalActiveTasks(state) : '—'} />
            <Show when={state.error}>
              <p class="dashboard-card-error">{state.error}</p>
            </Show>
            <Show
              when={state.tasks.available || !state.loaded}
              fallback={
                <p class="dashboard-muted">
                  The aciddog-task daemon is not running — task counts are unavailable.
                </p>
              }
            >
              {/* A card's column is its status, so "running" is ambiguous:
                  active is every card outside the done column, split into the
                  buckets below. */}
              <div class="dashboard-chips">
                <For each={taskBucketTotals(state)}>
                  {(bucket) => (
                    <Badge tone={bucketTone(bucket.label)}>
                      {bucket.label} · {bucket.count}
                    </Badge>
                  )}
                </For>
                <span class="dashboard-muted">{totalDoneTasks(state)} done</span>
              </div>
              <div class="dashboard-rows">
                <Show
                  when={taskRows().length > 0}
                  fallback={<p class="dashboard-muted">No boards yet.</p>}
                >
                  <For each={taskRows()}>
                    {(row) => (
                      <div class="dashboard-row-group">
                        <div
                          class="dashboard-row is-link"
                          role="button"
                          tabIndex={0}
                          onClick={() => props.onOpenBoard(row.workspaceId)}
                          onKeyDown={(e) => {
                            if (e.key === 'Enter' || e.key === ' ') {
                              e.preventDefault();
                              props.onOpenBoard(row.workspaceId);
                            }
                          }}
                        >
                          <span class="dashboard-row-name">{row.name}</span>
                          <span class="dashboard-row-count col-mono">{row.active}</span>
                          <span class="dashboard-chips">
                            <Show when={row.blocked > 0}>
                              <Badge tone="warning">blocked · {row.blocked}</Badge>
                            </Show>
                            <Show when={row.queued > 0}>
                              <Badge tone="neutral">queued · {row.queued}</Badge>
                            </Show>
                            <Show when={row.working > 0}>
                              <Badge tone="info">working · {row.working}</Badge>
                            </Show>
                            <Show when={row.waiting > 0}>
                              <Badge tone="neutral">waiting · {row.waiting}</Badge>
                            </Show>
                            <span class="dashboard-muted">{row.done} done</span>
                          </span>
                        </div>
                        {/* Extra boards only: one board is the row itself. */}
                        <Show when={row.boards.length > 1}>
                          <For each={row.boards}>
                            {(board) => (
                              <button
                                class="dashboard-subrow"
                                onClick={() => props.onOpenBoard(row.workspaceId, board.id)}
                              >
                                <span class="dashboard-row-name">{board.name}</span>
                                <span class="dashboard-row-count col-mono">{board.active}</span>
                                <span class="dashboard-muted">{board.done} done</span>
                              </button>
                            )}
                          </For>
                        </Show>
                      </div>
                    )}
                  </For>
                </Show>
              </div>
            </Show>
          </Card>

          {/* --- machine resources ------------------------------------------ */}
          {/* Instantaneous values only: there is no metrics store behind this,
              so no history and no sparklines. Every bar states its basis
              ("host" / "container limit") because the two differ by ~3x and an
              unlabelled gauge reads plausible and wrong. */}
          <Card
            title={
              <span class="dashboard-card-title">
                <Activity size={15} strokeWidth={1.5} /> Resources
              </span>
            }
            action={
              <Show when={resourceScopeBadge(state)}>
                {(scope) => <Badge tone="neutral">{scope()}</Badge>}
              </Show>
            }
          >
            {/* No `Stat` headline, unlike the Agents and Tasks cards beside
                it: there is no single number for "resources", and the obvious
                candidate (CPU) is already the first bar — printing it twice in
                one card reads as a bug. This is the subscription usage card's
                shape instead: bars only. */}
            <Show when={state.error}>
              <p class="dashboard-card-error">{state.error}</p>
            </Show>
            {/* One bar per filesystem, never per mount: `/`, `/home/overseer`
                and `/var/lib/docker` are one filesystem here, and three bars
                would triple-count the same 1.5 TiB. */}
            <div class="dashboard-resources">
              <For each={bars()}>
                {(bar) => (
                  <div class="dashboard-resource" data-resource={bar.key}>
                    <Progress label={bar.label} value={bar.pct} tone={bar.tone} showValue />
                    <span class="dashboard-muted">{bar.detail}</span>
                  </div>
                )}
              </For>
              {/* A metric with no number gets a line saying why, not a 0 % bar
                  — and never a page banner: an unreadable /proc is one gauge
                  missing, not a broken dashboard. */}
              <For each={hints()}>{(hint) => <p class="dashboard-muted">{hint}</p>}</For>
            </div>
          </Card>

          {/* --- subscription usage ----------------------------------------- */}
          <Show when={usageAvailable() && usageReports().length > 0}>
            <For each={usageReports()}>
              {(report) => (
                <Card
                  title={
                    <span class="dashboard-card-title">
                      <Gauge size={15} strokeWidth={1.5} /> {report.provider}/{report.name}
                    </span>
                  }
                  action={
                    <Show when={!report.active}>
                      <Badge tone="neutral">inactive</Badge>
                    </Show>
                  }
                >
                  <div
                    class="dashboard-usage"
                    role="button"
                    tabIndex={0}
                    title="Open Settings → Subscriptions"
                    onClick={() => props.onOpenSubscriptions()}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter' || e.key === ' ') {
                        e.preventDefault();
                        props.onOpenSubscriptions();
                      }
                    }}
                  >
                    <span class="dashboard-muted">{report.plan ?? 'plan unknown'}</span>
                    <Show
                      when={report.ok}
                      fallback={
                        <p class="dashboard-card-error">{report.error ?? 'usage unavailable'}</p>
                      }
                    >
                      <Show
                        when={report.windows.length > 0}
                        fallback={<p class="dashboard-muted">No usage windows reported.</p>}
                      >
                        <For each={report.windows}>
                          {(w) => (
                            <Progress
                              label={w.label}
                              value={Math.min(100, Math.max(0, w.used_pct))}
                              tone={usageTone(w)}
                              showValue
                            />
                          )}
                        </For>
                      </Show>
                    </Show>
                  </div>
                </Card>
              )}
            </For>
          </Show>
        </Grid>
      </Show>
    </section>
  );
}

// Bucket chips reuse the agent-state tones so "blocked"/"working" read the
// same on both cards.
function bucketTone(label: string): 'warning' | 'info' | 'neutral' {
  if (label === 'blocked') return 'warning';
  if (label === 'working') return 'info';
  return 'neutral';
}
