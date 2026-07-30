// API layer over @forge/client. One ForgeClient instance owns the JWT
// (localStorage 'forge.token'), attaches it to every request, unwraps forge
// envelope errors, and funnels 401s into the unauthorized handler so the app
// drops back to the login screen. The exported functions are the app's façade;
// `api` itself is exported for the event socket and widget URLs.

import { createClient } from '@forge/client';

import type {
  AgentDef,
  MemoryGraph,
  MemoryLink,
  MemoryNode,
  MemorySearchHit,
  MemoryVault,
  OverviewSnapshot,
  AvailablePackage,
  BridgeState,
  ChatLogManifest,
  ChatLogRecord,
  CronDef,
  CronRunStatus,
  FsList,
  FsRead,
  GitBranchStatus,
  GitCredential,
  GitCredentialKind,
  GitStatus,
  HarnessStatus,
  HarnessPromptDefault,
  HarnessTool,
  InstalledPackage,
  PackageInfo,
  Pane,
  PaneKind,
  PkgDraftItemKind,
  PkgDraftItemContent,
  PkgDraftPushResult,
  PkgDraftRepo,
  PkgDraftStatus,
  PkgDraftTree,
  PkgGithubOwner,
  PkgGithubRepo,
  PlaywrightStatus,
  PkgSkillEntry,
  PkgRepo,
  PkgScope,
  PkgStatusEntry,
  PkgSubPair,
  PkgTarget,
  RepoInfo,
  SplitDir,
  SplitPosition,
  SubmanAccount,
  SubmanUsageReport,
  TaskAgent,
  TaskBoard,
  TaskBoardMeta,
  TaskColumn,
  TaskDefaultColumn,
  TaskDefaultTag,
  TaskAttachment,
  TaskChat,
  TaskChatMessage,
  TaskItem,
  TaskMessage,
  TaskTag,
  TaskTagColor,
  TestDef,
  TestRun,
  UpdateKind,
  UpdateOutputChunk,
  UpdateRun,
  UpdateStatusPayload,
  WorkspaceAgentsResponse,
  ScriptDef,
  WorkspaceRepo,
} from './types';

export const api = createClient();

const EXPIRES_KEY = 'forge.token.expires';

let onUnauthorized: () => void = () => {};
// @forge/client clears its stored token before firing (real 401s).
api.onUnauthorized(() => onUnauthorized());

export function setAuthToken(token: string | null, expiresAt?: number) {
  api.auth.setToken(token);
  if (token && expiresAt) localStorage.setItem(EXPIRES_KEY, String(expiresAt));
  else localStorage.removeItem(EXPIRES_KEY);
}

export function getAuthToken(): string | null {
  return api.auth.token();
}

// True when the stored token is past its login-reported expiry (unknown expiry
// counts as valid — the server 401s if it isn't).
export function tokenExpired(): boolean {
  const raw = localStorage.getItem(EXPIRES_KEY);
  if (!raw) return false;
  const exp = Number(raw);
  return Number.isFinite(exp) && exp > 0 && Date.now() / 1000 >= exp;
}

export function setUnauthorizedHandler(fn: () => void) {
  onUnauthorized = fn;
}

// Drop to the login screen (used when the token expires with only the event
// socket open, where no fetch ever sees a 401).
export function forceUnauthorized(): void {
  onUnauthorized();
}

export interface LoginResult {
  token: string;
  expiresAt: number;
}

export async function login(user: string, pass: string): Promise<LoginResult> {
  // forge-server's login ({username, password} → {token, expires_at, user});
  // the client stores the token itself.
  const result = await api.auth.login(user, pass);
  setAuthToken(result.token, result.expires_at);
  // Mint the path-scoped /preview cookie (iframe subresources can't carry a
  // Bearer header). Best-effort: web panes just 401 until the next login.
  await api.request('POST', '/api/preview/session').catch(() => {});
  return { token: result.token, expiresAt: result.expires_at };
}

export interface HealthResult {
  status?: string;
  features?: { desktop?: boolean; preview?: boolean };
  previewDefaultUrl?: string;
  // False in open mode: agent API grants are still issued, but nothing stops
  // an agent dropping the token and calling anonymously, so the scope is
  // advisory. Drives the warning on the agent-definition editor.
  apiGrantsEnforced?: boolean;
  // Public Cloudflare tunnel URL, when the container runs one.
  tunnelUrl?: string | null;
}

// The bridge's info surface (forge-server owns /api/health).
export function health(): Promise<HealthResult> {
  return api.request<HealthResult>('GET', '/api/bridge/info');
}

// True when forge-server has auth enabled (no FORGE_JWT_SECRET → open mode,
// where the login screen is skipped).
export async function authEnabled(): Promise<boolean> {
  const h = await api.health();
  return h.auth_enabled;
}

// --- session state + mutations ---------------------------------------------
// The bridge owns the workspace/tab/pane model; every mutation publishes a
// `state_changed` event, after which clients re-fetch the snapshot.

const post = <T>(path: string, body?: unknown) => api.request<T>('POST', path, body ?? {});

export const fetchState = () => api.request<BridgeState>('GET', '/api/state');

// The dashboard's cross-workspace snapshot: agents, task counts and the
// workspace list in one round trip (everything else here is workspace-scoped).
export const overview = () => api.request<OverviewSnapshot>('GET', '/api/overview');

export const createWorkspace = (name?: string) =>
  post<{ workspace_id: string }>('/api/workspace/create', {
    ...(name ? { name } : {}),
  }).then((r) => r.workspace_id);

export const closeWorkspace = (workspaceId: string) =>
  post<void>('/api/workspace/close', { workspace_id: workspaceId, confirm: true });

export const workspaceAgents = (workspaceId: string) =>
  apiGet<WorkspaceAgentsResponse>('/api/workspace/agents', { workspace_id: workspaceId });

export const attachWorkspaceAgent = (workspaceId: string, pid: number, tabId?: string) =>
  post<Pane>('/api/workspace/agent/attach', {
    workspace_id: workspaceId,
    pid,
    ...(tabId ? { tab_id: tabId } : {}),
  });

// Create/update an agent definition in workspace.wcl (prevName = rename).
export const saveAgentDef = (workspaceId: string, def: AgentDef, prevName?: string) =>
  post<{ defs: AgentDef[] }>('/api/workspace/agent_def/save', {
    workspace_id: workspaceId,
    name: def.name,
    harness: def.harness,
    ...(def.model ? { model: def.model } : {}),
    ...(def.prompt ? { prompt: def.prompt } : {}),
    ...(def.system_prompt ? { system_prompt: def.system_prompt } : {}),
    ...(def.system_prompt ? { system_prompt_mode: def.system_prompt_mode ?? 'append' } : {}),
    ...(def.subscription ? { subscription: def.subscription } : {}),
    vaults: def.vaults,
    disabled_tools: def.disabled_tools ?? [],
    remotes: def.remotes ?? [],
    // Explicit null clears the grant — omitting the key would too, but the
    // server reads `api` as Option and null is the unambiguous "none".
    api: def.api ?? null,
    pinned: def.pinned,
    task_worktree: def.task_worktree ?? true,
    mailbox: def.mailbox ?? true,
    leader: def.leader ?? false,
    ...(prevName ? { prev_name: prevName } : {}),
  }).then((r) => r.defs);

