// Shapes returned by the bridge's session API (GET /api/state and friends).
// The bridge owns the model; these mirror bridge/src/sessions/mod.rs.

export type PaneKind = 'terminal' | 'desktop' | 'web' | 'files';

export interface Workspace {
  id: string;
  // Drives the workspace's X display :N (websockify ?token).
  number: number;
  name: string;
  // Root directory: default cwd for terminals/agents and the target of
  // workspace-scope package deploys.
  root: string;
  // Git repos declared in workspace.wcl (checkouts under the root).
  repos: RepoDef[];
  // Packages declared in workspace.wcl — desired state, converged by the
  // bridge's package sync.
  packages: PackageDecl[];
  // Test definitions declared in workspace.wcl (the Tests section).
  tests: TestDef[];
  // Cron job definitions declared in workspace.wcl (settings section).
  crons: CronDef[];
  // Last cron run outcome per job (live state; resets on bridge restart).
  cron_runs?: CronRunStatus[];
  // Names of leader agent definitions (sidebar entries above Boards).
  leaders: string[];
  // Last package-sync outcome (live state; how boot-sync failures surface).
  pkg_sync?: PkgSyncStatus | null;
}

// A package declared in workspace.wcl (bridge-owned `package` block).
export interface PackageDecl {
  name: string;
  repo?: string | null;
  version?: string | null;
  // Deploy into this workspace repo's checkout (default: workspace root).
  into?: string | null;
  // With `into`: also deploy into each of the repo's worktrees.
  worktrees: boolean;
  // Hide deployed files from git status via the repo's info/exclude.
  git_exclude: boolean;
}

export interface PkgSyncStatus {
  status: 'syncing' | 'ok' | 'error';
  error?: string | null;
  // Unix seconds of the last transition.
  at: number;
}

// A git repo declared in the workspace's workspace.wcl (bridge-owned).
// `credential` names a stored git credential — never secret material.
export interface RepoDef {
  name: string;
  url: string;
  credential?: string | null;
}

export interface Tab {
  id: string;
  workspace_id: string;
  name: string;
  // Server-side focus hint; client selection (activePaneId) wins when set.
  focused_pane_id?: string;
}

// Live agent states reported by aciddog-run.
// 'auth' is latched: the harness can't reach its provider (expired login,
// rejected key, exhausted credit) and no harness signal clears it — only the
// user, by typing at the terminal or via /api/workspace/agent/clear_auth.
export type AgentState = 'idle' | 'working' | 'blocked' | 'waiting_subagents' | 'error' | 'auth';

export interface Pane {
  id: string;
  workspace_id: string;
  tab_id: string;
  kind: PaneKind;
  title: string;
  cwd?: string; // terminal/files
  url?: string; // web
  agent?: string; // harness name when the pane runs `aciddog-run run <harness>`
  // Agent-definition name of the session the pane hosts (`run --agent-name`);
  // the pane title. Absent for untagged sessions and plain harness panes.
  agent_name?: string | null;
  agent_state?: AgentState;
  agent_session_pid?: number;
  // Session metadata from the agent monitor's session.info fetch: the
  // `--model` and `--subscription` the session runs with (header badges).
  agent_model?: string | null;
  agent_subscription?: string | null;
}

export interface RunnerSession {
  pid: number;
  harness: string;
  cwd: string;
  started_at: string;
  // `run --model`; null = the harness default.
  model?: string | null;
  // subman account from `run --subscription`; null = the active login.
  subscription?: string | null;
  // Workspace agent-definition tag (`aciddog-run run --agent-name`).
  agent_name?: string | null;
  pinned: boolean;
  mail_worker: boolean;
  // Dedicated chat-participant instance, and the chat it serves. One per open
  // chat; it holds no mailbox/task identity.
  chat?: boolean;
  chat_id?: string | null;
  state: AgentState | null;
  attachments: number | null;
}

