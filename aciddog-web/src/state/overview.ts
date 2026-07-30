// Dashboard state: the container-global snapshot behind `GET /api/overview` —
// live agent sessions and per-board task counts across *every* workspace.
// One module-level store (the subman.ts / taskman.ts pattern), started and
// stopped by its consumers so the bridge's `aciddog-run sessions` shell-out
// never runs for users who stay inside a workspace. There is more than one
// consumer now (the Dashboard and Settings → Subscriptions, which can be
// mounted at the same time), so start()/stop() are refcounted.
//
// Live updates ride the existing forge event socket: session.ts forwards
// `state_changed` / `agent_state` / `task_changed` here (no second socket).
// A 30 s interval backs that up — headless runner-session changes don't all
// publish on the bus.

import { createStore, reconcile } from 'solid-js/store';

import { overview } from '../api/client';
import type {
  OverviewAgent,
  OverviewBoard,
  OverviewResources,
  OverviewSnapshot,
  ResourceScope,
  SubmanAccount,
} from '../api/types';
import { PROVIDERS_FOR_HARNESS } from '../api/types';
import { agentStateBadge, type AgentBadge } from './agentBadge';
import { qualifySubscription, subscriptionKey } from './subscriptions';

export interface OverviewState {
  // A snapshot has landed at least once. The headline stats show a placeholder
  // until it has, rather than a zero that reads as "nothing is running".
  loaded: boolean;
  // Set when the fetch fails; rendered as an inline line inside the cards it
  // feeds, never as a page-level banner.
  error: string | null;
  workspaces: { id: string; name: string }[];
  // The sessions themselves stay a flat list — every derivation here and the
  // subscription badges in Settings read it as one. Whether the bridge could
  // *ask* rides beside it, because an empty list is a real answer and the card
  // may not render "we could not ask" as "nothing is running".
  agents: OverviewAgent[];
  agentsAvailable: boolean;
  // The bridge's reason when agentsAvailable is false; null otherwise.
  agentsUnavailable: string | null;
  tasks: { available: boolean; boards: OverviewBoard[] };
  // CPU/memory/disk of the machine the bridge runs on. Each metric is
  // independently absent — see resourceBars() below.
  resources: OverviewResources;
}

const REFRESH_INTERVAL_MS = 30_000;
const DEBOUNCE_MS = 500;

// An old bridge, or a snapshot that has not landed yet: everything unavailable
// with no reasons, which renders as the plain per-metric fallback text.
//
// A factory, not a constant: `reconcile` mutates the object already in the
// store, so a shared literal would be overwritten by the first snapshot and
// every later fallback would hand out that stale payload instead of blanks.
const noResources = (): OverviewResources => ({
  cpu: null,
  memory: null,
  disks: [],
  unavailable: [],
});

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

