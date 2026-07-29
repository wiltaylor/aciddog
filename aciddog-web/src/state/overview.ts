// Dashboard state: the container-global snapshot behind `GET /api/overview` —
// live agent sessions and per-board task counts across *every* workspace.
// One module-level store (the subman.ts / taskman.ts pattern), started and
// stopped by the Dashboard component so the bridge's `aciddog-run sessions`
// shell-out never runs for users who stay inside a workspace.
//
// Live updates ride the existing forge event socket: session.ts forwards
// `state_changed` / `agent_state` / `task_changed` here (no second socket).
// A 30 s interval backs that up — headless runner-session changes don't all
// publish on the bus.

import { createStore, reconcile } from 'solid-js/store';

import { overview } from '../api/client';
import type { OverviewAgent, OverviewBoard, OverviewSnapshot } from '../api/types';
import { agentStateBadge, type AgentBadge } from './agentBadge';

export interface OverviewState {
  // A snapshot has landed at least once. The headline stats show a placeholder
  // until it has, rather than a zero that reads as "nothing is running".
  loaded: boolean;
  // Set when the fetch fails; rendered as an inline line inside the cards it
  // feeds, never as a page-level banner.
  error: string | null;
  workspaces: { id: string; name: string }[];
  agents: OverviewAgent[];
  tasks: { available: boolean; boards: OverviewBoard[] };
}

const REFRESH_INTERVAL_MS = 30_000;
const DEBOUNCE_MS = 500;

// --- pure derivations (unit-tested; the components stay presentational) ------

// Live-state chips for a set of sessions, most-common first then by label so
// the order is stable across refreshes. Unreported states group as 'unknown'.
export function agentStateCounts(agents: OverviewAgent[]): (AgentBadge & { count: number })[] {
  const counts = new Map<string, number>();
  for (const a of agents) {
    const key = a.state ?? 'unknown';
    counts.set(key, (counts.get(key) ?? 0) + 1);
  }
  return [...counts.entries()]
    .map(([state, count]) => ({
      ...(agentStateBadge(state) ?? { label: state, tone: 'neutral' as const }),
      count,
    }))
    .sort((a, b) => b.count - a.count || a.label.localeCompare(b.label));
}

export interface AgentRow {
  // null = sessions running outside every workspace root.
  workspaceId: string | null;
  name: string;
  count: number;
  states: (AgentBadge & { count: number })[];
}

// One row per workspace that has at least one live session, in snapshot order,
// with sessions outside every workspace root grouped into a trailing row.
export function workspaceAgentRows(state: OverviewState): AgentRow[] {
  const rows: AgentRow[] = [];
  for (const ws of state.workspaces) {
    const mine = state.agents.filter((a) => a.workspace_id === ws.id);
    if (mine.length === 0) continue;
    rows.push({
      workspaceId: ws.id,
      name: ws.name,
      count: mine.length,
      states: agentStateCounts(mine),
    });
  }
  const known = new Set(state.workspaces.map((w) => w.id));
  const orphans = state.agents.filter((a) => !a.workspace_id || !known.has(a.workspace_id));
  if (orphans.length > 0) {
    rows.push({
      workspaceId: null,
      name: 'outside a workspace',
      count: orphans.length,
      states: agentStateCounts(orphans),
    });
  }
  return rows;
}

export interface TaskRow {
  workspaceId: string;
  name: string;
  active: number;
  done: number;
  blocked: number;
  queued: number;
  working: number;
  waiting: number;
  // Every board of this workspace; rendered as sub-lines when there is more
  // than one.
  boards: OverviewBoard[];
}

// One row per workspace with at least one board, aggregating all of its
// boards. Boards whose workspace is gone (or that belong to none) are dropped —
// the row would have nothing to navigate to.
export function workspaceTaskRows(state: OverviewState): TaskRow[] {
  const rows: TaskRow[] = [];
  for (const ws of state.workspaces) {
    const boards = state.tasks.boards.filter((b) => b.workspace === ws.id);
    if (boards.length === 0) continue;
    rows.push({
      workspaceId: ws.id,
      name: ws.name,
      active: sum(boards, 'active'),
      done: sum(boards, 'done'),
      blocked: sum(boards, 'blocked'),
      queued: sum(boards, 'queued'),
      working: sum(boards, 'working'),
      waiting: sum(boards, 'waiting'),
      // Default board (id == workspace id) first, then by name.
      boards: [...boards].sort(
        (a, b) => Number(b.id === ws.id) - Number(a.id === ws.id) || a.name.localeCompare(b.name),
      ),
    });
  }
  return rows;
}