// An agent definition from the workspace's workspace.wcl (bridge-owned).
// Instances are aciddog-run sessions spawned headless from a definition.
export interface AgentDef {
  name: string;
  harness: string;
  model?: string | null;
  prompt?: string | null;
  system_prompt?: string | null;
  system_prompt_mode?: SystemPromptMode | null;
  // subman account instances run under; null = the globally active one.
  subscription?: string | null;
  vaults: VaultGrant[];
  // Harness tool ids disabled for instances (from the harness's catalog).
  disabled_tools?: string[];
  remotes?: RemoteGrant[];
  // aciddog bridge-API grant ("meta agent"). Absent/null = no API access;
  // instances of a granted definition are spawned with $ACIDDOG_TOKEN and
  // $ACIDDOG_URL, and the bridge enforces the scope on every call.
  api?: ApiGrant | null;
  pinned: boolean;
  // Task launches default to the task worktree; false starts in repo main.
  task_worktree?: boolean;
  // Persistent task-daemon mailbox (mail-addressable, mail-woken); default
  // true. False = unaddressable, never mail-woken.
  mailbox?: boolean;
  // Leader agents get a workspace sidebar entry that opens their instance.
  leader?: boolean;
}

// How far a definition's aciddog-API grant reaches: only the workspace it
// lives in, or the whole installation.
export type ApiScope = 'workspace' | 'global';

export interface ApiGrant {
  scope: ApiScope;
}

export interface RemoteGrant {
  machine: string;
  elevation: boolean;
  interactive: boolean;
  blocked_commands: string[];
}

export interface RemoteMachine {
  id: string;
  name: string;
  display_name: string;
  kind: 'native' | 'ssh';
  approved: boolean;
  online: boolean;
  elevation_online: boolean;
  public_key?: string | null;
  blocked_commands: string[];
  created_at: string;
  last_seen_at?: string | null;
}

export interface ScriptDef {
  name: string;
  command: string;
  timeout_secs?: number;
  // Give the script a task-daemon mailbox: each incoming message runs the
  // command once (ACIDDOG_MAIL_* env), acked on exit 0.
  mailbox?: boolean;
}

// A long-running test suite declared in workspace.wcl (bridge-owned `test`
// block). The command runs on the host in the repo's main checkout.
export interface TestDef {
  name: string;
  // Free-form shell, usually a justfile recipe ("just e2e").
  command: string;
  // Workspace repo whose main checkout is the cwd; absent = workspace root.
  repo?: string | null;
  // Relative subdir inside the cwd.
  dir?: string | null;
  timeout_secs?: number;
  // Extra "KEY=VALUE" pairs exported before the command runs.
  env?: string[];
}

// A scheduled job declared in workspace.wcl (bridge-owned `cron` block).
// Exactly one trigger (schedule | every) and one action (script | mail |
// ticket); the bridge's scheduler ticks per minute against local time.
export interface CronDef {
  name: string;
  // 5-field cron expression (minute hour dom month dow).
  schedule?: string | null;
  // Simple interval: "<n>m" | "<n>h" | "<n>d".
  every?: string | null;
  // Workspace script definition to run (by name).
  script?: string | null;
  // Task-daemon mail to send (to: "user" or a mailbox definition name).
  mail?: { to: string; body: string } | null;
  // Kanban ticket to create; board/column default to the workspace's
  // default board and its first column.
  ticket?: {
    title: string;
    description?: string;
    column?: string | null;
    board?: string | null;
  } | null;
  enabled: boolean;
}

// A cron job's last-run outcome (live state on the snapshot).
export interface CronRunStatus {
  name: string;
  status: 'ok' | 'error';
  message?: string | null;
  // Unix seconds of the run's completion.
  at: number;
}

export type TestRunStatus = 'running' | 'passed' | 'failed' | 'error' | 'timeout' | 'cancelled';

// One test run (bridge-owned; persisted history + live runs).
export interface TestRun {
  id: string;
  workspace_id: string;
  test: string;
  status: TestRunStatus;
  exit_code?: number | null;
  // Unix seconds.
  started_at: number;
  finished_at?: number | null;
  duration_ms?: number | null;
  // Bounded output kept on finished runs; live output streams separately.
  output_tail?: string;
  error?: string | null;
}

export interface VaultGrant {
  vault: string;
  access: 'read' | 'write';
}
export interface MemoryVault {
  id: string;
  name: string;
  scope: 'global' | 'workspace';
  workspace?: string | null;
  path: string;
}

// --- vault contents (the graph viewer) ------------------------------------
// Mirrors aciddog-memory's `Node`/`Link` wire types. Links are directed and
// carry a relation; a node is identified by its name, which is unique per
// vault and is therefore also what links refer to.
export interface MemoryNode {
  id: string;
  name: string;
  content: string;
  created_at: string;
  updated_at: string;
}
export interface MemoryLink {
  source: string;
  relation: string;
  target: string;
}
// A whole vault in one fetch — isolated nodes and disjoint components
// included, which `traverse` structurally cannot show.
export interface MemoryGraph {
  vault: string;
  nodes: MemoryNode[];
  links: MemoryLink[];
}
export interface MemorySearchHit {
  vault: string;
  node: MemoryNode;
  score: number;
  lexical_score: number | null;
  semantic_score: number | null;
}

