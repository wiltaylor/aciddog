// Shapes returned by the herdr socket API (via the bridge). Only the fields the
// UI reads are modelled; herdr may send more, which we ignore.

export type AgentStatus = 'working' | 'blocked' | 'idle' | 'done' | 'unknown';

export interface Workspace {
  workspace_id: string;
  number: number;
  label: string;
  focused: boolean;
  pane_count: number;
  tab_count: number;
  active_tab_id?: string;
  agent_status?: AgentStatus;
}

export interface Tab {
  tab_id: string;
  workspace_id: string;
  number: number;
  label: string;
  focused: boolean;
  pane_count: number;
  agent_status?: AgentStatus;
}

export interface Pane {
  pane_id: string;
  workspace_id: string;
  tab_id: string;
  focused: boolean;
  cwd?: string;
  agent?: string;
  agent_status?: AgentStatus;
  terminal_id?: string;
  label?: string;
}

export interface Agent {
  pane_id: string;
  workspace_id: string;
  tab_id: string;
  agent: string;
  agent_status?: AgentStatus;
  focused: boolean;
  cwd?: string;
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

export interface PaneRead {
  pane_id: string;
  source: string;
  format: string;
  text: string;
  revision: number;
  truncated: boolean;
}

export interface LayoutRect {
  x: number;
  y: number;
  width: number;
  height: number;
}

export interface LayoutPane {
  pane_id: string;
  focused: boolean;
  rect: LayoutRect;
}

// Snapshot of a tab's split arrangement (from pane.layout). Pane rects are in
// terminal cells relative to `area`; positioning each pane by percentage of
// `area` reproduces the TUI layout.
export interface PaneLayout {
  workspace_id: string;
  tab_id: string;
  zoomed: boolean;
  area: LayoutRect;
  focused_pane_id: string;
  panes: LayoutPane[];
}
