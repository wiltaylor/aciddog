// HTTP client for the bridge. Holds the JWT, attaches it to every request, and
// invokes a handler on 401 so the app can drop back to the login screen.

import type {
  Agent,
  FsList,
  FsRead,
  GitStatus,
  Pane,
  PaneLayout,
  PaneRead,
  Tab,
  Workspace,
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
  herdr: 'connected' | 'down';
  features?: { desktop?: boolean; preview?: boolean };
  previewDefaultUrl?: string;
}

export async function health(): Promise<HealthResult> {
  const res = await fetch('/api/health');
  return res.json();
}

// Generic guarded passthrough to a herdr socket method. Returns the `result`
// object the bridge forwards.
export async function rpc<T = any>(
  method: string,
  params: Record<string, unknown> = {},
): Promise<T> {
  const headers: Record<string, string> = { 'content-type': 'application/json' };
  if (authToken) headers.authorization = `Bearer ${authToken}`;

  const res = await fetch('/api/rpc', {
    method: 'POST',
    headers,
    body: JSON.stringify({ method, params }),
  });

  if (res.status === 401) {
    onUnauthorized();
    throw new Error('Session expired');
  }

  const data = await res.json().catch(() => ({}));
  if (!res.ok) {
    throw new Error(data?.error?.message ?? `${method} failed`);
  }
  return data as T;
}

export const listWorkspaces = () =>
  rpc<{ workspaces: Workspace[] }>('workspace.list').then((r) => r.workspaces ?? []);

export const listTabs = (workspaceId: string) =>
  rpc<{ tabs: Tab[] }>('tab.list', { workspace_id: workspaceId }).then((r) => r.tabs ?? []);

export const listPanes = (workspaceId?: string) =>
  rpc<{ panes: Pane[] }>('pane.list', workspaceId ? { workspace_id: workspaceId } : {}).then(
    (r) => r.panes ?? [],
  );

export const listAgents = () =>
  rpc<{ agents: Agent[] }>('agent.list').then((r) => r.agents ?? []);

export const readPane = (paneId: string, source = 'recent', lines = 200, format = 'text') =>
  rpc<{ read: PaneRead }>('pane.read', { pane_id: paneId, source, lines, format }).then(
    (r) => r.read,
  );

export const sendPaneText = (paneId: string, text: string) =>
  rpc('pane.send_text', { pane_id: paneId, text });

// herdr expects `keys` as an array of key names, e.g. ['enter'], ['ctrl+c'].
export const sendPaneKeys = (paneId: string, keys: string[]) =>
  rpc('pane.send_keys', { pane_id: paneId, keys });

export const paneLayout = (paneId: string) =>
  rpc<{ layout: PaneLayout }>('pane.layout', { pane_id: paneId }).then((r) => r.layout);

// --- structural mutations -------------------------------------------------
// Note the differing target-id field names, verified against the live socket:
// pane.split uses `target_pane_id`; everything else uses `<entity>_id`.

export const createWorkspace = (label?: string) =>
  rpc<{ workspace: Workspace }>('workspace.create', label ? { label } : {}).then(
    (r) => r.workspace,
  );

export const createTab = (workspaceId: string, label?: string) =>
  rpc<{ tab: Tab }>('tab.create', label ? { workspace_id: workspaceId, label } : { workspace_id: workspaceId }).then(
    (r) => r.tab,
  );

export const splitPane = (paneId: string, direction: 'right' | 'down', ratio = 0.5) =>
  rpc<{ pane: Pane }>('pane.split', { target_pane_id: paneId, direction, ratio }).then(
    (r) => r.pane,
  );

export const closeWorkspace = (workspaceId: string) =>
  rpc('workspace.close', { workspace_id: workspaceId });

export const closeTab = (tabId: string) => rpc('tab.close', { tab_id: tabId });

export const closePane = (paneId: string) => rpc('pane.close', { pane_id: paneId });

export const renameWorkspace = (workspaceId: string, label: string) =>
  rpc('workspace.rename', { workspace_id: workspaceId, label });

export const renameTab = (tabId: string, label: string) =>
  rpc('tab.rename', { tab_id: tabId, label });

export const renamePane = (paneId: string, label: string) =>
  rpc('pane.rename', { pane_id: paneId, label });

// Send a pasted image to a pane's agent: the bridge writes it to a file and
// injects the path into the pane. Returns { path }.
export async function sendImageToPane(
  paneId: string,
  blob: Blob,
): Promise<{ path: string }> {
  const dataUrl = await blobToDataUrl(blob);
  const ext = (blob.type.split('/')[1] || 'png').replace(/[^a-z0-9]/gi, '');
  const headers: Record<string, string> = { 'content-type': 'application/json' };
  if (authToken) headers.authorization = `Bearer ${authToken}`;
  const res = await fetch('/api/agent/image', {
    method: 'POST',
    headers,
    body: JSON.stringify({ pane_id: paneId, filename: `paste.${ext}`, data_base64: dataUrl }),
  });
  if (res.status === 401) {
    onUnauthorized();
    throw new Error('Session expired');
  }
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data?.error?.message ?? 'image upload failed');
  return data as { path: string };
}

// --- filesystem / git (read-only, for the Files tab) ---------------------

async function apiGet<T>(path: string, params: Record<string, string>): Promise<T> {
  const qs = new URLSearchParams(params).toString();
  const headers: Record<string, string> = {};
  if (authToken) headers.authorization = `Bearer ${authToken}`;
  const res = await fetch(`${path}?${qs}`, { headers });
  if (res.status === 401) {
    onUnauthorized();
    throw new Error('Session expired');
  }
  const data = await res.json().catch(() => ({}));
  if (!res.ok) throw new Error(data?.error?.message ?? `${path} failed`);
  return data as T;
}

export const fsList = (path: string) => apiGet<FsList>('/api/fs/list', { path });
export const fsRead = (path: string) => apiGet<FsRead>('/api/fs/read', { path });
export const gitStatus = (dir: string) => apiGet<GitStatus>('/api/git/status', { dir });
export const gitDiff = (dir: string, path: string) =>
  apiGet<{ diff: string }>('/api/git/diff', { dir, path });

// Report this browser's terminals-view size (in character cells); the bridge
// sizes herdr to the smallest across connected browsers.
export function reportViewport(id: string, cols: number, rows: number): void {
  const headers: Record<string, string> = { 'content-type': 'application/json' };
  if (authToken) headers.authorization = `Bearer ${authToken}`;
  void fetch('/api/terminal/viewport', {
    method: 'POST',
    headers,
    body: JSON.stringify({ id, cols, rows }),
  }).catch(() => {});
}

// Ensure a workspace's isolated desktop is running; returns its display number
// (the websockify ?token). 0 on failure.
export async function ensureDesktop(workspaceId: string): Promise<number> {
  const headers: Record<string, string> = { 'content-type': 'application/json' };
  if (authToken) headers.authorization = `Bearer ${authToken}`;
  const res = await fetch('/api/desktop/ensure', {
    method: 'POST',
    headers,
    body: JSON.stringify({ workspace_id: workspaceId }),
  });
  if (res.status === 401) {
    onUnauthorized();
    throw new Error('Session expired');
  }
  const data = await res.json().catch(() => ({}));
  return typeof data?.number === 'number' ? data.number : 0;
}

function blobToDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader.result as string);
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}
