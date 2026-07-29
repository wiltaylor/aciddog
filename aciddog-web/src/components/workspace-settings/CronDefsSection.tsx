import { createEffect, createSignal, For, Show } from 'solid-js';
import { Clock, Play, Plus, Trash2 } from 'lucide-solid';

import { Badge, Button, Input } from '@forge/ui';
import { cronRun, deleteCronDef, saveCronDef, workspaceAgents } from '../../api/client';
import type { CronDef, CronRunStatus } from '../../api/types';
import { createValueEffect } from '../../state/props';
import type { Notify } from '../taskman/notify';

type CronTrigger = 'schedule' | 'every';
type CronAction = 'script' | 'mail' | 'ticket';

interface CronEditor {
  prevName: string | null;
  name: string;
  enabled: boolean;
  trigger: CronTrigger;
  schedule: string;
  every: string;
  action: CronAction;
  script: string;
  mailTo: string;
  mailBody: string;
  ticketTitle: string;
  ticketDescription: string;
  ticketColumn: string;
  ticketBoard: string;
}

const emptyEditor = (): CronEditor => ({
  prevName: null,
  name: '',
  enabled: true,
  trigger: 'schedule',
  schedule: '',
  every: '',
  action: 'script',
  script: '',
  mailTo: 'user',
  mailBody: '',
  ticketTitle: '',
  ticketDescription: '',
  ticketColumn: '',
  ticketBoard: '',
});

const triggerSummary = (def: CronDef) => (def.schedule ? def.schedule : `every ${def.every}`);

const actionSummary = (def: CronDef) => {
  if (def.script) return `script ${def.script}`;
  if (def.mail) return `mail → ${def.mail.to}`;
  if (def.ticket) return `ticket "${def.ticket.title}"`;
  return '—';
};

const relativeTime = (unixSecs: number) => {
  const delta = Math.max(0, Math.floor(Date.now() / 1000) - unixSecs);
  if (delta < 60) return 'just now';
  if (delta < 3600) return `${Math.floor(delta / 60)}m ago`;
  if (delta < 86_400) return `${Math.floor(delta / 3600)}h ago`;
  return `${Math.floor(delta / 86_400)}d ago`;
};