export const remoteControlCall = <T = unknown>(method: string, params: unknown = {}) =>
  post<T>('/api/remote-control/call', { method, params });

// Dedicated route (not the generic passthrough): the SSH password must never
// transit /api/remote-control/call.
export const installEndpointSsh = (body: {
  name: string;
  host: string;
  port: number;
  username: string;
  password: string;
  host_key: string;
}) =>
  post<{ paired: boolean; output_tail: string }>('/api/remote-control/endpoint/install-ssh', body);

export const memoryVaults = (workspaceId?: string) =>
  apiGet<{ vaults: MemoryVault[] }>(
    '/api/memory/vaults',
    workspaceId ? { workspace_id: workspaceId } : {},
  ).then((r) => r.vaults);
export const createMemoryVault = (
  name: string,
  scope: 'global' | 'workspace',
  workspaceId?: string,
) =>
  post<MemoryVault>('/api/memory/vault/create', {
    name,
    scope,
    ...(workspaceId ? { workspace_id: workspaceId } : {}),
  });
export const deleteMemoryVault = (
  name: string,
  scope: 'global' | 'workspace',
  workspaceId?: string,
) =>
  post<MemoryVault>('/api/memory/vault/delete', {
    name,
    scope,
    ...(workspaceId ? { workspace_id: workspaceId } : {}),
  });

// --- vault contents (the graph viewer) ------------------------------------
// Every route names its vault by scoped selector (`global/<name>` or
// `workspace/<name>`) plus, for the workspace scope, the workspace it belongs
// to — two workspaces may hold same-named vaults and the bridge refuses to
// guess. `VaultTarget` is that pair, carried around by the viewer.
export interface VaultTarget {
  vault: string;
  workspaceId?: string;
}
const vaultParams = (target: VaultTarget) => ({
  vault: target.vault,
  ...(target.workspaceId ? { workspace_id: target.workspaceId } : {}),
});

export const memoryGraph = (target: VaultTarget) =>
  apiGet<MemoryGraph>('/api/memory/graph', vaultParams(target));

export const memoryNode = (target: VaultTarget, name: string) =>
  apiGet<MemoryNode>('/api/memory/node', { ...vaultParams(target), name });

// Create-or-update. `newName` renames; omit it to leave the name alone.
export const saveMemoryNode = (
  target: VaultTarget,
  name: string,
  content: string,
  newName?: string,
) =>
  post<{ node: MemoryNode; created: boolean }>('/api/memory/node/save', {
    ...vaultParams(target),
    name,
    content,
    ...(newName && newName !== name ? { new_name: newName } : {}),
  });

// Deleting a node takes its links with it (the vault schema cascades).
export const deleteMemoryNode = (target: VaultTarget, name: string) =>
  post<{ removed: boolean }>('/api/memory/node/delete', { ...vaultParams(target), name });

export const addMemoryLink = (target: VaultTarget, link: MemoryLink) =>
  post<MemoryLink>('/api/memory/link/add', { ...vaultParams(target), ...link });

export const deleteMemoryLink = (target: VaultTarget, link: MemoryLink) =>
  post<{ removed: boolean }>('/api/memory/link/delete', { ...vaultParams(target), ...link });

// The daemon's hybrid search (lexical FTS5 + local vectors) over one vault.
export const searchMemory = (target: VaultTarget, q: string, limit = 20) =>
  apiGet<{ results: MemorySearchHit[] }>('/api/memory/search', {
    ...vaultParams(target),
    q,
    limit: String(limit),
  }).then((r) => r.results);

export const deleteAgentDef = (workspaceId: string, name: string) =>
  post<{ defs: AgentDef[] }>('/api/workspace/agent_def/delete', {
    workspace_id: workspaceId,
    name,
  }).then((r) => r.defs);

export const saveScriptDef = (workspaceId: string, def: ScriptDef, prevName?: string) =>
  post<{ scripts: ScriptDef[] }>('/api/workspace/script_def/save', {
    workspace_id: workspaceId,
    name: def.name,
    command: def.command,
    timeout_secs: def.timeout_secs ?? 600,
    mailbox: def.mailbox ?? false,
    ...(prevName ? { prev_name: prevName } : {}),
  }).then((r) => r.scripts);

export const deleteScriptDef = (workspaceId: string, name: string) =>
  post<{ scripts: ScriptDef[] }>('/api/workspace/script_def/delete', {
    workspace_id: workspaceId,
    name,
  }).then((r) => r.scripts);

// --- Cron jobs (workspace `cron` blocks + /api/cron/*) ----------------------
// Definitions ride on the state snapshot (Workspace.crons) alongside last-run
// statuses (Workspace.cron_runs); save/delete responses carry the updated
// definition list.

export const saveCronDef = (workspaceId: string, def: CronDef, prevName?: string) =>
  post<{ crons: CronDef[] }>('/api/workspace/cron_def/save', {
    workspace_id: workspaceId,
    name: def.name,
    enabled: def.enabled,
    ...(def.schedule ? { schedule: def.schedule } : {}),
    ...(def.every ? { every: def.every } : {}),
    ...(def.script ? { script: def.script } : {}),
    ...(def.mail ? { mail: def.mail } : {}),
    ...(def.ticket ? { ticket: def.ticket } : {}),
    ...(prevName ? { prev_name: prevName } : {}),
  }).then((r) => r.crons);

export const deleteCronDef = (workspaceId: string, name: string) =>
  post<{ crons: CronDef[] }>('/api/workspace/cron_def/delete', {
    workspace_id: workspaceId,
    name,
  }).then((r) => r.crons);

// Fire a job now (regardless of `enabled`); resolves with the run's outcome.
export const cronRun = (workspaceId: string, name: string) =>
  post<{ status: CronRunStatus }>('/api/cron/run', {
    workspace_id: workspaceId,
    name,
  }).then((r) => r.status);

// --- Test runner (workspace `test` blocks + /api/test/*) --------------------
// Definitions ride on the state snapshot (Workspace.tests); runs live in the
// bridge's run store. Live updates: `test_changed` (status transitions) and
// `test_output` (cursor-based output chunks) bus events.