export interface WorkspaceAgentsResponse {
  defs: AgentDef[];
  scripts: ScriptDef[];
  sessions: RunnerSession[];
}

export type SplitDir = 'row' | 'col';
export type SplitPosition = 'before' | 'after';

// A tab's split tree. Split ids are server-assigned and stable, so ratio
// updates address a split robustly while the tree changes around it.
export type LayoutNode =
  | { type: 'split'; id: number; dir: SplitDir; ratio: number; a: LayoutNode; b: LayoutNode }
  | { type: 'leaf'; pane_id: string };

export interface BridgeState {
  workspaces: Workspace[];
  tabs: Tab[];
  panes: Pane[];
  layouts: Record<string, LayoutNode>; // keyed by tab id
}

export interface FsEntry {
  name: string;
  type: 'dir' | 'file';
  size: number;
}

export interface FsList {
  path: string;
  entries: FsEntry[];
  // Set when the listing was clipped at the server's entry cap.
  truncated?: boolean;
}

export interface FsRead {
  path: string;
  content: string | null;
  truncated: boolean;
  binary: boolean;
}

export interface GitFile {
  path: string;
  status: string;
  staged: boolean;
}

export interface GitStatus {
  is_repo: boolean;
  root: string | null;
  files: GitFile[];
}

// --- workspace git repos + worktrees (bridge /api/repo/*, /api/gitcred/*) ---

export type GitCredentialKind = 'ssh_key' | 'user_pass' | 'github_token';

// Everything except the secret — list responses never carry secret material.
export interface GitCredential {
  name: string;
  kind: GitCredentialKind;
  username?: string | null;
  label?: string | null;
  created_at: number; // unix seconds
}

export interface WorkspaceRepo {
  name: string;
  url: string;
  credential?: string | null;
  cloned: boolean;
}

// One checkout of a repo: the main clone or a worktree under .tree/.
export interface RepoCheckout {
  kind: 'main' | 'worktree';
  name: string;
  path: string;
  branch: string | null;
  head: string;
  dirty: boolean;
  ahead: number | null;
  behind: number | null;
  // What ahead/behind was measured against.
  base: 'upstream' | 'default';
}

export interface RepoInfo {
  default_branch: string;
  checkouts: RepoCheckout[];
}

// Branch-vs-default status: committed + working-tree changes since the merge
// base with the default branch, plus untracked files.
export interface GitBranchStatus {
  is_repo: boolean;
  base_branch: string | null;
  merge_base?: string;
  ahead?: number;
  behind?: number;
  files: { path: string; status: string }[];
}

// --- aciddog-pkg (Settings → Packages) --------------------------------------
// Shapes mirror aciddog-pkg's `--json` output, passed through by the bridge.

export interface HarnessStatus {
  harness: string;
  detected: boolean;
  binary: string | null;
  system_managed: boolean;
  version: string | null;
  // Toggleable-tool catalog: discovered at runtime when available, static
  // fallback otherwise.
  tools: HarnessTool[];
  // When the tool list was discovered from the live harness; null = static.
  tools_discovered_at?: string | null;
  system_prompt_modes: SystemPromptMode[];
}

export type SystemPromptMode = 'append' | 'replace';

export interface HarnessPromptDefault {
  harness: string;
  prompt: string;
  mode: SystemPromptMode;
}

export interface HarnessTool {
  id: string;
  label: string;
  description: string;
}

export interface PkgRepo {
  name: string;
  url: string;
  // Bridge-side git credential assignment (gitcred name; https repos only).
  credential?: string | null;
  // Read-only (the container's built-in repo): can't be removed or authored.
  readonly?: boolean;
}

export interface AvailablePackage {
  repo: string;
  name: string;
  external: boolean;
}

export interface InstalledPackage {
  name: string;
  version: string;
  rev: string;
  deployed: string[]; // harness names; empty = not deployed
}

export interface PackageInfo {
  name: string;
  version: string;
  description: string;
  repo: string;
  rev: string;
  skills: string[];
  agents: string[];
  commands: string[];
  mcps: string[];
  hooks: string[];
  settings: string[];
  polyfills: string[];
  depends: { pkg: string; version: string | null }[];
}

