import { createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import type { Component } from 'solid-js';
import { AlertTriangle, Bell, CircleHelp, Mail, OctagonX, UserRound } from 'lucide-solid';

import type { TaskItem } from '../api/types';
import { doneColumnId, taskman, unansweredQuestions } from '../state/taskman';

// Everything currently waiting on the user, one entry per item:
// unread user-inbox mail (any workspace), agents sitting in blocked/error
// (any workspace), and active-board cards that are blocked, ask questions,
// or are assigned to the user. Clicking an entry navigates to the place
// where the interaction happens.
interface Entry {
  key: string;
  tone: 'info' | 'warning' | 'danger';
  icon: Component<{ size?: number; strokeWidth?: number }>;
  title: string;
  detail?: string;
  go: () => void;
}

export default function NotificationBell(props: {
  onOpenMail: (workspace: string | null) => void;
  onOpenAgents: (workspace: string | null) => void;
  onOpenTask: (taskId: string) => void;
}) {
  const [open, setOpen] = createSignal(false);
  let root: HTMLDivElement | undefined;

  // Close on any click outside the bell/panel.
  onMount(() => {
    const onDocClick = (e: MouseEvent) => {
      if (open() && root && !root.contains(e.target as Node)) setOpen(false);
    };
    document.addEventListener('click', onDocClick);
    onCleanup(() => document.removeEventListener('click', onDocClick));
  });

  const state = taskman.state;
  const agentName = (id: string) => state.allAgents.find((a) => a.id === id)?.name ?? id;
  const snippet = (body: string) => {
    const line = body.split('\n', 1)[0].trim();
    return line.length > 90 ? `${line.slice(0, 90)}…` : line;
  };

  // One entry per card needing the user, highest-signal reason first
  // (questions imply blocked; assignment alone is the mildest).
  const taskEntry = (t: TaskItem): Entry | null => {
    const questions = unansweredQuestions(t).length;
    if (questions > 0)
      return {
        key: `task-q-${t.id}`,
        tone: 'warning',
        icon: CircleHelp,
        title: `${t.title} asks ${questions === 1 ? 'a question' : `${questions} questions`}`,
        detail: t.id,
        go: () => props.onOpenTask(t.id),
      };
    if (t.blocked)
      return {
        key: `task-b-${t.id}`,
        tone: 'warning',
        icon: AlertTriangle,
        title: `${t.title} is blocked`,
        detail: t.blocked.reason || t.id,
        go: () => props.onOpenTask(t.id),
      };
    if (t.assignee === 'user' && t.column !== doneColumnId(state.columns))
      return {
        key: `task-u-${t.id}`,
        tone: 'info',
        icon: UserRound,
        title: `${t.title} is assigned to you`,
        detail: t.id,
        go: () => props.onOpenTask(t.id),
      };
    return null;
  };

  const entries = (): Entry[] => {
    const out: Entry[] = [];
    // Agents stuck in blocked/error, most urgent first.
    for (const a of state.allAgents) {
      if (a.status === 'offline') continue;
      if (a.run_state !== 'blocked' && a.run_state !== 'error') continue;
      out.push({
        key: `agent-${a.id}`,
        tone: a.run_state === 'error' ? 'danger' : 'warning',
        icon: a.run_state === 'error' ? OctagonX : AlertTriangle,
        title: `Agent ${a.name} ${a.run_state === 'error' ? 'hit an error' : 'is blocked'}`,
        detail: a.workspace ?? undefined,
        go: () => props.onOpenAgents(a.workspace ?? null),
      });
    }
    // Cards on the active board waiting on the user.
    for (const t of state.tasks) {
      const entry = taskEntry(t);
      if (entry) out.push(entry);
    }
    // Unread user mail, newest first.
    const mail = state.userInbox.filter((m) => !m.acked_at);
    mail.sort((a, b) => b.sent_at.localeCompare(a.sent_at));
    for (const m of mail) {
      const ws = state.allAgents.find((a) => a.id === m.from)?.workspace ?? null;
      out.push({
        key: `mail-${m.id}`,
        tone: 'info',
        icon: Mail,
        title: `Mail from ${agentName(m.from)}`,
        detail: snippet(m.body),
        go: () => props.onOpenMail(ws),
      });
    }
    return out;
  };
  const count = () => entries().length;

  return (
    <div class="notif-bell" ref={root}>
      <button
        class="ftopbar-icon-btn"
        classList={{ 'is-active': open() }}
        title="Notifications"
        aria-label={`Notifications (${count()} pending)`}
        onClick={() => setOpen((v) => !v)}
      >
        <Bell size={16} strokeWidth={1.5} />
        <Show when={count() > 0}>
          <span class="notif-count">{count() > 9 ? '9+' : count()}</span>
        </Show>
      </button>
      <Show when={open()}>
        <div class="notif-panel">
          <div class="notif-head">
            <span class="eyebrow">Notifications</span>
          </div>
          <Show
            when={count() > 0}
            fallback={<div class="notif-empty">Nothing needs your attention.</div>}
          >
            <For each={entries()}>
              {(entry) => (
                <button
                  class="notif-entry"
                  onClick={() => {
                    setOpen(false);
                    entry.go();
                  }}
                >
                  <span class={`notif-icon is-${entry.tone}`}>
                    <entry.icon size={14} strokeWidth={1.5} />
                  </span>
                  <span class="notif-text">
                    <span class="notif-title">{entry.title}</span>
                    <Show when={entry.detail}>
                      <span class="notif-detail">{entry.detail}</span>
                    </Show>
                  </span>
                </button>
              )}
            </For>
          </Show>
        </div>
      </Show>
    </div>
  );
}