// The Agents card's offline line, one for one with resourceHints(): the bridge
// sends the runner's own diagnosis ("'aciddog-run' is not installed"), so it is
// used verbatim, and the generic fallback covers a snapshot that reported
// unavailability with no reason at all.
export function agentHint(state: OverviewState): string | null {
  if (state.agentsAvailable) return null;
  return state.agentsUnavailable ?? 'Live agent sessions are unavailable.';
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

// --- live sessions per subman account ---------------------------------------

export interface SubscriptionAgentCount {
  // Sessions launched with an explicit `--subscription` naming this account.
  explicit: number;
  // Ref-less sessions attributed to this account because it is the active one
  // for their harness's provider (see agentCountsBySubscription).
  activeLogin: number;
  total: number;
}

export interface SubscriptionAgentCounts {
  // Keyed by the qualified `provider/name` ref, i.e. subscriptionKey().
  byKey: Map<string, SubscriptionAgentCount>;
  // Live sessions that cannot be pinned to a single account, counted so a
  // missing badge never silently understates what is running.
  unattributable: number;
}

// Live agent sessions per subman account, for the badge on each row of
// Settings → Subscriptions.
//
// **Ref-less sessions.** A session launched with no `--subscription` (every
// agent *pane* is one: OpenPane carries no subscription field) runs on
// whatever credentials sit in the harness's files right now, so it is counted
// against the *currently active* account of the provider its harness implies —
// `subman switch` swaps those files in place and running harnesses re-read
// them, so the badge is a live statement, not a launch-time one. It is kept as
// a separate `activeLogin` sub-count because attributing is a rule, not an
// observation, and the caller must be able to say which is which.
//
// A ref-less session is only attributable when its harness has exactly one
// candidate provider (claude→claude, codex→openai, copilot→copilot) and that
// provider has an active account. `pi`/`omp` have three candidates each and are
// genuinely unattributable with no ref, as is any session whose account is no
// longer stored or whose bare ref stays ambiguous — those land in
// `unattributable` for the caller to surface as its own line.
export function agentCountsBySubscription(
  agents: OverviewAgent[],
  accounts: SubmanAccount[],
): SubscriptionAgentCounts {
  const known = new Set(accounts.map(subscriptionKey));
  const byKey = new Map<string, SubscriptionAgentCount>();
  let unattributable = 0;

  const bump = (key: string, field: 'explicit' | 'activeLogin') => {
    const entry = byKey.get(key) ?? { explicit: 0, activeLogin: 0, total: 0 };
    entry[field] += 1;
    entry.total += 1;
    byKey.set(key, entry);
  };

  for (const a of agents) {
    const ref = a.subscription ?? '';
    if (ref) {
      // A pre-fix aciddog-run (or a hand-written launch) can still report a
      // bare account name, so normalize before keying on `provider/name`.
      const key = qualifySubscription(ref, a.harness, accounts);
      if (known.has(key)) bump(key, 'explicit');
      else unattributable += 1;
      continue;
    }
    const providers = PROVIDERS_FOR_HARNESS[a.harness] ?? [];
    const active =
      providers.length === 1
        ? accounts.find((acct) => acct.provider === providers[0] && acct.active)
        : undefined;
    if (active) bump(subscriptionKey(active), 'activeLogin');
    else unattributable += 1;
  }
  return { byKey, unattributable };
}

// Badge text for a row's count. Singular matters: "1 agents" on a settings
// row reads as a bug in the number.
export const agentCountLabel = (count: SubscriptionAgentCount): string =>
  `${count.total} ${count.total === 1 ? 'agent' : 'agents'}`;

// The badge's tooltip, spelling out the D3 split so a rule ("counted here
// because this account is active") never reads as an observation.
export function agentCountDetail(count: SubscriptionAgentCount): string {
  const parts: string[] = [];
  if (count.explicit > 0) parts.push(`${count.explicit} launched on this account`);
  if (count.activeLogin > 0) parts.push(`${count.activeLogin} on the active login`);
  return parts.join(' · ');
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

// --- machine resources ------------------------------------------------------

// Binary units, spelled out. The disk figures come from statvfs and the memory
// ones from /proc/meminfo, both of which count in powers of two — labelling
// them "GB" would misstate every number on the card by 7 %.
const BYTE_UNITS = ['B', 'KiB', 'MiB', 'GiB', 'TiB', 'PiB'];

export function formatBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '—';
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < BYTE_UNITS.length - 1) {
    value /= 1024;
    unit += 1;
  }
  // One decimal, with a trailing `.0` dropped: "3.6 TiB", "186.4 GiB", "512 MiB".
  const rounded = Math.round(value * 10) / 10;
  return `${Number.isInteger(rounded) ? rounded : rounded.toFixed(1)} ${BYTE_UNITS[unit]}`;
}

// A quota can be fractional (`cpu.max = 150000 100000` is 1.5 CPUs), so this
// cannot just be an integer with an `s`.
export function formatCores(cores: number): string {
  if (!Number.isFinite(cores) || cores <= 0) return '—';
  const rounded = Math.round(cores * 10) / 10;
  const text = Number.isInteger(rounded) ? String(rounded) : rounded.toFixed(1);
  return `${text} ${rounded === 1 ? 'core' : 'cores'}`;
}

// Which question the number answers. Published on every bar, not just the card
// title: the host and cgroup views of one machine differ ~3x when there are no
// limits, so a percentage with no stated basis reads plausible and wrong.
export function scopeLabel(scope: ResourceScope): string {
  return scope === 'container' ? 'container limit' : 'host';
}

export type ResourceTone = 'accent' | 'warning' | 'danger';

// The same thresholds the subscription usage bars use, so a full disk and a
// spent quota read the same way on the same screen.
export function resourceTone(pct: number): ResourceTone {
  return pct >= 90 ? 'danger' : pct >= 70 ? 'warning' : 'accent';
}

// The bridge already clamps, but this store is also fed by whatever a future or
// older bridge sends, and a bar wider than its track is a rendering bug.
const clampPct = (pct: number): number =>
  Number.isFinite(pct) ? Math.min(100, Math.max(0, pct)) : 0;

export interface ResourceBar {
  // Stable identity for a bar across refreshes, and the hook the Dashboard test
  // uses to find one. Disk rows are keyed by *mount*, not label: the label is a
  // choice among the mounts that collapsed into the row and can change when a
  // different one wins, while the mount is the fact the figures came from.
  key: string;
  label: string;
  // The absolute figures behind the percentage, plus the basis. Rendered as a
  // muted line under the bar — a percentage alone does not say how much room is
  // left in bytes.
  detail: string;
  pct: number;
  tone: ResourceTone;
}