// --- aciddog-subman (Settings → Subscriptions) -------------------------------
// Shapes mirror aciddog-subman's `--json` output, passed through by the bridge.

export type SubmanProvider = 'claude' | 'copilot' | 'openai' | 'zai';

export const SUBMAN_PROVIDERS: SubmanProvider[] = ['claude', 'copilot', 'openai', 'zai'];

// Providers whose login is an interactive terminal flow (zai takes an API key).
export const SUBMAN_LOGIN_PROVIDERS: SubmanProvider[] = ['claude', 'copilot', 'openai'];

// Providers whose harness has a /model picker to scrape (mirrors the
// bridge's DISCOVER_PROVIDERS). Copilot has no per-session credential
// isolation, so its discovery only works on the active account.
export const SUBMAN_DISCOVER_PROVIDERS: SubmanProvider[] = ['claude', 'openai', 'copilot'];

// provider → harnesses that can run its subscriptions (mirrors the bridge's
// HARNESSES_FOR_PROVIDER / subman's capability map). zai has no CLI of its
// own, but pi/omp can consume its API key. Copilot stays 1:1 with its CLI.
export const HARNESSES_FOR_PROVIDER: Record<SubmanProvider, string[]> = {
  claude: ['claude', 'pi', 'omp'],
  copilot: ['copilot'],
  openai: ['codex', 'pi', 'omp'],
  zai: ['pi', 'omp'],
};

// Derived reverse map: the providers whose subscriptions a harness can run.
export const PROVIDERS_FOR_HARNESS: Record<string, SubmanProvider[]> = (() => {
  const out: Record<string, SubmanProvider[]> = {};
  for (const provider of SUBMAN_PROVIDERS) {
    for (const harness of HARNESSES_FOR_PROVIDER[provider]) {
      (out[harness] ??= []).push(provider);
    }
  }
  return out;
})();

// The harness whose native credentials a provider's snapshot stores (always
// kept enabled). zai has none: its API key lives only in the snapshot, so
// no harness is locked on and none are enabled by default.
export const HOME_HARNESS: Record<SubmanProvider, string | undefined> = {
  claude: 'claude',
  copilot: 'copilot',
  openai: 'codex',
  zai: undefined,
};

export interface SubmanAccount {
  provider: SubmanProvider;
  name: string;
  active: boolean;
  label: string | null;
  plan: string | null;
  // Models this subscription carries (editable; feeds agent-def dropdowns).
  models: string[];
  // Harnesses this subscription is enabled for (home harness always
  // included). Optional so the UI tolerates an older subman CLI.
  harnesses?: string[];
  created_at: string;
  last_used_at: string;
}

// The harnesses an account is enabled for, defaulting to the provider's
// home harness when the CLI predates the field.
export function accountHarnesses(a: SubmanAccount): string[] {
  if (a.harnesses?.length) return a.harnesses;
  const home = HOME_HARNESS[a.provider];
  return home ? [home] : [];
}

export interface SubmanUsageWindow {
  label: string;
  used_pct: number;
  resets_at: string | null;
}

export interface SubmanUsageReport {
  provider: SubmanProvider;
  name: string;
  // Whether this account is the provider's active one (reports cover every
  // account; the topbar pill shows active ones only).
  active: boolean;
  ok: boolean;
  plan: string | null;
  windows: SubmanUsageWindow[];
  error: string | null;
  fetched_at: string;
}

// --- dashboard overview (GET /api/overview) ----------------------------------
// The one container-global snapshot: every workspace, every live aciddog-run
// session, and per-board task counts. Mirrors bridge/src/overview.rs.

export interface OverviewWorkspace {
  id: string;
  name: string;
}

export interface OverviewAgent {
  // The workspace whose root contains the session's cwd; null when it runs
  // outside every workspace.
  workspace_id: string | null;
  pid: number;
  harness: string;
  agent_name: string | null;
  state: AgentState | null;
  pinned: boolean;
  mail_worker: boolean;
  chat: boolean;
  cwd: string;
  // The subman account the session was launched on, as the qualified
  // `provider/name` ref aciddog-run resolved at spawn; null when it carried no
  // `--subscription` and so runs on whatever account is globally active.
  // Optional so an older bridge (which omits the field) still parses.
  subscription?: string | null;
}

// Per-board counts. `active` = cards outside the board's done column and
// equals blocked + queued + working + waiting; `done` is counted separately.
export interface OverviewBoard {
  id: string;
  workspace: string;
  name: string;
  active: number;
  done: number;
  blocked: number;
  queued: number;
  working: number;
  waiting: number;
}

