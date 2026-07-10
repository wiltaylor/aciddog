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
}

export interface Tab {
  id: string;
  workspace_id: string;
  name: string;
  // Server-side focus hint; client selection (activePaneId) wins when set.
  focused_pane_id?: string;
}

// Live agent states reported by aciddog-run.
export type AgentState = 'idle' | 'working' | 'blocked' | 'waiting_subagents' | 'error';

export interface Pane {
  id: string;
  workspace_id: string;
  tab_id: string;
  kind: PaneKind;
  title: string;
  cwd?: string; // terminal/files
  url?: string; // web
  agent?: string; // harness name when the pane runs `aciddog-run run <harness>`
  agent_state?: AgentState;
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

// --- aciddog-pkg (Settings → Packages) --------------------------------------
// Shapes mirror aciddog-pkg's `--json` output, passed through by the bridge.

export interface HarnessStatus {
  harness: string;
  detected: boolean;
  binary: string | null;
  system_managed: boolean;
  version: string | null;
}

export interface PkgRepo {
  name: string;
  url: string;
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

export interface SubmanAccount {
  provider: SubmanProvider;
  name: string;
  active: boolean;
  label: string | null;
  plan: string | null;
  created_at: string;
  last_used_at: string;
}

export interface SubmanUsageWindow {
  label: string;
  used_pct: number;
  resets_at: string | null;
}

export interface SubmanUsageReport {
  provider: SubmanProvider;
  name: string;
  ok: boolean;
  plan: string | null;
  windows: SubmanUsageWindow[];
  error: string | null;
  fetched_at: string;
}

export type PkgScope = 'user' | 'project';

// user = "Global" in the UI; project = "Workspace" (deploys into workspace_root).
export interface PkgTarget {
  scope: PkgScope;
  workspace_root?: string;
}