// One bar per metric that reported a number, CPU then memory then one row per
// filesystem. A metric with no number is absent here and shows up in
// resourceHints() instead — never as a 0 % bar, which would read as "idle".
export function resourceBars(state: OverviewState): ResourceBar[] {
  const { cpu, memory, disks } = state.resources;
  const bars: ResourceBar[] = [];
  if (cpu) {
    const pct = clampPct(cpu.used_pct);
    bars.push({
      key: 'cpu',
      label: 'CPU',
      detail: `${formatCores(cpu.cores)} · ${scopeLabel(cpu.scope)}`,
      pct,
      tone: resourceTone(pct),
    });
  }
  if (memory) {
    const pct = clampPct(memory.used_pct);
    bars.push({
      key: 'memory',
      label: 'Memory',
      detail: `${formatBytes(memory.used_bytes)} of ${formatBytes(memory.total_bytes)} · ${scopeLabel(memory.scope)}`,
      pct,
      tone: resourceTone(pct),
    });
  }
  for (const disk of disks) {
    const pct = clampPct(disk.used_pct);
    bars.push({
      key: `disk:${disk.mount}`,
      label: disk.label,
      detail: `${formatBytes(disk.used_bytes)} of ${formatBytes(disk.total_bytes)} · ${disk.fstype}`,
      pct,
      tone: resourceTone(pct),
    });
  }
  return bars;
}

// The card-title badge. Null when CPU and memory disagree about their basis
// (one has a cgroup limit and the other does not) — then only the per-bar
// detail lines can say it without lying about the other metric.
export function resourceScopeBadge(state: OverviewState): string | null {
  const { cpu, memory } = state.resources;
  if (cpu && memory) return cpu.scope === memory.scope ? scopeLabel(cpu.scope) : null;
  if (cpu) return scopeLabel(cpu.scope);
  if (memory) return scopeLabel(memory.scope);
  return null;
}

// One line per metric with no number. The bridge sends a reason for each one it
// could not read, so those are used verbatim; the generic fallback covers a
// snapshot that has not landed yet and a bridge too old to send the block at
// all, neither of which reports reasons.
export function resourceHints(state: OverviewState): string[] {
  const { cpu, memory, disks, unavailable } = state.resources;
  if (unavailable.length > 0) return [...unavailable];
  const generic: string[] = [];
  if (!cpu) generic.push('CPU: unavailable');
  if (!memory) generic.push('Memory: unavailable');
  if (disks.length === 0) generic.push('Disk: unavailable');
  return generic;
}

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
    agentsAvailable: false,
    agentsUnavailable: null,
    tasks: { available: false, boards: [] },
    resources: noResources(),
  });

  let timer: number | undefined;
  let debounce: number | undefined;
  // How many mounted consumers want the snapshot live, not a boolean: the
  // Dashboard and Settings → Subscriptions are mounted at the same time, so a
  // plain flag would let the one that unmounts first stop the other's polling.
  let consumers = 0;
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
      // One block on the wire, flattened: the sessions keep their own key so
      // reconcile can diff them, and the availability it came with rides beside
      // them rather than nesting the list a level deeper for every reader.
      const agents = snap.agents ?? { available: false, sessions: [], unavailable: null };
      setState('agents', reconcile(agents.sessions ?? [], { key: 'pid' }));
      setState({
        agentsAvailable: agents.available,
        agentsUnavailable: agents.unavailable ?? null,
      });
      setState('tasks', reconcile(snap.tasks ?? { available: false, boards: [] }, { key: 'id' }));
      // Reconciled whole: the block has no id, and its rows are keyed by mount
      // rather than the `id` the other three use.
      setState('resources', reconcile(snap.resources ?? noResources(), { key: 'mount' }));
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
    if (consumers === 0 || debounce != null) return;
    debounce = window.setTimeout(() => {
      debounce = undefined;
      void refresh();
    }, DEBOUNCE_MS);
  }

  // Called from a consumer's onMount (the Dashboard, Settings →
  // Subscriptions). The poll starts on the 0→1 edge; later starts only take a
  // reference, so a second consumer never doubles the shell-out.
  function start(): void {
    consumers += 1;
    if (consumers > 1) return;
    void refresh();
    timer = window.setInterval(() => void refresh(), REFRESH_INTERVAL_MS);
  }

  // Called from a consumer's onCleanup: the snapshot costs a shell-out, so it
  // must not keep refreshing once nothing is showing it — but it must keep
  // refreshing while another consumer still is.
  function stop(): void {
    consumers = Math.max(0, consumers - 1);
    if (consumers > 0) return;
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
