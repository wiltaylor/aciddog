// HTTP client for the bridge. Holds the JWT, attaches it to every request, and
// invokes a handler on 401 so the app can drop back to the login screen.

import type {
  BridgeState,
  FsList,
  FsRead,
  GitStatus,
  Pane,
  PaneKind,
  SplitDir,
  SplitPosition,
} from './types';

const TOKEN_KEY = 'herdr_jwt';
const EXPIRES_KEY = 'herdr_jwt_expires';

let authToken: string | null = localStorage.getItem(TOKEN_KEY);
let onUnauthorized: () => void = () => {};

export function setAuthToken(token: string | null, expiresAt?: number) {
  authToken = token;
  if (token) {
    localStorage.setItem(TOKEN_KEY, token);
    if (expiresAt) localStorage.setItem(EXPIRES_KEY, String(expiresAt));
  } else {
    localStorage.removeItem(TOKEN_KEY);
    localStorage.removeItem(EXPIRES_KEY);
  }
}

export function getAuthToken(): string | null {
  return authToken;
}

// True when the stored token is past its login-reported expiry (unknown expiry
// counts as valid — the bridge 401s if it isn't).
export function tokenExpired(): boolean {
  const raw = localStorage.getItem(EXPIRES_KEY);
  if (!raw) return false;
  const exp = Number(raw);
  return Number.isFinite(exp) && exp > 0 && Date.now() / 1000 >= exp;
}

export function setUnauthorizedHandler(fn: () => void) {
  onUnauthorized = fn;
}

// Drop to the login screen (used when the token expires with only the SSE
// connection open, where no fetch ever sees a 401).
export function forceUnauthorized(): void {
  onUnauthorized();
}

export interface LoginResult {
  token: string;
  expiresAt: number;
}

export async function login(user: string, pass: string): Promise<LoginResult> {
  const res = await fetch('/api/auth/login', {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify({ user, pass }),
  });
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error(data?.error?.message ?? 'Login failed');
  }
  return data as LoginResult;
}

export interface HealthResult {
  status?: string;
  features?: { desktop?: boolean; preview?: boolean };
  previewDefaultUrl?: string;
  // Public Cloudflare tunnel URL, when the container runs one.
  tunnelUrl?: string | null;
}

export async function health(): Promise<HealthResult> {
  const res = await fetch('/api/health');
  return res.json();
}

// Attach the token and funnel 401s into the unauthorized handler — the one
// place this logic lives.
async function authedFetch(path: string, init: RequestInit = {}): Promise<Response> {
  const headers = new Headers(init.headers);
  if (authToken) headers.set('authorization', `Bearer ${authToken}`);
  const res = await fetch(path, { ...init, headers });
  if (res.status === 401) {
    onUnauthorized();
    throw new Error('Session expired');
  }
  return res;
}

// authedFetch + JSON body/response + error unwrapping.
async function authedJson<T>(path: string, init: RequestInit, failMsg: string): Promise<T> {
  const res = await authedFetch(path, init);
  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error((data as ErrorBody)?.error?.message ?? failMsg);
  }
  return data as T;
}

interface ErrorBody {
  error?: { message?: string };
}

function jsonInit(body: unknown): RequestInit {
  return {
    method: 'POST',
    headers: { 'content-type': 'application/json' },
    body: JSON.stringify(body),
  };
}

// --- session state + mutations ---------------------------------------------
// The bridge owns the workspace/tab/pane model; every mutation broadcasts a
// `state_changed` SSE event, after which clients re-fetch the snapshot.

export const fetchState = () => authedJson<BridgeState>('/api/state', {}, 'state fetch failed');

export const createWorkspace = (name?: string) =>
  authedJson<{ workspace_id: string }>(
    '/api/workspace/create',
    jsonInit(name ? { name } : {}),
    'workspace create failed',
  ).then((r) => r.workspace_id);

export const closeWorkspace = (workspaceId: string) =>
  authedJson<void>(
    '/api/workspace/close',
    jsonInit({ workspace_id: workspaceId }),
    'workspace close failed',
  );

export const renameWorkspace = (workspaceId: string, name: string) =>
  authedJson<void>(
    '/api/workspace/rename',
    jsonInit({ workspace_id: workspaceId, name }),
    'workspace rename failed',
  );

export const createTab = (workspaceId: string, name?: string) =>
  authedJson<{ tab_id: string }>(
    '/api/tab/create',
    jsonInit(name ? { workspace_id: workspaceId, name } : { workspace_id: workspaceId }),
    'tab create failed',
  ).then((r) => r.tab_id);

export const closeTab = (tabId: string) =>
  authedJson<void>('/api/tab/close', jsonInit({ tab_id: tabId }), 'tab close failed');

export const renameTab = (tabId: string, name: string) =>
  authedJson<void>('/api/tab/rename', jsonInit({ tab_id: tabId, name }), 'tab rename failed');

export interface OpenPaneArgs {
  tab_id: string;
  kind: PaneKind;
  cwd?: string;
  url?: string;
  // Split this pane (default: the tab's focused pane, row-wise after).
  target?: { pane_id: string; dir: SplitDir; position?: SplitPosition };
}

export const openPane = (args: OpenPaneArgs) =>
  authedJson<Pane>('/api/pane/open', jsonInit(args), 'pane open failed');

export const closePane = (paneId: string) =>
  authedJson<void>('/api/pane/close', jsonInit({ pane_id: paneId }), 'pane close failed');

export const renamePane = (paneId: string, title: string) =>
  authedJson<void>('/api/pane/rename', jsonInit({ pane_id: paneId, title }), 'pane rename failed');