export interface OverviewTasks {
  // False when the task daemon is unreachable (the card shows the offline
  // hint; the route still answers 200).
  available: boolean;
  boards: OverviewBoard[];
}

// Live sessions, with the same shape as OverviewTasks and for the same reason:
// an empty list is a real answer ("nothing is running"), so "we could not ask
// aciddog-run" needs a flag of its own — plus the reason, which is what the
// resources block carries per metric.
export interface OverviewAgents {
  // False when aciddog-run is not installed or would not answer. The route
  // still answers 200.
  available: boolean;
  sessions: OverviewAgent[];
  // Why, when `available` is false; null while available.
  unavailable: string | null;
}

// Which basis a resource percentage is measured against. It is on the wire
// because the two answers differ by ~3x on a machine with no cgroup limits, so
// the card has to say which question it is answering (bridge overview/resources.rs).
export type ResourceScope = 'host' | 'container';

export interface ResourceCpuUsage {
  used_pct: number;
  // Whole CPUs the percentage is measured against — the host's core count or
  // the cgroup quota, which can be fractional (`cpu.max = 150000 100000`).
  cores: number;
  scope: ResourceScope;
}

export interface ResourceMemUsage {
  used_bytes: number;
  total_bytes: number;
  used_pct: number;
  scope: ResourceScope;
}

export interface ResourceDiskUsage {
  // The mount this filesystem is named after on the card; every other mount of
  // the same filesystem has already been collapsed into this row.
  label: string;
  mount: string;
  fstype: string;
  used_bytes: number;
  total_bytes: number;
  used_pct: number;
}

// Machine CPU/memory/disk. Always present, but each metric is independently
// absent (`null` / empty) with its reason in `unavailable` — an unreadable
// /proc must not blank the Agents and Tasks cards or fail the route.
export interface OverviewResources {
  cpu: ResourceCpuUsage | null;
  memory: ResourceMemUsage | null;
  disks: ResourceDiskUsage[];
  unavailable: string[];
}

export interface OverviewSnapshot {
  workspaces: OverviewWorkspace[];
  agents: OverviewAgents;
  tasks: OverviewTasks;
  resources: OverviewResources;
}

// --- aciddog-task (per-workspace boards) --------------------------------------
// Shapes mirror aciddog-task's daemon model (aciddog-task/src/model.rs),
// proxied by the bridge's /api/task/* routes. A workspace has one *default*
// board (board id == workspace id) plus any number of extra boards (b-… ids),
// each with its own columns/flow.

export interface TaskBoardMeta {
  id: string;
  workspace: string;
  name: string;
  created_at: string;
}

export type TaskAgentStatus = 'online' | 'offline';

export interface TaskAgent {
  id: string;
  name: string;
  definition?: string | null;
  mailbox_status?: 'active' | 'archived' | null;
  // Workspace (board) the agent belongs to; null = unscoped CLI registration,
  // assignable on any board.
  workspace?: string | null;
  // The ticket this instance was spawned for, recorded once at registration.
  // Not the same as the card's `assignee` (that slot is released and
  // reclaimed); null for definition mailboxes and CLI agents.
  task?: string | null;
  status: TaskAgentStatus;
  harness?: string | null;
  cwd?: string | null;
  run_pid?: number | null;
  // Live aciddog-run state, mirrored by the daemon (absent = unknown).
  run_state?: AgentState | null;
  registered_at: string;
  last_seen_at: string;
}

// The column a card sits in IS its status; the board's rightmost column
// (highest order) is the done column — entering it completes the task.
export interface TaskColumn {
  id: string;
  board: string;
  name: string;
  order: number;
  // What this stage means; rendered into agent prompts.
  description: string;
  // Allowed destination column ids; null/absent = the adjacent columns.
  transitions?: string[] | null;
  // Agent-definition name a task takes on when it enters this column — an
  // unbound column unassigns the card (board-scoped; same-named columns
  // elsewhere keep their own).
  agent?: string | null;
  // Script-definition run when the task enters this column. Mutually
  // exclusive with agent.
  script?: string | null;
  // Optional WIP limit: a card entering a full column waits queued
  // (queued_at set) until a slot frees, then dequeues FIFO.
  max_tasks?: number | null;
}

// A column blueprint applied to newly created workspace boards.
export interface TaskDefaultColumn {
  name: string;
  description?: string;
}

