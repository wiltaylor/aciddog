// Task-manager state: the kanban board, agents, templates and mailboxes
// served by the aciddog-task daemon through the bridge's /api/task/* routes.
// One module-level store feeds the Tasks section and the topbar unread badge
// (precedent: subman.ts). Live updates arrive as `task_changed` bus events
// (wired in session.ts) and converge via a debounced, kind-scoped refetch —
// the same server-owns-the-model pattern as the session store.

import { createMemo } from 'solid-js';
import { createStore, reconcile } from 'solid-js/store';

import {
  taskBoard,
  taskGet,
  taskInfo,
  taskMailAck,
  taskMailbox,
  taskTemplates,
  taskUnread,
  taskdUnavailable,
} from '../api/client';
import type { TaskAgent, TaskColumn, TaskItem, TaskMessage, TaskTemplate } from '../api/types';

export interface TaskmanState {
  // Daemon reachable (from /api/task/info + `daemon` events). While false the
  // section shows an offline hint instead of data or error banners.
  available: boolean;
  loaded: boolean;
  error: string | null;
  columns: TaskColumn[];
  tasks: TaskItem[];
  agents: TaskAgent[];
  templates: TaskTemplate[];
  // Unread counts per mailbox ('user' + agent ids).
  unread: Record<string, number>;
  // The mailbox open in the Mailboxes page and its messages.
  selectedBox: string | null;
  thread: TaskMessage[];
  // The task open in the detail drawer.
  detailId: string | null;
  detail: { task: TaskItem; children: TaskItem[] } | null;
}

/// Client-side mirror of the daemon's transition rules — drives which drop
/// targets light up during a drag. The daemon remains the source of truth.
export function canMove(columns: TaskColumn[], fromColumnId: string, toColumnId: string): boolean {
  if (fromColumnId === toColumnId) return true;
  const from = columns.find((c) => c.id === fromColumnId);
  if (!from || !columns.some((c) => c.id === toColumnId)) return false;
  return from.transitions_to.includes(toColumnId);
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
    columns: [],
    tasks: [],
    agents: [],
    templates: [],
    unread: {},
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
    const board = await guard(taskBoard);
    if (board) {
      setState({
        columns: board.columns ?? [],
        tasks: board.tasks ?? [],
        agents: board.agents ?? [],
        loaded: true,
      });
    }
  }

  async function loadTemplates() {
    const templates = await guard(taskTemplates);
    if (templates) setState('templates', templates);
  }

  async function loadUnread() {
    const unread = await guard(taskUnread);
    // reconcile: plain setState would *merge*, so a mailbox whose unread
    // count drops to zero (key absent from the response) would never clear.
    if (unread) setState('unread', reconcile(unread));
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
    // Deleted under us → close the drawer on the next refetch.
    if (!detail && state.detailId === id && !state.tasks.some((t) => t.id === id)) {
      setState({ detailId: null, detail: null });
    }
  }

  async function loadAll() {
    await Promise.all([loadBoard(), loadTemplates(), loadUnread()]);
    await Promise.all([loadThread(), loadDetail()]);
  }

  // Re-check daemon availability and reload when it's up. Called on first
  // touch, whenever the Tasks overlay opens, and on event-socket reconnects —
  // the bridge only *publishes* availability transitions, so a browser that
  // was away (page loaded during downtime, laptop slept, container restarted)
  // must ask again rather than trust its cached `available: false`.
  async function recheck() {
    const info = await guard(taskInfo);
    setState('available', !!info?.available);
    if (info?.available) await loadAll();
  }

  // First touch from App.tsx: availability + unread badge, and the full data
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
      if (wants('task.') || wants('column.') || wants('agent.')) jobs.push(loadBoard());
      if (wants('template.') || wants('agent.')) jobs.push(loadTemplates());
      if (wants('message.')) jobs.push(loadUnread(), loadThread());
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

  // Open a mailbox; viewing the user's own inbox acknowledges its unread mail
  // (reading it *is* the ack — agents' boxes are acked by their idle driver).
  async function openBox(box: string | null) {
    setState({ selectedBox: box, thread: [] });
    if (!box) return;
    await loadThread();
    if (box === 'user') {
      const unreadIds = state.thread.filter((m) => m.to === 'user' && !m.acked_at).map((m) => m.id);
      if (unreadIds.length > 0) {
        await guard(() => taskMailAck(unreadIds));
        await loadUnread();
      }
    }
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

  const unreadUser = createMemo(() => state.unread['user'] ?? 0);

  return {
    state,
    start,
    recheck,
    stop,
    loadAll,
    notifyTaskChanged,
    openTask,
    openBox,
    clearError,
    guard,
    mutate,
    unreadUser,
  };
}

export type TaskmanStore = ReturnType<typeof createTaskmanStore>;

// The app-wide instance (one app, many consumers — Tasks section + topbar).
export const taskman = createTaskmanStore();
