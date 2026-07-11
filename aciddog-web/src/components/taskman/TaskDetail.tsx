import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import { CornerDownRight, Trash2, X } from 'lucide-solid';

import { Badge, Button, Input } from '@forge/ui';
import {
  taskAssign,
  taskCreate,
  taskDelete,
  taskMove,
  taskUnassign,
  taskUpdate,
  taskWorklog,
} from '../../api/client';
import { canMove, taskman } from '../../state/taskman';
import type { Notify } from './Tasks';

// Right-side drawer over the board: description, subtasks, worklog, assignee
// and legal column moves for one task. Data comes from the store's `detail`
// (task.get with children), which the event-driven refetch keeps current.
export default function TaskDetail(props: { notify: Notify }) {
  const state = taskman.state;
  const task = createMemo(() => state.detail?.task);
  const children = createMemo(() => state.detail?.children ?? []);

  const [desc, setDesc] = createSignal('');
  const [descDirty, setDescDirty] = createSignal(false);
  const [title, setTitle] = createSignal('');
  const [titleDirty, setTitleDirty] = createSignal(false);
  const [logText, setLogText] = createSignal('');
  const [subTitle, setSubTitle] = createSignal('');
  const [assignTarget, setAssignTarget] = createSignal('');

  // Reset the edit buffers whenever another task is opened.
  createEffect(() => {
    const t = task();
    if (t) {
      setDesc(t.description);
      setTitle(t.title);
      setDescDirty(false);
      setTitleDirty(false);
    }
  });

  const close = () => void taskman.openTask(null);

  const column = createMemo(() => state.columns.find((c) => c.id === task()?.column));
  const legalMoves = createMemo(() => {
    const t = task();
    if (!t) return [];
    return state.columns.filter((c) => c.id !== t.column && canMove(state.columns, t.column, c.id));
  });

  const assignee = createMemo(() => state.agents.find((a) => a.id === task()?.assignee));
  const persistentAgents = createMemo(() => state.agents.filter((a) => a.kind === 'persistent'));

  const actorName = (actor: string) => {
    if (actor === 'user' || actor === 'system') return actor;
    return state.agents.find((a) => a.id === actor)?.name ?? actor;
  };

  const run = async (fn: () => Promise<unknown>, okMsg?: string) => {
    const result = await taskman.mutate(fn);
    if (result !== undefined && okMsg) props.notify('success', okMsg);
    return result;
  };

  const saveEdits = async () => {
    const t = task();
    if (!t) return;
    const fields: { title?: string; description?: string } = {};
    if (titleDirty()) fields.title = title();
    if (descDirty()) fields.description = desc();
    if (Object.keys(fields).length === 0) return;
    await run(() => taskUpdate(t.id, fields), 'Task updated');
    setDescDirty(false);
    setTitleDirty(false);
  };

  const addSubtask = async () => {
    const t = task();
    const title = subTitle().trim();
    if (!t || !title) return;
    await run(() => taskCreate({ title, parent: t.id }), 'Subtask added');
    setSubTitle('');
  };

  const appendLog = async () => {
    const t = task();
    const text = logText().trim();
    if (!t || !text) return;
    await run(() => taskWorklog(t.id, text));
    setLogText('');
  };

  const assign = async () => {
    const t = task();
    const target = assignTarget();
    if (!t || !target) return;
    const [kind, id] = target.split(':', 2);
    await run(
      () => taskAssign(t.id, kind === 'tpl' ? { template: id } : { agent: id }),
      kind === 'tpl' ? 'Spawning an ephemeral agent' : 'Task assigned',
    );
    setAssignTarget('');
  };

  const remove = async () => {
    const t = task();
    if (!t) return;
    if (!window.confirm(`Delete task "${t.title}"${children().length ? ' and its subtasks' : ''}?`))
      return;
    if (await run(() => taskDelete(t.id, true), 'Task deleted')) close();
  };

  return (
    <div class="task-detail">
      <Show when={task()} fallback={<div class="task-detail-loading">Loading…</div>}>
        <div class="task-detail-head">
          <input
            class="task-detail-title"
            value={title()}
            onInput={(e) => {
              setTitle(e.currentTarget.value);
              setTitleDirty(true);
            }}
            onBlur={() => void saveEdits()}
          />
          <button class="main-error-x" title="Close" aria-label="Close" onClick={close}>
            <X size={16} strokeWidth={1.5} />
          </button>
        </div>
        <div class="task-detail-meta">
          <span class="col-mono">{task()!.id}</span>
          <Badge tone={column()?.terminal ? 'success' : 'info'}>{column()?.name ?? '?'}</Badge>
          <Show when={legalMoves().length > 0}>
            <select
              class="task-select"
              value=""
              onInput={(e) => {
                const to = e.currentTarget.value;
                if (to) void run(() => taskMove(task()!.id, to), 'Task moved');
              }}
            >
              <option value="">Move to…</option>
              <For each={legalMoves()}>{(c) => <option value={c.id}>{c.name}</option>}</For>
            </select>
          </Show>
        </div>

        <div class="task-detail-section">
          <div class="eyebrow">Assignee</div>
          <Show
            when={assignee()}
            fallback={
              <div class="task-assign-row">
                <select
                  class="task-select"
                  value={assignTarget()}
                  onInput={(e) => setAssignTarget(e.currentTarget.value)}
                >
                  <option value="">Choose an agent or template…</option>
                  <For each={persistentAgents()}>
                    {(a) => <option value={`agent:${a.id}`}>{a.name} (agent)</option>}
                  </For>
                  <For each={state.templates}>
                    {(t) => <option value={`tpl:${t.id}`}>{t.name} (template)</option>}
                  </For>
                </select>
                <Button variant="secondary" size="sm" onClick={() => void assign()}>
                  Assign
                </Button>
              </div>
            }
          >
            <div class="task-assign-row">
              <span>
                @{assignee()!.name}{' '}
                <Show when={assignee()!.kind === 'ephemeral'}>
                  <Badge tone="accent">ephemeral</Badge>
                </Show>
              </span>
              <Button
                variant="ghost"
                size="sm"
                onClick={() => void run(() => taskUnassign(task()!.id), 'Task unassigned')}
              >
                Unassign
              </Button>
            </div>
          </Show>
        </div>

        <div class="task-detail-section">
          <div class="eyebrow">Description</div>
          <textarea
            class="task-textarea"
            rows={5}
            placeholder="What needs doing, context, links…"
            value={desc()}
            onInput={(e) => {
              setDesc(e.currentTarget.value);
              setDescDirty(true);
            }}
          />
          <Show when={descDirty() || titleDirty()}>
            <Button variant="secondary" size="sm" onClick={() => void saveEdits()}>
              Save
            </Button>
          </Show>
        </div>

        <div class="task-detail-section">
          <div class="eyebrow">Subtasks</div>
          <For each={children()}>
            {(sub) => (
              <div class="task-subtask" onClick={() => void taskman.openTask(sub.id)}>
                <CornerDownRight size={12} strokeWidth={1.5} />
                <span class="task-subtask-title">{sub.title}</span>
                <Badge
                  tone={
                    state.columns.find((c) => c.id === sub.column)?.terminal ? 'success' : 'neutral'
                  }
                >
                  {state.columns.find((c) => c.id === sub.column)?.name ?? sub.column}
                </Badge>
              </div>
            )}
          </For>
          <div class="task-assign-row">
            <Input
              placeholder="Add a subtask"
              value={subTitle()}
              onInput={(e: InputEvent) => setSubTitle((e.currentTarget as HTMLInputElement).value)}
              onKeyDown={(e: KeyboardEvent) => e.key === 'Enter' && void addSubtask()}
            />
            <Button variant="ghost" size="sm" onClick={() => void addSubtask()}>
              Add
            </Button>
          </div>
        </div>

        <div class="task-detail-section">
          <div class="eyebrow">Worklog</div>
          <div class="task-worklog">
            <For each={task()!.worklog}>
              {(entry) => (
                <div class="task-worklog-entry">
                  <span class="col-mono task-worklog-at">{entry.at}</span>
                  <span class="task-worklog-author">{actorName(entry.author)}</span>
                  <span class="task-worklog-text">{entry.text}</span>
                </div>
              )}
            </For>
          </div>
          <div class="task-assign-row">
            <Input
              placeholder="Add a worklog note"
              value={logText()}
              onInput={(e: InputEvent) => setLogText((e.currentTarget as HTMLInputElement).value)}
              onKeyDown={(e: KeyboardEvent) => e.key === 'Enter' && void appendLog()}
            />
            <Button variant="ghost" size="sm" onClick={() => void appendLog()}>
              Log
            </Button>
          </div>
        </div>

        <div class="task-detail-foot">
          <Button variant="danger" size="sm" icon={Trash2} onClick={() => void remove()}>
            Delete task
          </Button>
        </div>
      </Show>
    </div>
  );
}