export type TaskTagColor =
  'slate' | 'blue' | 'cyan' | 'green' | 'amber' | 'orange' | 'red' | 'pink' | 'violet';

export interface TaskTag {
  id: string;
  board: string;
  name: string;
  color: TaskTagColor;
}

export interface TaskDefaultTag {
  name: string;
  color: TaskTagColor;
}

export const TASK_TAG_COLORS: TaskTagColor[] = [
  'slate',
  'blue',
  'cyan',
  'green',
  'amber',
  'orange',
  'red',
  'pink',
  'violet',
];

export interface TaskWorklogEntry {
  at: string;
  // 'user', 'system', or an agent id.
  author: string;
  text: string;
  attachment?: { kind: 'chat_log'; id: string } | { kind: 'file'; id: string; name: string } | null;
}

// A file attached to a task; worklog 'file' attachments reference these by
// id. Bytes travel as base64 through /api/task/attachment/*.
export interface TaskAttachment {
  id: string;
  // Unique per task (case-insensitive); markdown refs resolve against it.
  name: string;
  mime: string;
  size: number;
  // 'user', 'system', or an agent id.
  author: string;
  created_at: string;
  // Bumps on replace/edit — cache key for fetched payloads.
  updated_at: string;
}

export interface ChatLogManifest {
  id: string;
  harness: string;
  cwd: string;
  agent?: string | null;
  task?: string | null;
  pid: number;
  started_at: string;
  ended_at?: string | null;
  status: 'active' | 'complete';
  events: number;
  exit_code?: number | null;
  /** The harness session these records are scoped to. Null means the capture
   *  never learned one and fell back to cwd attribution — which cannot tell
   *  two agents in one workspace apart. */
  native_session?: string | null;
}

export interface ChatLogRecord {
  record: 'header' | 'event' | 'footer';
  seq?: number;
  at?: string;
  kind?: 'message' | 'tool' | 'reasoning' | 'system' | 'error';
  role?: string | null;
  content?: string | null;
  source?: string;
  assets?: Array<{ source: string; file: string }>;
  raw?: unknown;
  [key: string]: unknown;
}

export type TaskQuestionKind = 'freetext' | 'single_select' | 'multi_select' | 'boolean';

export interface TaskQuestionAnswer {
  // Chosen options: one for single_select, one+ for multi_select,
  // ['yes']|['no'] for boolean, empty for freetext.
  selected: string[];
  // Optional note for every kind; the answer itself for freetext.
  text?: string | null;
  answered_at: string;
  author: string;
}

// A question an agent put on its card for the human; unanswered questions
// keep the card blocked.
export interface TaskQuestion {
  id: string;
  prompt: string;
  kind: TaskQuestionKind;
  options: string[];
  answer?: TaskQuestionAnswer | null;
  // Optional follow-up the user sent back with their answer.
  follow_up?: string | null;
  asked_at: string;
  // The agent id that asked.
  author: string;
}

export interface TaskBlocked {
  reason: string;
  // 'user', 'system', or an agent id.
  by: string;
  at: string;
}

export interface TaskItem {
  id: string;
  board: string;
  parent?: string | null;
  title: string;
  description: string;
  column: string;
  assignee?: string | null;
  repository?: string | null;
  // Stable task-owned branch/worktree name; checkout creation is lazy.
  worktree?: string | null;
  tags: string[];
  worklog: TaskWorklogEntry[];
  attachments?: TaskAttachment[];
  // Set while the card awaits human attention.
  blocked?: TaskBlocked | null;
  questions?: TaskQuestion[];
  // Set while the card waits for a WIP slot in its column (FIFO dequeue).
  queued_at?: string | null;
  // Set while the card is filed off the board: absent from the board snapshot
  // and from default listings, but never deleted (see the archives modal).
  archived_at?: string | null;
  created_at: string;
  updated_at: string;
}

// One consistent snapshot of a board. Agents are the workspace's own plus
// unscoped ones.
export interface TaskBoard {
  board: TaskBoardMeta;
  columns: TaskColumn[];
  tags: TaskTag[];
  tasks: TaskItem[];
  agents: TaskAgent[];
  seq: number;
}

export interface TaskMessage {
  id: string;
  // 'user', 'system', or an agent id.
  from: string;
  // 'user' or an agent id.
  to: string;
  task?: string | null;
  // Email-style subject; readers fall back to a body preview when absent.
  subject?: string | null;
  body: string;
  // Bytes travel as base64 through /api/task/mailbox/attachment/get.
  attachments?: TaskAttachment[];
  sent_at: string;
  // Unread while null/absent.
  acked_at?: string | null;
  // Filed out of the inbox view while set. Archiving implies ack.
  archived_at?: string | null;
}