export const focusPane = (paneId: string) =>
  authedJson<void>('/api/pane/focus', jsonInit({ pane_id: paneId }), 'pane focus failed');

export const setPaneUrl = (paneId: string, url: string) =>
  authedJson<void>('/api/pane/set_url', jsonInit({ pane_id: paneId, url }), 'set url failed');

export const setSplitRatio = (tabId: string, splitId: number, ratio: number) =>
  authedJson<void>(
    '/api/layout/ratio',
    jsonInit({ tab_id: tabId, split_id: splitId, ratio }),
    'ratio update failed',
  );

// WebSocket URL for a terminal pane's byte stream. The JWT rides in the query
// (browsers can't set headers on WebSockets) like /websockify's `&auth=`.
export function termSocketUrl(paneId: string): string {
  const proto = location.protocol === 'https:' ? 'wss' : 'ws';
  const token = encodeURIComponent(getAuthToken() ?? '');
  return `${proto}://${location.host}/api/term/${encodeURIComponent(paneId)}?token=${token}`;
}

// Send a pasted image to a pane's agent: the bridge writes it to a file and
// injects the path into the pane. Returns { path }.
export async function sendImageToPane(paneId: string, blob: Blob): Promise<{ path: string }> {
  const dataUrl = await blobToDataUrl(blob);
  const ext = (blob.type.split('/')[1] || 'png').replace(/[^a-z0-9]/gi, '');
  return authedJson<{ path: string }>(
    '/api/agent/image',
    jsonInit({ pane_id: paneId, filename: `paste.${ext}`, data_base64: dataUrl }),
    'image upload failed',
  );
}

// --- filesystem / git (Files tab + Settings editors) ----------------------

function apiGet<T>(path: string, params: Record<string, string>): Promise<T> {
  const qs = new URLSearchParams(params).toString();
  return authedJson<T>(`${path}?${qs}`, {}, `${path} failed`);
}

export const fsList = (path: string) => apiGet<FsList>('/api/fs/list', { path });
export const fsRead = (path: string) => apiGet<FsRead>('/api/fs/read', { path });
export const fsWrite = (path: string, content: string) =>
  authedJson<{ path: string; ok: boolean }>(
    '/api/fs/write',
    jsonInit({ path, content }),
    'save failed',
  );
export const gitStatus = (dir: string) => apiGet<GitStatus>('/api/git/status', { dir });
export const gitDiff = (dir: string, path: string) =>
  apiGet<{ diff: string }>('/api/git/diff', { dir, path });

// Ensure a workspace's isolated desktop is running; returns its display number
// (the websockify ?token). 0 on failure (callers show "disconnected").
export async function ensureDesktop(workspaceId: string): Promise<number> {
  try {
    const data = await authedJson<{ number?: unknown }>(
      '/api/desktop/ensure',
      jsonInit({ workspace_id: workspaceId }),
      'desktop ensure failed',
    );
    return typeof data.number === 'number' ? data.number : 0;
  } catch {
    return 0;
  }
}

// --- Settings: plugin/marketplace manager ---------------------------------
// Dedicated bridge routes that shell out to the agent CLIs (claude/pi/omp).

export interface AgentCapabilities {
  marketplaces: boolean;
  installBySource: boolean;
  enableDisable: boolean;
  scopes: string[];
}

export interface AgentInfo {
  id: string;
  label: string;
  installed: boolean;
  configDir: string;
  capabilities: AgentCapabilities | null;
}

export const pluginAgents = () =>
  authedJson<{ agents: AgentInfo[] }>('/api/plugins/agents', {}, 'agent list failed').then(
    (r) => r.agents ?? [],
  );

export const marketplaceList = (agent: string) =>
  apiGet<{ marketplaces: unknown }>('/api/plugins/marketplaces', { agent });

export const marketplaceAdd = (agent: string, source: string) =>
  authedJson<{ ok: boolean; marketplaces: unknown }>(
    '/api/plugins/marketplaces/add',
    jsonInit({ agent, source }),
    'marketplace add failed',
  );

export const marketplaceRemove = (agent: string, name: string) =>
  authedJson<{ ok: boolean }>(
    '/api/plugins/marketplaces/remove',
    jsonInit({ agent, name }),
    'marketplace remove failed',
  );

export const marketplaceUpdate = (agent: string, name?: string) =>
  authedJson<{ ok: boolean; output: unknown }>(
    '/api/plugins/marketplaces/update',
    jsonInit(name ? { agent, name } : { agent }),
    'marketplace update failed',
  );

export const pluginCatalog = (agent: string, marketplace?: string) =>
  apiGet<{ catalog: unknown }>(
    '/api/plugins/catalog',
    marketplace ? { agent, marketplace } : { agent },
  );

export const pluginInstalled = (agent: string, projectDir?: string) =>
  apiGet<{ plugins: unknown }>(
    '/api/plugins/installed',
    projectDir ? { agent, project_dir: projectDir } : { agent },
  );

export interface PluginOpArgs {
  agent: string;
  plugin?: string;
  marketplace?: string;
  source?: string;
  scope: 'user' | 'project' | 'local';
  project_dir?: string;
}

export const pluginOp = (op: 'install' | 'uninstall' | 'enable' | 'disable', args: PluginOpArgs) =>
  authedJson<{ ok: boolean; output: unknown }>(
    `/api/plugins/${op}`,
    jsonInit(args),
    `plugin ${op} failed`,
  );

function blobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result as string);
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}