const sum = (boards: OverviewBoard[], key: keyof OverviewBoard): number =>
  boards.reduce((total, b) => total + (b[key] as number), 0);

// Card headlines.
export const totalAgents = (state: OverviewState): number => state.agents.length;
export const totalActiveTasks = (state: OverviewState): number => sum(state.tasks.boards, 'active');
export const totalDoneTasks = (state: OverviewState): number => sum(state.tasks.boards, 'done');

// The four active buckets across every board, in the priority order the bridge
// applies them (so the chips read the same way the bucketing works).
export function taskBucketTotals(state: OverviewState): { label: string; count: number }[] {
  return [
    { label: 'blocked', count: sum(state.tasks.boards, 'blocked') },
    { label: 'queued', count: sum(state.tasks.boards, 'queued') },
    { label: 'working', count: sum(state.tasks.boards, 'working') },
    { label: 'waiting', count: sum(state.tasks.boards, 'waiting') },
  ];
}

// --- the store --------------------------------------------------------------

export function createOverviewStore() {
  const [state, setState] = createStore<OverviewState>({
    loaded: false,
    error: null,
    workspaces: [],
    agents: [],
    tasks: { available: false, boards: [] },
  });

  let timer: number | undefined;
  let debounce: number | undefined;
  let started = false;
  let inFlight = false;
  let pending = false;

  async function refresh(): Promise<void> {
    if (inFlight) {
      pending = true;
      return;
    }
    inFlight = true;
    try {
      const snap: OverviewSnapshot = await overview();
      // reconcile, not a wholesale set: this runs on every background event,
      // and fresh proxies for a byte-identical payload would re-notify every
      // memo derived from it.
      setState('workspaces', reconcile(snap.workspaces ?? [], { key: 'id' }));
      setState('agents', reconcile(snap.agents ?? [], { key: 'pid' }));
      setState('tasks', reconcile(snap.tasks ?? { available: false, boards: [] }, { key: 'id' }));
      setState({ loaded: true, error: null });
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      // A 401 is the app shell's problem (it drops to the login screen); a
      // banner here would outlive the re-login, this store being a singleton.
      if (!message.includes('unauthorized')) setState('error', message);
    } finally {
      inFlight = false;
      if (pending) {
        pending = false;
        void refresh();
      }
    }
  }

  // Coalesce event bursts (a multi-step mutation publishes several) into one
  // round trip.
  function scheduleRefresh(): void {
    if (!started || debounce != null) return;
    debounce = window.setTimeout(() => {
      debounce = undefined;
      void refresh();
    }, DEBOUNCE_MS);
  }

  // Called from the Dashboard's onMount. Idempotent.
  function start(): void {
    if (started) return;
    started = true;
    void refresh();
    timer = window.setInterval(() => void refresh(), REFRESH_INTERVAL_MS);
  }

  // Called from the Dashboard's onCleanup: the snapshot costs a shell-out, so
  // it must not keep refreshing for a user working inside a workspace.
  function stop(): void {
    started = false;
    if (timer != null) {
      clearInterval(timer);
      timer = undefined;
    }
    if (debounce != null) {
      clearTimeout(debounce);
      debounce = undefined;
    }
  }

  // No clearError(): the inline card line is not dismissable on purpose. It
  // states what the cards next to it are showing (stale data), so it must
  // stand until a refresh actually succeeds — which clears it, 30 s later at
  // the latest.
  return { state, start, stop, refresh, scheduleRefresh };
}

export type OverviewStore = ReturnType<typeof createOverviewStore>;

// The app-wide instance (one dashboard, but session.ts forwards events to it).
export const overviewStore = createOverviewStore();