export const saveTestDef = (workspaceId: string, def: TestDef, prevName?: string) =>
  post<{ tests: TestDef[] }>('/api/workspace/test_def/save', {
    workspace_id: workspaceId,
    name: def.name,
    command: def.command,
    timeout_secs: def.timeout_secs ?? 3600,
    env: def.env ?? [],
    ...(def.repo ? { repo: def.repo } : {}),
    ...(def.dir ? { dir: def.dir } : {}),
    ...(prevName ? { prev_name: prevName } : {}),
  }).then((r) => r.tests);

export const deleteTestDef = (workspaceId: string, name: string) =>
  post<{ tests: TestDef[] }>('/api/workspace/test_def/delete', {
    workspace_id: workspaceId,
    name,
  }).then((r) => r.tests);

export const testRun = (workspaceId: string, test: string) =>
  post<{ run: TestRun }>('/api/test/run', { workspace_id: workspaceId, test }).then((r) => r.run);

export const testCancel = (workspaceId: string, runId: string) =>
  post<{ run: TestRun }>('/api/test/cancel', { workspace_id: workspaceId, run_id: runId }).then(
    (r) => r.run,
  );

export const testRuns = (workspace: string, test?: string) =>
  apiGet<{ runs: TestRun[] }>('/api/test/runs', {
    workspace,
    ...(test ? { test } : {}),
  }).then((r) => r.runs ?? []);

export interface TestOutputChunk {
  data: string;
  cursor: number;
  done: boolean;
  status: TestRun['status'];
}

export const testOutput = (workspace: string, run: string, cursor = 0) =>
  apiGet<TestOutputChunk>('/api/test/output', { workspace, run, cursor: String(cursor) });

/* ---------------------------- self-update -------------------------------- */
// Installation-wide (no workspace): these replace the binaries every workspace
// runs on, or the container all of them live in. `updateRun`/`updateRollback`
// answer 202 and the caller polls — a binaries run restarts the bridge serving
// the request, and an image run replaces the container outright.

export const updateStatus = () => apiGet<UpdateStatusPayload>('/api/update/status', {});

export const updateRuns = () =>
  apiGet<{ runs: UpdateRun[] }>('/api/update/runs', {}).then((r) => r.runs ?? []);

export const updateOutput = (run: string, cursor = 0) =>
  apiGet<UpdateOutputChunk>('/api/update/output', { run, cursor: String(cursor) });

export const updateRun = (kind: UpdateKind, imageRef?: string) =>
  post<{ run: UpdateRun }>('/api/update/run', {
    kind,
    ...(imageRef ? { image_ref: imageRef } : {}),
  }).then((r) => r.run);

export const updateRollback = (kind: UpdateKind) =>
  post<{ run: UpdateRun }>('/api/update/rollback', { kind }).then((r) => r.run);

// 202 with a run, like the other two: a preflight pulls a multi-gigabyte
// image and boots it, so the caller follows the run rather than the request.
export const updateStage = (imageRef: string) =>
  post<{ run: UpdateRun }>('/api/update/stage', { image_ref: imageRef }).then((r) => r.run);

export const updateConfirm = () => post<unknown>('/api/update/confirm', {});

// Where a headless agent instance runs: a repo's main checkout, an existing
// worktree, or a new worktree created on the fly (branch off the default).
export interface AgentSpawnTarget {
  repo?: string;
  worktree?: string;
  newWorktree?: string;
}

// Spawn a headless instance of a definition; attach is a separate action.
export const spawnWorkspaceAgent = (
  workspaceId: string,
  agent: string,
  target?: AgentSpawnTarget,
) =>
  post<{ pid: number; agent: string; cwd: string }>('/api/workspace/agent/spawn', {
    workspace_id: workspaceId,
    agent,
    ...(target?.repo ? { repo: target.repo } : {}),
    ...(target?.worktree ? { worktree: target.worktree } : {}),
    ...(target?.newWorktree ? { new_worktree: target.newWorktree } : {}),
  });

export const stopWorkspaceAgent = (workspaceId: string, pid: number) =>
  post<void>('/api/workspace/agent/stop', { workspace_id: workspaceId, pid });

// Clear a latched `auth` state once the user has logged the harness back in.
// Nothing the harness reports unlatches it — that's the point.
export const clearWorkspaceAgentAuth = (workspaceId: string, pid: number) =>
  post<void>('/api/workspace/agent/clear_auth', { workspace_id: workspaceId, pid });

// Type a message at a running agent: the bridge pastes it into the session's
// PTY and presses Enter. Headless agents accept it too.
export const agentInput = (workspaceId: string, pid: number, text: string) =>
  post<void>('/api/workspace/agent/input', { workspace_id: workspaceId, pid, text });

export const renameWorkspace = (workspaceId: string, name: string) =>
  post<void>('/api/workspace/rename', { workspace_id: workspaceId, name });

export const createTab = (workspaceId: string, name?: string) =>
  post<{ tab_id: string }>(
    '/api/tab/create',
    name ? { workspace_id: workspaceId, name } : { workspace_id: workspaceId },
  ).then((r) => r.tab_id);

export const closeTab = (tabId: string) => post<void>('/api/tab/close', { tab_id: tabId });

export const renameTab = (tabId: string, name: string) =>
  post<void>('/api/tab/rename', { tab_id: tabId, name });

export interface OpenPaneArgs {
  tab_id: string;
  kind: PaneKind;
  cwd?: string;
  url?: string;
  // Split this pane (default: the tab's focused pane, row-wise after).
  target?: { pane_id: string; dir: SplitDir; position?: SplitPosition };
  // Launch `aciddog-run run <harness>` in the pane instead of the shell.
  agent?: string;
  // Launch `aciddog-subman login <provider> --name <name>` in the pane
  // (interactive subscription login). Mutually exclusive with `agent`.
  subman_login?: { provider: string; name: string };
}

export const openPane = (args: OpenPaneArgs) => post<Pane>('/api/pane/open', args);

export const closePane = (paneId: string) => post<void>('/api/pane/close', { pane_id: paneId });

export const renamePane = (paneId: string, title: string) =>
  post<void>('/api/pane/rename', { pane_id: paneId, title });

export const focusPane = (paneId: string) => post<void>('/api/pane/focus', { pane_id: paneId });

export interface MovePaneArgs {
  pane_id: string;
  // Destination tab; omitted → a new tab in the pane's workspace.
  to_tab_id?: string;
  // Where in the destination tree; omitted → focused/first leaf, row-after.
  target?: { pane_id: string; dir: SplitDir; position?: SplitPosition };
}

// Returns the destination tab id (the server mints one for a new-tab move).
export const movePane = (args: MovePaneArgs) => post<{ tab_id: string }>('/api/pane/move', args);