// A multi-agent chat session on a workspace. Participants are agent
// *definition* names: chat is its own delivery channel (a per-participant
// cursor over the thread), so no mailbox is involved and a definition with
// its mailbox disabled can still take part.
export interface TaskChat {
  id: string;
  workspace: string;
  title: string;
  participants: string[];
  status: 'open' | 'closed';
  created_at: string;
  closed_at?: string | null;
}

export interface TaskChatMessage {
  id: string;
  chat: string;
  // 'user' or a participant definition name.
  from: string;
  body: string;
  sent_at: string;
}

// Known harness names (aciddog-run's allowlist) — agent-definition form fallback.
export const TASK_HARNESSES = ['claude', 'codex', 'copilot', 'pi', 'omp'];

export type PkgScope = 'user' | 'project' | 'sub';

// user = "Global" in the UI; project = "Workspace" (deploys into
// workspace_root, which may be the workspace root, a repo checkout or a
// worktree); sub = "Subscription" (a harness+account overlay dir that subman
// unions into that account's isolated sessions).
export interface PkgTarget {
  scope: PkgScope;
  workspace_root?: string;
  // Sub scope only: the pair.
  harness?: string;
  account?: string;
}

// Harnesses with per-subscription package overlays (mirrors the bridge's
// SUB_HARNESSES: exactly the ones subman can isolate via a config-dir env
// var — copilot can't; pi/omp have no per-sub package overlays).
export const PKG_SUB_HARNESSES = ['claude', 'codex'] as const;

// Which subman provider owns a sub-capable harness's accounts.
export const PKG_SUB_PROVIDER: Record<string, SubmanProvider> = {
  claude: 'claude',
  codex: 'openai',
};

// One (harness, account) pair from `aciddog-pkg sub list`.
export interface PkgSubPair {
  harness: string;
  account: string;
  packages: number;
}

// --- package authoring drafts (/api/pkg/draft/*) ----------------------------
// One bridge-managed writable checkout per configured package repo.

export interface PkgDraftStatus {
  cloned: boolean;
  dirty: boolean;
  ahead: number;
  behind: number;
  branch?: string | null;
  url_mismatch: boolean;
  path: string;
}

export interface PkgDraftRepo {
  name: string;
  url: string;
  credential?: string | null;
  draft: PkgDraftStatus;
}

export type PkgDraftItemKind = 'skill' | 'agent' | 'command' | 'hook' | 'settings';
export const PKG_DRAFT_ITEM_KINDS: PkgDraftItemKind[] = [
  'skill',
  'agent',
  'command',
  'hook',
  'settings',
];
// Settings-fragment scopes (deploy-time merge targets).
export const PKG_SETTINGS_SCOPES = ['any', 'user', 'project', 'sub'] as const;
export const PKG_HOOK_EVENTS = [
  'stop',
  'user_prompt',
  'pre_tool',
  'post_tool',
  'session_start',
  'notification',
] as const;

// One declared item; fields vary by kind (skills carry `file`, hooks carry
// `event`/`command`, mcps/settings have no backing file at all).
export interface PkgDraftItem {
  name?: string;
  path?: string | null;
  file?: string | null;
  description?: string | null;
  event?: string | null;
  command?: string | null;
  transport?: string | null;
  harness?: string | null;
  scope?: string | null;
}

export interface PkgDraftPackage {
  name: string;
  // Repo-root-relative package dir (as declared, e.g. "./packages/x").
  path: string;
  // Set when the package doesn't lint — shown, still selectable for fixing.
  error?: string | null;
  version?: string | null;
  description?: string | null;
  license?: string | null;
  skills: PkgDraftItem[];
  agents: PkgDraftItem[];
  commands: PkgDraftItem[];
  mcps: PkgDraftItem[];
  hooks: PkgDraftItem[];
  settings: PkgDraftItem[];
  depends: { pkg: string; version?: string | null }[];
}

export interface PkgDraftItemContent {
  content: string;
  filename: string;
  event?: string | null;
  scope?: string | null;
}

export interface PkgSkillEntry {
  path: string;
  kind: 'file' | 'folder';
  size?: number | null;
}

export interface PkgGithubOwner {
  login: string;
  kind: 'user' | 'organization';
}