// Scheduled jobs (workspace.wcl `cron` blocks): a 5-field cron expression or
// a simple interval firing a workspace script, task-daemon mail or a new
// ticket. Defs ride on the state snapshot; last-run statuses (cron_runs) are
// live state and update over state_changed events.
export default function CronDefsSection(props: {
  workspaceId: string;
  crons: CronDef[];
  cronRuns: CronRunStatus[];
  notify: Notify;
}) {
  const [crons, setCrons] = createSignal<CronDef[]>(props.crons);
  const [editor, setEditor] = createSignal<CronEditor | null>(null);
  const [saving, setSaving] = createSignal(false);
  const [runningNow, setRunningNow] = createSignal<string | null>(null);
  const [scriptNames, setScriptNames] = createSignal<string[]>([]);

  // Guarded on the id's value: background /api/state refreshes must not close
  // an open editor (see state/props.ts — `on()` alone does not guard this).
  createValueEffect(
    () => props.workspaceId,
    () => setEditor(null),
  );
  createEffect(() => setCrons(props.crons));
  createValueEffect(
    () => props.workspaceId,
    (workspaceId) => {
      void workspaceAgents(workspaceId)
        .then((response) => setScriptNames((response.scripts ?? []).map((s) => s.name)))
        .catch(() => setScriptNames([]));
    },
  );

  const lastRun = (name: string) => props.cronRuns.find((r) => r.name === name);

  const openEditor = (def?: CronDef) =>
    setEditor(
      def
        ? {
            prevName: def.name,
            name: def.name,
            enabled: def.enabled,
            trigger: def.every ? 'every' : 'schedule',
            schedule: def.schedule ?? '',
            every: def.every ?? '',
            action: def.script ? 'script' : def.mail ? 'mail' : 'ticket',
            script: def.script ?? '',
            mailTo: def.mail?.to ?? 'user',
            mailBody: def.mail?.body ?? '',
            ticketTitle: def.ticket?.title ?? '',
            ticketDescription: def.ticket?.description ?? '',
            ticketColumn: def.ticket?.column ?? '',
            ticketBoard: def.ticket?.board ?? '',
          }
        : emptyEditor(),
    );

  const editorDef = (value: CronEditor): CronDef => ({
    name: value.name.trim(),
    enabled: value.enabled,
    schedule: value.trigger === 'schedule' ? value.schedule.trim() : null,
    every: value.trigger === 'every' ? value.every.trim() : null,
    script: value.action === 'script' ? value.script : null,
    mail:
      value.action === 'mail' ? { to: value.mailTo.trim() || 'user', body: value.mailBody } : null,
    ticket:
      value.action === 'ticket'
        ? {
            title: value.ticketTitle.trim(),
            description: value.ticketDescription,
            ...(value.ticketColumn.trim() ? { column: value.ticketColumn.trim() } : {}),
            ...(value.ticketBoard.trim() ? { board: value.ticketBoard.trim() } : {}),
          }
        : null,
  });

  const editorComplete = (value: CronEditor) => {
    if (!value.name.trim()) return false;
    if (value.trigger === 'schedule' ? !value.schedule.trim() : !value.every.trim()) return false;
    if (value.action === 'script') return value.script.length > 0;
    if (value.action === 'mail') return value.mailBody.trim().length > 0;
    return value.ticketTitle.trim().length > 0;
  };

  const save = async () => {
    const value = editor();
    if (!value) return;
    setSaving(true);
    try {
      const next = await saveCronDef(
        props.workspaceId,
        editorDef(value),
        value.prevName ?? undefined,
      );
      setCrons(next);
      setEditor(null);
      props.notify('success', value.prevName ? 'Cron job saved' : 'Cron job created');
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setSaving(false);
    }
  };

  const remove = async (def: CronDef) => {
    if (!window.confirm(`Delete cron job "${def.name}"?`)) return;
    try {
      setCrons(await deleteCronDef(props.workspaceId, def.name));
      props.notify('success', `Deleted ${def.name}`);
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  const runNow = async (def: CronDef) => {
    setRunningNow(def.name);
    try {
      const status = await cronRun(props.workspaceId, def.name);
      props.notify(
        status.status === 'ok' ? 'success' : 'danger',
        status.message ?? (status.status === 'ok' ? 'Cron job completed' : 'Cron job failed'),
      );
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setRunningNow(null);
    }
  };

  return (
    <div class="ws-settings-section cron-def-section">
      <div class="ws-settings-section-head">
        <div>
          <h2>Cron jobs</h2>
          <span class="eyebrow">scheduled automation</span>
        </div>
        <Button size="sm" variant="secondary" onClick={() => openEditor()}>
          <Plus size={13} /> New cron job
        </Button>
      </div>
      <p class="ws-settings-hint">
        Fire on a 5-field cron expression (<code>0 9 * * 1-5</code>, local time) or a simple
        interval (<code>15m</code>, <code>2h</code>, <code>1d</code>). Each job runs one action: a
        workspace script (in the workspace root), mail to a mailbox (<code>user</code> or an
        agent/script definition), or a new ticket on the board. Edits to <code>workspace.wcl</code>{' '}
        are picked up on the next minute tick.
      </p>
      <div class="script-def-list">
        <For each={crons()}>
          {(def) => (
            <div class="script-def-row">
              <span class="script-def-mark" aria-hidden="true">
                <Clock size={15} strokeWidth={1.5} />
              </span>
              <span class="script-def-identity">
                <strong>{def.name}</strong>
                <code title={actionSummary(def)}>
                  {triggerSummary(def)} · {actionSummary(def)}
                </code>
              </span>
              <Show when={!def.enabled}>
                <Badge tone="neutral">disabled</Badge>
              </Show>
              <Show when={lastRun(def.name)}>
                {(run) => (
                  <Badge tone={run().status === 'ok' ? 'success' : 'danger'}>
                    <span title={run().message ?? undefined}>
                      {run().status} · {relativeTime(run().at)}
                    </span>
                  </Badge>
                )}
              </Show>
              <span class="ws-settings-def-actions">
                <Button
                  size="sm"
                  variant="ghost"
                  disabled={runningNow() !== null}
                  onClick={() => void runNow(def)}
                >
                  <Play size={13} /> {runningNow() === def.name ? 'Running…' : 'Run'}
                </Button>
                <Button size="sm" variant="ghost" onClick={() => openEditor(def)}>
                  Edit
                </Button>
                <Button size="sm" variant="ghost" onClick={() => void remove(def)}>
                  <Trash2 size={13} />
                </Button>
              </span>
            </div>
          )}
        </For>
      </div>
      <Show when={editor()}>
        {(value) => (
          <form
            class="agent-def-editor script-def-editor"
            onSubmit={(event) => {
              event.preventDefault();
              void save();
            }}
          >
            <div class="script-def-editor-grid">
              <Input
                label="Name"
                placeholder="morning-report"
                value={value().name}
                disabled={saving()}
                onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...value(), name: event.currentTarget.value })
                }
              />
              <label class="agent-def-field">
                <span>Enabled</span>
                <select
                  class="agent-def-select"
                  value={value().enabled ? 'yes' : 'no'}
                  disabled={saving()}
                  onInput={(event) =>
                    setEditor({ ...value(), enabled: event.currentTarget.value === 'yes' })
                  }
                >
                  <option value="yes">enabled</option>
                  <option value="no">disabled</option>
                </select>
              </label>
            </div>
            <div class="script-def-editor-grid">
              <label class="agent-def-field">
                <span>Trigger</span>
                <select
                  class="agent-def-select"
                  value={value().trigger}
                  disabled={saving()}
                  onInput={(event) =>
                    setEditor({ ...value(), trigger: event.currentTarget.value as CronTrigger })
                  }
                >
                  <option value="schedule">cron expression</option>
                  <option value="every">interval</option>
                </select>
              </label>
              <Show
                when={value().trigger === 'schedule'}
                fallback={
                  <Input
                    label="Every (<n>m | <n>h | <n>d)"
                    placeholder="15m"
                    value={value().every}
                    disabled={saving()}
                    onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                      setEditor({ ...value(), every: event.currentTarget.value })
                    }
                  />
                }
              >
                <Input
                  label="Schedule (min hour dom month dow)"
                  placeholder="0 9 * * 1-5"
                  value={value().schedule}
                  disabled={saving()}
                  onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                    setEditor({ ...value(), schedule: event.currentTarget.value })
                  }
                />
              </Show>
            </div>
            <label class="agent-def-field">
              <span>Action</span>
              <select
                class="agent-def-select"
                value={value().action}
                disabled={saving()}
                onInput={(event) =>
                  setEditor({ ...value(), action: event.currentTarget.value as CronAction })
                }
              >
                <option value="script">run a workspace script</option>
                <option value="mail">send mail to a mailbox</option>
                <option value="ticket">create a ticket</option>
              </select>
            </label>
            <Show when={value().action === 'script'}>
              <label class="agent-def-field">
                <span>Script</span>
                <select
                  class="agent-def-select"
                  value={value().script}
                  disabled={saving()}
                  onInput={(event) => setEditor({ ...value(), script: event.currentTarget.value })}
                >
                  <option value="">choose a script…</option>
                  <For each={scriptNames()}>{(name) => <option value={name}>{name}</option>}</For>
                </select>
              </label>
            </Show>
            <Show when={value().action === 'mail'}>
              <Input
                label={'Mailbox ("user" or a definition name)'}
                placeholder="user"
                value={value().mailTo}
                disabled={saving()}
                onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...value(), mailTo: event.currentTarget.value })
                }
              />
              <label class="agent-def-field">
                <span>Message</span>
                <textarea
                  class="agent-def-prompt script-command-input"
                  rows={3}
                  maxlength={4096}
                  spellcheck={false}
                  placeholder="Check the dashboards."
                  value={value().mailBody}
                  disabled={saving()}
                  onInput={(event) =>
                    setEditor({ ...value(), mailBody: event.currentTarget.value })
                  }
                />
              </label>
            </Show>
            <Show when={value().action === 'ticket'}>
              <Input
                label="Ticket title"
                placeholder="Weekly triage"
                value={value().ticketTitle}
                disabled={saving()}
                onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...value(), ticketTitle: event.currentTarget.value })
                }
              />
              <label class="agent-def-field">
                <span>Description (optional)</span>
                <textarea
                  class="agent-def-prompt script-command-input"
                  rows={3}
                  maxlength={4096}
                  spellcheck={false}
                  placeholder="Sweep the backlog."
                  value={value().ticketDescription}
                  disabled={saving()}
                  onInput={(event) =>
                    setEditor({ ...value(), ticketDescription: event.currentTarget.value })
                  }
                />
              </label>
              <div class="script-def-editor-grid">
                <Input
                  label="Column id (optional; default first column)"
                  placeholder="c-…"
                  value={value().ticketColumn}
                  disabled={saving()}
                  onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                    setEditor({ ...value(), ticketColumn: event.currentTarget.value })
                  }
                />
                <Input
                  label="Board id (optional; default board)"
                  placeholder="b-…"
                  value={value().ticketBoard}
                  disabled={saving()}
                  onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                    setEditor({ ...value(), ticketBoard: event.currentTarget.value })
                  }
                />
              </div>
            </Show>
            <div class="agent-def-editor-actions">
              <Button
                size="sm"
                variant="ghost"
                type="button"
                disabled={saving()}
                onClick={() => setEditor(null)}
              >
                Cancel
              </Button>
              <Button
                size="sm"
                variant="primary"
                type="submit"
                disabled={saving() || !editorComplete(value())}
              >
                {value().prevName ? 'Save cron job' : 'Create cron job'}
              </Button>
            </div>
          </form>
        )}
      </Show>
    </div>
  );
}