export const setPaneUrl = (paneId: string, url: string) =>
  post<void>('/api/pane/set_url', { pane_id: paneId, url });

export const setSplitRatio = (tabId: string, splitId: number, ratio: number) =>
  post<void>('/api/layout/ratio', { tab_id: tabId, split_id: splitId, ratio });

// WebSocket URL for a terminal pane's byte stream (forge widget protocol; the
// JWT rides in the query because browsers can't set headers on WebSockets).
export function termSocketUrl(paneId: string): string {
  return api.wsUrl(`/api/term/${encodeURIComponent(paneId)}`);
}

// WebSocket URL for the forge VNC widget (server-side RFB decode).
export function vncSocketUrl(): string {
  return api.wsUrl('/api/desktop/vnc');
}

// Send a pasted image to a pane's agent: the bridge writes it to a file and
// injects the path into the pane. Returns { path }.
export async function sendImageToPane(paneId: string, blob: Blob): Promise<{ path: string }> {
  const dataUrl = await blobToDataUrl(blob);
  const ext = (blob.type.split('/')[1] || 'png').replace(/[^a-z0-9]/gi, '');
  return post<{ path: string }>('/api/agent/image', {
    pane_id: paneId,
    filename: `paste.${ext}`,
    data_base64: dataUrl,
  });
}

// --- filesystem / git (Files tab + Settings editors) ----------------------

function apiGet<T>(path: string, params: Record<string, string>): Promise<T> {
  const qs = new URLSearchParams(params).toString();
  return api.request<T>('GET', `${path}?${qs}`);
}

export const fsList = (path: string) => apiGet<FsList>('/api/fs/list', { path });
export const fsRead = (path: string) => apiGet<FsRead>('/api/fs/read', { path });
export const fsWrite = (path: string, content: string) =>
  post<{ path: string }>('/api/fs/write', { path, content });
export const gitStatus = (dir: string) => apiGet<GitStatus>('/api/git/status', { dir });
export const gitDiff = (dir: string, path: string) =>
  apiGet<{ diff: string }>('/api/git/diff', { dir, path });
export const gitBranchStatus = (dir: string) =>
  apiGet<GitBranchStatus>('/api/git/branch_status', { dir });
export const gitBranchDiff = (dir: string, path: string) =>
  apiGet<{ diff: string }>('/api/git/branch_diff', { dir, path });

// --- workspace git repos + worktrees ---------------------------------------
// Repos live under the workspace root and persist as `repo` blocks in
// workspace.wcl; worktrees under `<repo>/.tree/<name>`. Mutations publish
// state_changed (the sidebar list rides in the state snapshot).

export const repoList = (workspaceId: string) =>
  apiGet<{ repos: WorkspaceRepo[] }>('/api/repo/list', { workspace_id: workspaceId }).then(
    (r) => r.repos ?? [],
  );

// Clone a repo into the workspace (name defaults to the URL basename).
export const repoAdd = (workspaceId: string, url: string, name?: string, credential?: string) =>
  post<{ repo: WorkspaceRepo }>('/api/repo/add', {
    workspace_id: workspaceId,
    url,
    ...(name ? { name } : {}),
    ...(credential ? { credential } : {}),
  });

export const repoRemove = (workspaceId: string, name: string, deleteFiles: boolean) =>
  post<{ removed: string }>('/api/repo/remove', {
    workspace_id: workspaceId,
    name,
    delete_files: deleteFiles,
  });

export const repoInfo = (workspaceId: string, name: string) =>
  apiGet<RepoInfo>('/api/repo/info', { workspace_id: workspaceId, name });

export const repoFetch = (workspaceId: string, name: string) =>
  post<{ output: string }>('/api/repo/fetch', { workspace_id: workspaceId, name });

// Fast-forward the main checkout only; the bridge refuses merge commits.
export const repoPull = (workspaceId: string, name: string) =>
  post<{ output: string }>('/api/repo/pull', { workspace_id: workspaceId, name });

export const worktreeCreate = (workspaceId: string, repo: string, name: string) =>
  post<{ path: string; branch: string }>('/api/repo/worktree/create', {
    workspace_id: workspaceId,
    repo,
    name,
  });

export const worktreeDelete = (
  workspaceId: string,
  repo: string,
  name: string,
  opts?: { force?: boolean; deleteBranch?: boolean },
) =>
  post<{ removed: string; branch_deleted: boolean }>('/api/repo/worktree/delete', {
    workspace_id: workspaceId,
    repo,
    name,
    force: opts?.force ?? false,
    delete_branch: opts?.deleteBranch ?? false,
  });

// --- Settings: git credentials ----------------------------------------------
// Named credentials (ssh key / user+pass / GitHub token) that repos reference
// by name. The secret travels only in the save body; lists never return it.

export const gitCreds = () =>
  apiGet<{ credentials: GitCredential[] }>('/api/gitcred/list', {}).then(
    (r) => r.credentials ?? [],
  );

export const gitCredSave = (cred: {
  name: string;
  kind: GitCredentialKind;
  username?: string;
  label?: string;
  secret: string;
}) => post<{ credentials: GitCredential[] }>('/api/gitcred/save', cred).then((r) => r.credentials);

export const gitCredDelete = (name: string) =>
  post<{ credentials: GitCredential[] }>('/api/gitcred/delete', { name }).then(
    (r) => r.credentials,
  );

// Ensure a workspace's isolated desktop is running; returns its display number
// (VNC listens on 5900 + number). 0 on failure (callers show "disconnected").
export async function ensureDesktop(workspaceId: string): Promise<number> {
  try {
    const data = await post<{ number?: unknown }>('/api/desktop/ensure', {
      workspace_id: workspaceId,
    });
    return typeof data.number === 'number' ? data.number : 0;
  } catch {
    return 0;
  }
}

// --- Settings: package/harness manager (aciddog-pkg) ----------------------
// Bridge routes that shell out to aciddog-pkg. Read routes pass the CLI's
// --json output through; mutations return a sanitized text tail in `output`.

const targetParams = (t: PkgTarget): Record<string, string> => ({
  scope: t.scope,
  ...(t.workspace_root ? { workspace_root: t.workspace_root } : {}),
  ...(t.harness ? { harness: t.harness } : {}),
  ...(t.account ? { account: t.account } : {}),
});

// Bridge-cached (probing the CLIs takes seconds); refresh forces a re-probe,
// e.g. after installing a harness from a terminal.
export const pkgHarnesses = (refresh = false) =>
  apiGet<{ harnesses: HarnessStatus[] }>(
    '/api/pkg/harnesses',
    refresh ? { refresh: 'true' } : {},
  ).then((r) => r.harnesses ?? []);

export const runnerHarnessDefaults = () =>
  apiGet<{ defaults: HarnessPromptDefault[] }>('/api/runner/harness-defaults', {}).then(
    (result) => result.defaults ?? [],
  );

