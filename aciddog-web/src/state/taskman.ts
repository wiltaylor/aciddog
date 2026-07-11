// Task-manager state: the active workspace's kanban board plus the global
// agent list and the user's inbox (per-workspace mail + unread badges),
// served by the aciddog-task daemon through the bridge's /api/task/* routes.
// One module-level store feeds the workspace Board/Mail views and the sidebar
// unread badges (precedent: subman.ts). Live updates arrive as `task_changed`
// bus events (wired in session.ts) and converge via a debounced, kind-scoped
// refetch — the same server-owns-the-model pattern as the session store.

import { createStore, reconcile } from 'solid-js/store';

import {
  taskAgents,
  taskBoard,
  taskGet,
  taskInfo,
  taskMailAck,
  taskMailbox,
  taskUnread,
  taskdUnavailable,
} from '../api/client';
import type { TaskAgent, TaskColumn, TaskItem, TaskMessage, TaskTag } from '../api/types';

export interface TaskmanState {
  // Daemon reachable (from /api/task/info + `daemon` events). While false the
  // board/mail views show an offline hint instead of data or error banners.
  available: boolean;
  loaded: boolean;
  error: string | null;
  // The board being viewed == the active workspace id.
  workspace: string | null;
  // Board-scoped data (this workspace's agents + unscoped ones).
  columns: TaskColumn[];
  tags: TaskTag[];
  tasks: TaskItem[];
  agents: TaskAgent[];
  // Every registered agent, for mail grouping and per-workspace badges.
  allAgents: TaskAgent[];
  // Unread counts per mailbox ('user' + agent ids).
  unread: Record<string, number>;
  // The user's whole inbox — per-workspace unread derives from sender agents.
  userInbox: TaskMessage[];
  // The mailbox open in the Mail page and its messages.
  selectedBox: string | null;
  thread: TaskMessage[];
  // The task open in the detail drawer.
  detailId: string | null;
  detail: { task: TaskItem; children: TaskItem[] } | null;
}

// Badge for an agent row: offline agents are neutral, online ones surface
// their live aciddog-run state (unknown → plain "online"). Duplicates the
// tone mapping in session.ts's agentBadge — importing it would create a
// session ↔ taskman module cycle (session.ts wires our task_changed events).
export type BadgeTone = 'neutral' | 'success' | 'warning' | 'danger' | 'info' | 'accent';
export function taskAgentBadge(agent: TaskAgent): { label: string; tone: BadgeTone } {
  if (agent.status === 'offline') return { label: 'offline', tone: 'neutral' };
  switch (agent.run_state) {
    case 'idle':
      return { label: 'idle', tone: 'success' };
    case 'working':
      return { label: 'working', tone: 'info' };
    case 'blocked':
      return { label: 'blocked', tone: 'warning' };
    case 'waiting_subagents':
      return { label: 'subagents', tone: 'neutral' };
    case 'error':
      return { label: 'error', tone: 'danger' };
    default:
      return { label: 'online', tone: 'success' };
  }
}

