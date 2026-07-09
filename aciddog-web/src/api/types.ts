// Shapes returned by the bridge's session API (GET /api/state and friends).
// The bridge owns the model; these mirror bridge/src/sessions/mod.rs.

export type PaneKind = 'terminal' | 'desktop' | 'web' | 'files';

export interface Workspace {
  id: string;
  // Drives the workspace's X display :N (websockify ?token).
  number: number;
  name: string;
}

export interface Tab {
  id: string;
  workspace_id: string;
  name: string;
  // Server-side focus hint; client selection (activePaneId) wins when set.
  focused_pane_id?: string;
}

export interface Pane {
  id: string;
  workspace_id: string;
  tab_id: string;
  kind: PaneKind;
  title: string;
  cwd?: string; // terminal/files
  url?: string; // web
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