export interface PlaywrightBrowser {
  name: string;
  dir: string;
  build: string;
  size_bytes: number;
}

export interface PlaywrightStatus {
  cli: { detected: boolean; version?: string | null; binary?: string | null };
  playwright: { detected: boolean; version?: string | null };
  browsers_root: string;
  browsers: PlaywrightBrowser[];
}

/* ---------------------------- self-update -------------------------------- */

export type UpdateKind = 'binaries' | 'image';
export type UpdateStatus = 'running' | 'succeeded' | 'failed' | 'rolled_back';

export interface UpdateRun {
  id: string;
  kind: UpdateKind;
  rollback: boolean;
  status: UpdateStatus;
  phase: string;
  actor: { kind: 'user' | 'agent'; id: string; workspace?: string; instance?: string };
  started_at: number;
  finished_at?: number | null;
  duration_ms?: number | null;
  commit?: string | null;
  commit_subject?: string | null;
  from_ref?: string | null;
  to_ref?: string | null;
  error?: string | null;
  output_tail?: string;
}

export interface UpdateSetManifest {
  run: string;
  installed_at: number;
  commit?: string | null;
  commit_subject?: string | null;
  binaries: string[];
}

export interface UpdateBinaryLink {
  path: string;
  manifest?: UpdateSetManifest | null;
}

export interface UpdateBinaries {
  bin_dir: string;
  current: UpdateBinaryLink | null;
  previous: UpdateBinaryLink | null;
  helper_installed: boolean;
}

export interface UpdateSource {
  path: string;
  available: boolean;
  error?: string;
  commit?: string | null;
  commit_subject?: string | null;
  branch?: string | null;
  dirty?: boolean;
  forge_dir?: string;
}

export interface UpdaterStaged {
  image_ref: string;
  repository: string;
  pin: string;
  digest?: string | null;
  preflight_ok: boolean;
  preflight_report: string;
  staged_at: number;
  actor: string;
}

export interface UpdaterPending {
  run: string;
  previous_pin: string;
  pin: string;
  swapped_at: number;
  deadline: number;
  actor: string;
}

// `installed: false` carries `bootstrap`, the exact host command — the sidecar
// cannot install itself, so the panel has to say what a human must run.
export interface UpdaterStatus {
  installed: boolean;
  bootstrap?: string;
  socket?: string;
  error?: string;
  repository?: string;
  pin?: string;
  running?: { reference: string; tag: string; digest?: string | null };
  previous_pin?: string | null;
  staged?: UpdaterStaged | null;
  pending?: UpdaterPending | null;
  allowlist?: string[];
  confirm_secs?: number;
}

export interface UpdateStatusPayload {
  binaries: UpdateBinaries;
  source: UpdateSource;
  updater: UpdaterStatus;
  draining: boolean;
  active: UpdateRun | null;
  runs: UpdateRun[];
}

export interface UpdateOutputChunk {
  data: string;
  cursor: number;
  done: boolean;
  status: UpdateStatus;
  phase: string;
}

export interface PkgGithubRepo {
  full_name: string;
  name: string;
  private: boolean;
  description?: string | null;
  clone_url: string;
  updated_at?: string | null;
}

export interface PkgDraftTree {
  name: string;
  description?: string | null;
  packages: PkgDraftPackage[];
  externals: { name: string; git: string }[];
  // Absolute draft checkout dir (display only; file IO uses relative paths).
  root: string;
  status: PkgDraftStatus;
}

export interface PkgDraftPushResult {
  published: {
    repo: string;
    branch?: string | null;
    sha?: string | null;
    tag?: string | null;
    packages: { name: string; old_version: string; version: string }[];
    note?: string | null;
  };
  updates: { target: string; status: 'ok' | 'error'; detail: string }[];
}

// --- package drift status (GET /api/pkg/status) ----------------------------

export type PkgChangeKind = 'modified' | 'added' | 'deleted';

export interface PkgFileChange {
  // Absolute deployed path.
  dest: string;
  // Path inside the package source; null = not promotable (generated or
  // merged content, or a stale deploy).
  src: string | null;
  kind: PkgChangeKind;
  harnesses: string[];
}

export type PkgDriftState = 'clean' | 'modified' | 'not_deployed' | 'stale_deploy';

export interface PkgStatusEntry {
  name: string;
  version: string;
  rev: string;
  deployed: string[];
  state: PkgDriftState;
  changes: PkgFileChange[];
  // Source paths whose deployed copies diverged from each other.
  conflicts: string[];
}