export const saveRunnerHarnessDefault = (
  harness: string,
  prompt: string,
  mode: HarnessPromptDefault['mode'],
) =>
  post<{ defaults: HarnessPromptDefault[] }>('/api/runner/harness-default', {
    harness,
    prompt,
    mode,
  }).then((result) => result.defaults ?? []);

// Harness install/update are background jobs on the bridge (npm installs run
// for minutes — the Cloudflare tunnel edge would cut a held response at
// ~100s). POST returns {job}; poll until it settles so callers still get the
// old "resolves when the work is done" contract.
type PkgHarnessJob = {
  id: string;
  action: string;
  harnesses: string[];
  status: 'running' | 'done' | 'error';
  output?: string;
  error?: string;
};

const pkgHarnessJob = (id: string) => apiGet<PkgHarnessJob>('/api/pkg/harness/job', { id });

async function awaitPkgHarnessJob(id: string): Promise<{ output: string }> {
  let misses = 0;
  for (;;) {
    await new Promise((resolve) => setTimeout(resolve, 2000));
    let job: PkgHarnessJob;
    try {
      job = await pkgHarnessJob(id);
      misses = 0;
    } catch (e) {
      // Tolerate transient poll failures (tunnel blips); a 404 after a few
      // tries means the bridge restarted and the job is gone.
      if (++misses >= 5) throw e;
      continue;
    }
    if (job.status === 'done') return { output: job.output ?? '' };
    if (job.status === 'error') throw new Error(job.error ?? 'harness job failed');
  }
}

export const pkgHarnessInstall = (harness: string) =>
  post<{ job: string }>('/api/pkg/harness/install', { harness }).then((r) =>
    awaitPkgHarnessJob(r.job),
  );

// Probe a live harness for its real tool list (spawns a headless session
// server-side on a cheap model; needs the harness to be logged in).
export const pkgDiscoverTools = (harness: string) =>
  post<{ tools: Record<string, HarnessTool[]> }>('/api/pkg/harness/discover_tools', { harness });

export const pkgHarnessUpdate = (harnesses?: string[]) =>
  post<{ job: string }>('/api/pkg/harness/update', { harnesses: harnesses ?? [] }).then((r) =>
    awaitPkgHarnessJob(r.job),
  );

// --- Playwright (Settings → Playwright) ------------------------------------
// Browser + CLI management; slow ops share the pkg job registry/poller.

export const playwrightStatus = (refresh = false) =>
  apiGet<PlaywrightStatus>('/api/playwright/status', refresh ? { refresh: 'true' } : {});

export const playwrightCliInstall = () =>
  post<{ job: string }>('/api/playwright/cli/install', {}).then((r) => awaitPkgHarnessJob(r.job));

export const playwrightBrowserInstall = (browser: string) =>
  post<{ job: string }>('/api/playwright/browser/install', { browser }).then((r) =>
    awaitPkgHarnessJob(r.job),
  );

export const playwrightBrowserRemove = (dir: string) =>
  post<{ removed: string; freed_bytes: number }>('/api/playwright/browser/remove', { dir });

export const pkgRepos = () =>
  apiGet<{ repos: PkgRepo[] }>('/api/pkg/repos', {}).then((r) => r.repos ?? []);

export const pkgRepoAdd = (url: string, name?: string, credential?: string) =>
  post<{ output: string }>('/api/pkg/repo/add', {
    url,
    ...(name ? { name } : {}),
    ...(credential ? { credential } : {}),
  });

export const pkgRepoRemove = (name: string) =>
  post<{ output: string }>('/api/pkg/repo/remove', { name });

export const pkgRepoRefresh = () => post<{ output: string }>('/api/pkg/repo/refresh');

export const pkgInstalled = (target: PkgTarget) =>
  apiGet<{ scope: PkgScope; packages: InstalledPackage[] }>(
    '/api/pkg/packages',
    targetParams(target),
  ).then((r) => r.packages ?? []);

// Empty search = the full available catalog.
export const pkgAvailable = (search?: string) =>
  apiGet<{ results?: AvailablePackage[]; packages?: AvailablePackage[] }>(
    '/api/pkg/available',
    search ? { search } : {},
  ).then((r) => r.results ?? r.packages ?? []);

export const pkgInfo = (pkg: string) => apiGet<PackageInfo>('/api/pkg/info', { package: pkg });

export const pkgInstall = (
  pkg: string,
  target: PkgTarget,
  opts?: { harnesses?: string[]; noDeploy?: boolean },
) =>
  post<{ output: string }>('/api/pkg/install', {
    package: pkg,
    ...target,
    harnesses: opts?.harnesses ?? [],
    no_deploy: opts?.noDeploy ?? false,
  });

export const pkgRemove = (pkg: string, target: PkgTarget, keepFiles?: boolean) =>
  post<{ output: string }>('/api/pkg/remove', {
    package: pkg,
    ...target,
    keep_files: keepFiles ?? false,
  });

export const pkgUpdate = (target: PkgTarget, pkgs?: string[]) =>
  post<{ output: string }>('/api/pkg/update', { packages: pkgs ?? [], ...target });

export const pkgDeploy = (
  target: PkgTarget,
  pkgs?: string[],
  harnesses?: string[],
  force?: boolean,
) =>
  post<{ output: string }>('/api/pkg/deploy', {
    packages: pkgs ?? [],
    harnesses: harnesses ?? [],
    force: force ?? false,
    ...target,
  });

export const pkgUndeploy = (
  target: PkgTarget,
  pkgs?: string[],
  harnesses?: string[],
  force?: boolean,
) =>
  post<{ output: string }>('/api/pkg/undeploy', {
    packages: pkgs ?? [],
    harnesses: harnesses ?? [],
    force: force ?? false,
    ...target,
  });

// (Harness, account) pairs with per-subscription packages installed.
export const pkgSubs = () =>
  apiGet<{ pairs: PkgSubPair[] }>('/api/pkg/subs', {}).then((r) => r.pairs ?? []);

// Drift report: which deployed packages have local modifications.
export const pkgStatus = (target: PkgTarget) =>
  apiGet<{ packages: PkgStatusEntry[] }>('/api/pkg/status', targetParams(target)).then(
    (r) => r.packages ?? [],
  );

// Push a package's local edits back to its source repo. `credential` names
// a stored git credential for the push (empty = ambient).
export const pkgPromote = (
  target: PkgTarget,
  pkg: string,
  opts?: { bump?: string; message?: string; credential?: string },
) =>
  post<{ output: string }>('/api/pkg/promote', {
    package: pkg,
    ...target,
    ...(opts?.bump ? { bump: opts.bump } : {}),
    ...(opts?.message ? { message: opts.message } : {}),
    ...(opts?.credential ? { credential: opts.credential } : {}),
  });