export function createTaskmanStore() {
  const [state, setState] = createStore<TaskmanState>({
    available: false,
    loaded: false,
    error: null,
    workspace: null,
    columns: [],
    tags: [],
    tasks: [],
    agents: [],
    allAgents: [],
    unread: {},
    userInbox: [],
    selectedBox: null,
    thread: [],
    detailId: null,
    detail: null,
  });

  let refreshTimer: number | undefined;
  const pendingKinds = new Set<string>();
  let started = false;

  // Errors: a missing daemon flips `available` quietly; auth failures are the
  // app shell's problem (the 401 handler drops to the login screen — banner
  // noise here would outlive the re-login, this store being a singleton);
  // anything else lands in the error banner. A success clears stale banners.
  async function guard<T>(fn: () => Promise<T>): Promise<T | undefined> {
    try {
      const result = await fn();
      setState({ available: true, error: null });
      return result;
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      if (taskdUnavailable(err)) {
        setState('available', false);
      } else if (!message.includes('unauthorized')) {
        setState('error', message);
      }
      return undefined;
    }
  }

  async function loadBoard() {
    const ws = state.workspace;
    if (!ws) return;
    const board = await guard(() => taskBoard(ws));
    // The user may have switched workspaces while the fetch was in flight.
    if (board && state.workspace === ws) {
      setState({
        columns: board.columns ?? [],
        tags: board.tags ?? [],
        tasks: board.tasks ?? [],
        agents: board.agents ?? [],
        loaded: true,
      });
    }
  }

  async function loadAgents() {
    const agents = await guard(taskAgents);
    if (agents) setState('allAgents', agents);
  }

  async function loadUnread() {
    const unread = await guard(taskUnread);
    // reconcile: plain setState would *merge*, so a mailbox whose unread
    // count drops to zero (key absent from the response) would never clear.
    if (unread) setState('unread', reconcile(unread));
  }

  async function loadUserInbox() {
    const messages = await guard(() => taskMailbox('user'));
    if (messages) setState('userInbox', messages);
  }

  async function loadThread() {
    const box = state.selectedBox;
    if (!box) return;
    const messages = await guard(() => taskMailbox(box));
    if (messages && state.selectedBox === box) setState('thread', messages);
  }

  async function loadDetail() {
    const id = state.detailId;
    if (!id) return;
    const detail = await guard(() => taskGet(id));
    if (detail && state.detailId === id) setState('detail', detail);
    // Deleted (or reassigned away) under us → close the drawer.
    if (!detail && state.detailId === id && !state.tasks.some((t) => t.id === id)) {
      setState({ detailId: null, detail: null });
    }
  }

  async function loadAll() {
    await Promise.all([loadBoard(), loadAgents(), loadUnread(), loadUserInbox()]);
    await Promise.all([loadThread(), loadDetail()]);
  }

  // Point the store at a workspace's board. Called from App.tsx whenever the
  // active workspace changes; resets board-scoped state and refetches.
  function setWorkspace(id: string | null) {
    if (state.workspace === id) return;
    setState({
      workspace: id,
      columns: [],
      tags: [],
      tasks: [],
      agents: [],
      loaded: false,
      detailId: null,
      detail: null,
      selectedBox: null,
      thread: [],
    });
    if (id && state.available) void loadBoard();
  }

  // Re-check daemon availability and reload when it's up. Called on first
  // touch, when a board/mail view opens, and on event-socket reconnects —
  // the bridge only *publishes* availability transitions, so a browser that
  // was away (page loaded during downtime, laptop slept, container restarted)
  // must ask again rather than trust its cached `available: false`.
  async function recheck() {
    const info = await guard(taskInfo);
    setState('available', !!info?.available);
    if (info?.available) await loadAll();
  }

  // First touch from App.tsx: availability + unread badges, and the full data
  // set once the daemon is reachable. Idempotent.
  async function start() {
    if (started) return;
    started = true;
    await recheck();
  }

  // A `task_changed` bus event: refetch what the kind implicates, debounced
  // 500 ms so event bursts (multi-step mutations) collapse into one round.
  function notifyTaskChanged(data: unknown) {
    const ev = (data ?? {}) as Record<string, unknown>;
    const kind = typeof ev.kind === 'string' ? ev.kind : '';
    if (kind === 'daemon') {
      const up = ev.available === true;
      setState('available', up);
      if (!up) return;
    }
    pendingKinds.add(kind);
    if (refreshTimer != null) return;
    refreshTimer = window.setTimeout(() => {
      refreshTimer = undefined;
      const kinds = [...pendingKinds];
      pendingKinds.clear();
      const wants = (prefix: string) => kinds.some((k) => k.startsWith(prefix) || k === 'daemon');
      const jobs: Promise<void>[] = [];
      if (wants('task.') || wants('column.') || wants('tag.') || wants('board.') || wants('agent.'))
        jobs.push(loadBoard());
      if (wants('agent.')) jobs.push(loadAgents());
      if (wants('message.')) jobs.push(loadUnread(), loadUserInbox(), loadThread());
      if (wants('task.')) jobs.push(loadDetail());
      void Promise.all(jobs);
    }, 500);
  }

  function stop() {
    if (refreshTimer != null) {
      clearTimeout(refreshTimer);
      refreshTimer = undefined;
    }
  }

  // --- selection ------------------------------------------------------------

  async function openTask(id: string | null) {
    setState({ detailId: id, detail: null });
    if (id) await loadDetail();
  }

  // Open a mailbox. Acking is the Mail page's job — it acks only the messages
  // visible in its workspace filter (see ackUser).
  async function openBox(box: string | null) {
    setState({ selectedBox: box, thread: [] });
    if (box) await loadThread();
  }

  // Acknowledge specific user-inbox messages (the Mail page passes the ids
  // it is actually displaying for its workspace).
  async function ackUser(ids: string[]) {
    if (ids.length === 0) return;
    await guard(() => taskMailAck(ids));
    await Promise.all([loadUnread(), loadUserInbox()]);
  }

  function clearError() {
    setState('error', null);
  }

  // Mutations live in the components (thin client calls); the store converges
  // through task_changed events. `mutate` wraps them with the shared error
  // handling and an immediate scoped refetch for snappier same-client UX.
  async function mutate<T>(fn: () => Promise<T>): Promise<T | undefined> {
    const result = await guard(fn);
    if (result !== undefined) notifyTaskChanged({ kind: 'task.local' });
    return result;
  }

  // --- workspace-scoped derivations ------------------------------------------

  // Agents usable on a workspace's board: its own plus unscoped CLI agents.
  function agentsFor(ws: string): TaskAgent[] {
    return state.allAgents.filter((a) => !a.workspace || a.workspace === ws);
  }

  // Unread user-inbox messages sent by this workspace's agents (strict
  // workspace match: unscoped agents' mail would otherwise badge every
  // workspace at once).
  function unreadForWorkspace(ws: string): number {
    const senders = new Set(state.allAgents.filter((a) => a.workspace === ws).map((a) => a.id));
    return state.userInbox.filter((m) => !m.acked_at && senders.has(m.from)).length;
  }

  return {
    state,
    start,
    recheck,
    stop,
    loadAll,
    setWorkspace,
    notifyTaskChanged,
    openTask,
    openBox,
    ackUser,
    clearError,
    guard,
    mutate,
    agentsFor,
    unreadForWorkspace,
  };
}

export type TaskmanStore = ReturnType<typeof createTaskmanStore>;

// The app-wide instance (one app, many consumers — board/mail views + sidebar).
export const taskman = createTaskmanStore();