// --- Package authoring drafts (/api/pkg/draft/*) ---------------------------
// Draft file paths are RELATIVE to the draft checkout (the bridge confines
// them there; fsRead/fsWrite must not be used — fs_root may exclude drafts).

export const pkgDraftRepos = () =>
  apiGet<{ repos: PkgDraftRepo[] }>('/api/pkg/draft/repos', {}).then((r) => r.repos ?? []);

export const pkgDraftEnsure = (repo: string) =>
  post<{ status: PkgDraftStatus }>('/api/pkg/draft/ensure', { repo }).then((r) => r.status);

export const pkgDraftReset = (repo: string) =>
  post<{ status: PkgDraftStatus }>('/api/pkg/draft/reset', { repo }).then((r) => r.status);

export const pkgDraftTree = (repo: string) => apiGet<PkgDraftTree>('/api/pkg/draft/tree', { repo });

export const pkgDraftPackageNew = (repo: string, name: string) =>
  post<{ output: string }>('/api/pkg/draft/package/new', { repo, name });

export const pkgDraftPackageSave = (
  repo: string,
  pkg: string,
  description: string,
  license?: string,
) =>
  post<{ saved: boolean }>('/api/pkg/draft/package', {
    repo,
    package: pkg,
    description,
    license: license ?? null,
  });

export const pkgDraftPackageDelete = (repo: string, pkg: string) =>
  post<{ deleted: boolean }>('/api/pkg/draft/package/delete', { repo, package: pkg });

export const pkgDraftItemAdd = (
  repo: string,
  pkg: string,
  kind: PkgDraftItemKind,
  name: string,
  opts?: { event?: string; scope?: string },
) =>
  post<{ output: string }>('/api/pkg/draft/item/add', {
    repo,
    package: pkg,
    kind,
    name,
    ...(opts?.event ? { event: opts.event } : {}),
    ...(opts?.scope ? { scope: opts.scope } : {}),
  });

export const pkgDraftItemRead = (
  repo: string,
  pkg: string,
  kind: PkgDraftItemKind,
  name: string,
  scope?: string,
) =>
  apiGet<PkgDraftItemContent>('/api/pkg/draft/item', {
    repo,
    package: pkg,
    kind,
    name,
    ...(scope ? { scope } : {}),
  });

export const pkgDraftItemSave = (
  repo: string,
  pkg: string,
  kind: PkgDraftItemKind,
  name: string,
  content: string,
  scope?: string,
  event?: string,
) =>
  post<{ saved: boolean }>('/api/pkg/draft/item', {
    repo,
    package: pkg,
    kind,
    name,
    content,
    ...(scope ? { scope } : {}),
    ...(event ? { event } : {}),
  });

export const pkgDraftItemDelete = (
  repo: string,
  pkg: string,
  kind: PkgDraftItemKind,
  name: string,
  scope?: string,
) =>
  post<{ deleted: boolean }>('/api/pkg/draft/item/delete', {
    repo,
    package: pkg,
    kind,
    name,
    ...(scope ? { scope } : {}),
  });

export const pkgDraftSkillTree = (repo: string, pkg: string, name: string) =>
  apiGet<{ entries: PkgSkillEntry[] }>('/api/pkg/draft/skill/tree', {
    repo,
    package: pkg,
    name,
  }).then((result) => result.entries ?? []);

export const pkgDraftSkillFileRead = (repo: string, pkg: string, name: string, path: string) =>
  apiGet<PkgDraftItemContent>('/api/pkg/draft/skill/file', {
    repo,
    package: pkg,
    name,
    path,
  });

export const pkgDraftSkillFileSave = (
  repo: string,
  pkg: string,
  name: string,
  path: string,
  content: string,
) =>
  post<{ saved: boolean }>('/api/pkg/draft/skill/file', {
    repo,
    package: pkg,
    name,
    path,
    content,
  });

export const pkgDraftSkillFolderCreate = (repo: string, pkg: string, name: string, path: string) =>
  post<{ created: boolean }>('/api/pkg/draft/skill/folder', {
    repo,
    package: pkg,
    name,
    path,
  });

export const pkgDraftSkillPathDelete = (repo: string, pkg: string, name: string, path: string) =>
  post<{ deleted: boolean }>('/api/pkg/draft/skill/delete', {
    repo,
    package: pkg,
    name,
    path,
  });

export const pkgDraftGithubOwners = (credential: string) =>
  apiGet<{ owners: PkgGithubOwner[] }>('/api/pkg/draft/github/owners', { credential }).then(
    (r) => r.owners ?? [],
  );

// Repositories visible to a stored GitHub token (newest first, capped server
// side) — lets the user pick an existing package repo instead of typing its
// URL. The token stays on the bridge.
export const pkgDraftGithubRepos = (credential: string) =>
  apiGet<{ repos: PkgGithubRepo[] }>('/api/pkg/draft/github/repos', { credential }).then(
    (r) => r.repos ?? [],
  );

export const pkgDraftRepoConnect = (body: {
  mode: 'connect' | 'github';
  name: string;
  description?: string;
  url?: string;
  owner?: string;
  private?: boolean;
  credential?: string;
}) =>
  post<{ name: string; url: string; initialized: boolean; web_url?: string | null }>(
    '/api/pkg/draft/repo',
    body,
  );

export const pkgDraftPush = (repo: string, message: string, bump?: string) =>
  post<PkgDraftPushResult>('/api/pkg/draft/push', {
    repo,
    message,
    ...(bump ? { bump } : {}),
  });

// --- Declarative workspace packages (package blocks in workspace.wcl) ------
// Add/remove edit the declaration then converge inline; sync just converges.

export const wsPackageAdd = (
  workspaceId: string,
  decl: {
    name: string;
    repo?: string;
    version?: string;
    into?: string;
    worktrees?: boolean;
    git_exclude?: boolean;
  },
) => post<{ output: string }>('/api/workspace/package/add', { workspace_id: workspaceId, ...decl });

export const wsPackageRemove = (workspaceId: string, name: string) =>
  post<{ output: string }>('/api/workspace/package/remove', {
    workspace_id: workspaceId,
    name,
  });

export const wsPackagesSync = (workspaceId: string) =>
  post<{ output: string }>('/api/workspace/packages/sync', { workspace_id: workspaceId });

// --- Settings: subscription manager (aciddog-subman) -----------------------
// Bridge routes that shell out to aciddog-subman. Read routes pass the CLI's
// --json output through; mutations return a sanitized text tail in `output`.
// Interactive logins (claude/copilot/openai) go through a terminal pane
// instead — see OpenPaneArgs.subman_login.

export const submanAccounts = () =>
  apiGet<{ accounts: SubmanAccount[] }>('/api/subman/accounts', {}).then((r) => r.accounts ?? []);

// Usage reports for every stored account (parked accounts read their
// snapshot tokens server-side; the pill filters to active ones).
export const submanUsage = (provider?: string) =>
  apiGet<{ reports: SubmanUsageReport[] }>('/api/subman/usage', {
    all: 'true',
    ...(provider ? { provider } : {}),
  }).then((r) => r.reports ?? []);

export const submanSwitch = (provider: string, name: string) =>
  post<{ output: string }>('/api/subman/switch', { provider, name });

export const submanImport = (provider: string, name: string) =>
  post<{ output: string }>('/api/subman/import', { provider, name });

export const submanRemove = (provider: string, name: string) =>
  post<{ output: string }>('/api/subman/remove', { provider, name });

// Replace an account's model list (empty array = reset to provider defaults).
export const submanSetModels = (provider: string, name: string, models: string[]) =>
  post<{ output: string }>('/api/subman/models', { provider, name, models });

// Replace the harnesses an account is enabled for (the provider's home
// harness is always kept server-side).
export const submanSetHarnesses = (provider: string, name: string, harnesses: string[]) =>
  post<{ output: string }>('/api/subman/harnesses', { provider, name, harnesses });

// Scrape the account's models from its harness's /model picker (spawns a
// headless session server-side; can take a couple of minutes).
export const submanDiscoverModels = (provider: string, name: string) =>
  post<{ provider: string; name: string; models: string[] }>('/api/subman/discover_models', {
    provider,
    name,
  });

export const submanLoginKey = (name: string, apiKey: string) =>
  post<{ output: string }>('/api/subman/login_key', { name, api_key: apiKey });

// --- Task manager (aciddog-task) ---------------------------------------------
// Bridge routes that proxy the aciddog-task daemon's unix socket. When the
// daemon isn't running the bridge answers 503 `taskd_unavailable` — the store
// turns that into an offline hint rather than an error banner.

export const taskdUnavailable = (err: unknown): boolean =>
  err instanceof Error && err.message.includes('taskd_unavailable');

export const taskInfo = () => apiGet<{ available: boolean }>('/api/task/info', {});

// A board snapshot. Without `board`, the workspace's default board
// (auto-created from the defaults on first view); with it, that exact board.
export const taskBoard = (workspace: string, board?: string) =>
  apiGet<TaskBoard>('/api/task/board', board ? { workspace, board } : { workspace });

// A workspace's boards (default board first; materialized on first list).
export const taskBoards = (workspace: string) =>
  apiGet<{ boards: TaskBoardMeta[] }>('/api/task/boards', { workspace }).then(
    (r) => r.boards ?? [],
  );

export const taskBoardCreate = (workspace: string, name: string) =>
  post<{ board: TaskBoardMeta }>('/api/task/board/create', { workspace, name });

export const taskBoardRename = (id: string, name: string) =>
  post<{ board: TaskBoardMeta }>('/api/task/board/rename', { id, name });

// Deletes the board with all its columns and tasks.
export const taskBoardDelete = (board: string) =>
  post<{ deleted: string }>('/api/task/board/delete', { board });

export const taskGet = (id: string) =>
  apiGet<{ task: TaskItem; children: TaskItem[] }>('/api/task/task', { id });

// A board's archived cards, newest filed first. Deliberately its own fetch:
// archived cards are absent from the board snapshot, so they cannot be derived
// from the store.
export const taskArchived = (workspace: string, board?: string) =>
  apiGet<{ tasks: TaskItem[] }>(
    '/api/task/archived',
    board ? { workspace, board } : { workspace },
  ).then((r) => r.tasks ?? []);

// Archive every settled card in a column (the board's Done column). Cards that
// are assigned, blocked, queued, awaiting answers or still running an agent
// stay put and come back in `skipped`.
export const taskArchiveColumn = (column: string) =>
  post<{ archived: number; skipped: { task: string; reason: string }[] }>(
    '/api/task/archive_column',
    { column },
  );

// Restore an archived card (and its subtasks) to the column it was filed from.
export const taskUnarchive = (id: string) =>
  post<{ unarchived: number }>('/api/task/unarchive', { id });

// All registered agents, each carrying its `workspace` — mail views and
// per-workspace unread badges need the global list.
export const taskAgents = () =>
  apiGet<{ agents: TaskAgent[] }>('/api/task/agents', {}).then((r) => r.agents ?? []);

export const taskDefaultsGet = () =>
  apiGet<{ columns: TaskDefaultColumn[]; tags: TaskDefaultTag[] }>('/api/task/defaults', {});

export const taskDefaultsSet = (columns: TaskDefaultColumn[]) =>
  post<{ columns: TaskDefaultColumn[] }>('/api/task/defaults', { columns });

export const taskDefaultTagsSet = (tags: TaskDefaultTag[]) =>
  post<{ tags: TaskDefaultTag[] }>('/api/task/defaults', { tags });

// Unread counts per mailbox: { user: 2, 'a-…': 1 }.
export const taskUnread = () =>
  apiGet<{ counts: Record<string, number> }>('/api/task/mailboxes', {}).then((r) => r.counts ?? {});

// `user` → the user's inbox; an agent id → the whole user↔agent thread.
export const taskMailbox = (box: string) =>
  apiGet<{ messages: TaskMessage[] }>('/api/task/mailbox', { box }).then((r) => r.messages ?? []);

export const taskCreate = (args: {
  // Target board id; `workspace` alone targets its default board.
  board?: string;
  workspace: string;
  title: string;
  description?: string;
  parent?: string;
  column?: string;
  repository?: string;
  tags?: string[];
}) => post<{ task: TaskItem }>('/api/task/create', args);

export const taskUpdate = (
  id: string,
  fields: { title?: string; description?: string; repository?: string | null; tags?: string[] },
) => post<{ task: TaskItem }>('/api/task/update', { id, ...fields });

export const taskDelete = (id: string, recurse = false) =>
  post<{ deleted: string }>('/api/task/delete', { id, recurse });

export const taskMove = (id: string, to: string) =>
  post<{ task: TaskItem }>('/api/task/move', { id, to });

export const taskAssign = (id: string, agent: string) =>
  post<{ task: TaskItem }>('/api/task/assign', { id, agent });

export const taskUnassign = (id: string) => post<{ task: TaskItem }>('/api/task/unassign', { id });

// Move a task (and its subtasks) to another board — it lands in the target's
// first column, unassigned. Target: a board id, or a workspace id for that
// workspace's default board.
export const taskReassign = (id: string, target: { board?: string; workspace?: string }) =>
  post<{ task: TaskItem }>('/api/task/reassign', { id, ...target });

// An optional attachment rides on the entry: reference an existing task
// attachment by id/name, or upload a new file inline.
export const taskWorklog = (
  id: string,
  text: string,
  attachment?: { file: string } | { name: string; mime?: string; data: string },
) =>
  post<{ task: TaskItem }>('/api/task/worklog', {
    id,
    text,
    ...(attachment ? { attachment } : {}),
  });

// Task file attachments. Payloads are pure base64 (no data-URL prefix) both
// directions; `file` addresses an attachment by id or name.
export const taskAttachmentAdd = (id: string, name: string, mime: string, dataBase64: string) =>
  post<{ task: TaskItem; attachment: TaskAttachment }>('/api/task/attachment/add', {
    id,
    name,
    mime,
    data_base64: dataBase64,
  });

export const taskAttachmentGet = (id: string, file: string) =>
  post<{ attachment: TaskAttachment; data: string }>('/api/task/attachment/get', { id, file });

export const taskAttachmentUpdate = (
  id: string,
  file: string,
  fields: { name?: string; mime?: string; data_base64?: string },
) =>
  post<{ task: TaskItem; attachment: TaskAttachment }>('/api/task/attachment/update', {
    id,
    file,
    ...fields,
  });

export const taskAttachmentRemove = (id: string, file: string) =>
  post<{ task: TaskItem; removed: TaskAttachment }>('/api/task/attachment/remove', { id, file });

// Read a picked File as pure base64 (the data-URL prefix stripped).
export async function fileToBase64(file: Blob): Promise<string> {
  const dataUrl = await blobToDataUrl(file);
  const idx = dataUrl.indexOf(';base64,');
  return idx >= 0 ? dataUrl.slice(idx + ';base64,'.length) : dataUrl;
}

// Block a card for manual attention. The bridge defaults a missing reason to
// "Blocked by user". Blocked cards hold no WIP slot and are never dispatched.
export const taskBlock = (id: string, reason?: string) =>
  post<{ task: TaskItem }>('/api/task/block', reason ? { id, reason } : { id });

// Clear a reason-only block. Refused (409) while unanswered questions remain
// — answering them is the unblock. The card re-enters its column through the
// WIP check: it queues when the column is full, else column automation runs.
export const taskUnblock = (id: string) => post<{ task: TaskItem }>('/api/task/unblock', { id });

// Submit answers to a card's questions (any unanswered subset). Answering the
// last open question unblocks the card and notifies the assigned agent.
export const taskAnswerQuestions = (
  id: string,
  answers: Array<{ question: string; selected?: string[]; text?: string; follow_up?: string }>,
) => post<{ task: TaskItem }>('/api/task/questions/answer', { id, answers });

export const chatLogs = (workspaceId: string) =>
  apiGet<{ logs: ChatLogManifest[] }>('/api/chatlogs', { workspace_id: workspaceId }).then(
    (r) => r.logs ?? [],
  );

export const chatLogRead = (workspaceId: string, id: string, after = 0) =>
  apiGet<{ manifest: ChatLogManifest; records: ChatLogRecord[] }>('/api/chatlogs/read', {
    workspace_id: workspaceId,
    id,
    after: String(after),
    limit: '2000',
  });

export const chatLogDelete = (workspaceId: string, id: string) =>
  post<void>('/api/chatlogs/delete', { workspace_id: workspaceId, id });

export const chatLogAsset = (workspaceId: string, id: string, name: string) =>
  apiGet<{ name: string; data: string }>('/api/chatlogs/asset', {
    workspace_id: workspaceId,
    id,
    name,
  });

export const taskColumnCreate = (
  board: string,
  name: string,
  opts?: {
    after?: string;
    description?: string;
    agent?: string;
    script?: string;
    max_tasks?: number;
  },
) => post<{ column: TaskColumn }>('/api/task/column/create', { board, name, ...opts });

// `transitions: null` / `agent: null` / `max_tasks: null` clear; absent
// fields are left alone.
export const taskColumnUpdate = (
  id: string,
  fields: {
    name?: string;
    description?: string;
    transitions?: string[] | null;
    order?: number;
    agent?: string | null;
    script?: string | null;
    max_tasks?: number | null;
  },
) => post<{ column: TaskColumn }>('/api/task/column/update', { id, ...fields });

export const taskColumnDelete = (id: string) =>
  post<{ column: TaskColumn }>('/api/task/column/delete', { id });

export const taskTagCreate = (board: string, name: string, color: TaskTagColor) =>
  post<{ tag: TaskTag }>('/api/task/tag/create', { board, name, color });
export const taskTagUpdate = (id: string, fields: { name?: string; color?: TaskTagColor }) =>
  post<{ tag: TaskTag }>('/api/task/tag/update', { id, ...fields });
export const taskTagDelete = (id: string) => post<{ tag: TaskTag }>('/api/task/tag/delete', { id });
export const taskTagsAddDefaults = (board: string) =>
  post<{ tags: TaskTag[] }>('/api/task/tag/add_defaults', { board });

export interface MailSendOpts {
  subject?: string;
  task?: string;
  attachments?: { name: string; mime?: string; data_base64: string }[];
}

export const taskMailSend = (to: string, body: string, opts: MailSendOpts = {}) =>
  post<{ message: TaskMessage }>('/api/task/mailbox/send', { to, body, ...opts });

export const taskMailAck = (ids: string[]) =>
  post<{ acked: number }>('/api/task/mailbox/ack', { ids });

export const taskMailArchive = (ids: string[]) =>
  post<{ archived: number }>('/api/task/mailbox/archive', { ids });

export const taskMailUnarchive = (ids: string[]) =>
  post<{ unarchived: number }>('/api/task/mailbox/unarchive', { ids });

export const taskMailAttachmentGet = (message: string, file: string) =>
  post<{ attachment: TaskAttachment; data: string }>('/api/task/mailbox/attachment/get', {
    message,
    file,
  });

// A workspace's chat sessions (open and closed).
export const taskChats = (workspace: string) =>
  apiGet<{ chats: TaskChat[] }>('/api/task/chats', { workspace }).then((r) => r.chats ?? []);

export const taskChatGet = (id: string) =>
  apiGet<{ chat: TaskChat; messages: TaskChatMessage[] }>('/api/task/chat', { id });

// Participants are agent definition names; the bridge maps them to mailbox ids.
export const taskChatCreate = (workspace: string, title: string, participants: string[]) =>
  post<{ chat: TaskChat }>('/api/task/chat/create', { workspace, title, participants });

export const taskChatPost = (id: string, body: string) =>
  post<{ message: TaskChatMessage }>('/api/task/chat/post', { id, body });

export const taskChatClose = (id: string) =>
  post<{ chat: TaskChat }>('/api/task/chat/close', { id });

function blobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result as string);
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}
