import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import { CornerDownRight, ExternalLink, GitBranch, Trash2, X } from 'lucide-solid';

import { Badge, Button, Input } from '@forge/ui';
import {
  taskAssign,
  taskCreate,
  taskDelete,
  taskMove,
  taskReassign,
  taskUnassign,
  taskUpdate,
  taskWorklog,
  workspaceAgents,
} from '../../api/client';
import type { AgentDef } from '../../api/types';
import { taskman } from '../../state/taskman';
import type { SessionStore } from '../../state/session';
import type { Notify } from './notify';
import TagChip from './TagChip';

// Right-side drawer over the board: description, subtasks, worklog, assignee,
// column moves and cross-workspace reassignment for one task. Data comes from
// the store's `detail` (task.get with children), which the event-driven
// refetch keeps current.
export default function TaskDetail(props: {
  session: SessionStore;
  notify: Notify;
  onOpenChatLog?: (id: string) => void;
}) {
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
  const [agentDefs, setAgentDefs] = createSignal<AgentDef[]>([]);
  const [launching, setLaunching] = createSignal(false);
  const [repository, setRepository] = createSignal('');
  const [tags, setTags] = createSignal<string[]>([]);
  const [metadataDirty, setMetadataDirty] = createSignal(false);

  // Reset the edit buffers whenever another task is opened.
  createEffect(() => {
    const t = task();
    if (t) {
      setDesc(t.description);
      setTitle(t.title);
      setRepository(t.repository ?? '');
      setTags(t.tags ?? []);
      setDescDirty(false);
      setTitleDirty(false);
      setMetadataDirty(false);
    }
  });
  createEffect(() => {
    const workspace = state.workspace;
    if (!workspace) return;
    void workspaceAgents(workspace)
      .then((result) => setAgentDefs(result.defs))
      .catch(() => setAgentDefs([]));
  });

  const close = () => void taskman.openTask(null);

  const column = createMemo(() => state.columns.find((c) => c.id === task()?.column));
  // Movement is free: every other column on this board.
  const otherColumns = createMemo(() => {
    const t = task();
    if (!t) return [];
    return state.columns.filter((c) => c.id !== t.column);
  });

  const assignee = createMemo(() => state.agents.find((a) => a.id === task()?.assignee));
  const assignableAgents = createMemo(() => agentDefs());

  const otherWorkspaces = createMemo(() =>
    props.session.state.workspaces.filter((w) => w.id !== state.workspace),
  );
  const repos = createMemo(
    () => props.session.state.workspaces.find((w) => w.id === state.workspace)?.repos ?? [],
  );
  const toggleTag = (id: string) => {
    setTags((current) =>
      current.includes(id) ? current.filter((tag) => tag !== id) : [...current, id],
    );
    setMetadataDirty(true);
  };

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
    const fields: {
      title?: string;
      description?: string;
      repository?: string | null;
      tags?: string[];
    } = {};
    if (titleDirty()) fields.title = title();
    if (descDirty()) fields.description = desc();
    if (metadataDirty()) {
      fields.repository = repository() || null;
      fields.tags = tags();
    }
    if (Object.keys(fields).length === 0) return;
    await run(() => taskUpdate(t.id, fields), 'Task updated');
    setDescDirty(false);
    setTitleDirty(false);
    setMetadataDirty(false);
  };

  const addSubtask = async () => {
    const t = task();
    const title = subTitle().trim();
    if (!t || !title || !state.workspace) return;
    await run(
      () => taskCreate({ workspace: state.workspace!, title, parent: t.id }),
      'Subtask added',
    );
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
    const agent = assignTarget();
    if (!t || !agent) return;
    setLaunching(true);
    try {
      if (await run(() => taskAssign(t.id, agent), 'Agent launched and task assigned')) {
        setAssignTarget('');
      }
    } finally {
      setLaunching(false);
    }
  };

  const reassign = async (workspaceId: string) => {
    const t = task();
    if (!t || !workspaceId) return;
    const name =
      props.session.state.workspaces.find((w) => w.id === workspaceId)?.name ?? workspaceId;
    if (await run(() => taskReassign(t.id, workspaceId), `Moved to ${name}`)) close();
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
          <Badge tone={column()?.status === 'done' ? 'success' : 'info'}>
            {column()?.name ?? '?'}
          </Badge>
          <Show when={otherColumns().length > 0}>
            <select
              class="task-select"
              value=""
              onInput={(e) => {
                const to = e.currentTarget.value;
                if (to) void run(() => taskMove(task()!.id, to), 'Task moved');
              }}
            >
              <option value="">Move to…</option>
              <For each={otherColumns()}>{(c) => <option value={c.id}>{c.name}</option>}</For>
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
                  <option value="">Choose an agent…</option>
                  <For each={assignableAgents()}>
                    {(a) => (
                      <option value={a.name}>
                        {a.name} · {a.harness}
                      </option>
                    )}
                  </For>
                </select>
                <Button
                  variant="secondary"
                  size="sm"
                  disabled={!assignTarget() || launching()}
                  onClick={() => void assign()}
                >
                  {launching() ? 'Launching…' : 'Launch & assign'}
                </Button>
              </div>
            }
          >
            <div class="task-assign-row">
              <span>@{assignee()!.definition ?? assignee()!.name}</span>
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
          <div class="eyebrow">Repository &amp; tags</div>
          <label class="task-repo-select">
            <GitBranch size={13} strokeWidth={1.5} />
            <select
              class="task-select"
              value={repository()}
              onInput={(e) => {
                setRepository(e.currentTarget.value);
                setMetadataDirty(true);
              }}
            >
              <option value="">No repository</option>
              <For each={repos()}>{(repo) => <option value={repo.name}>{repo.name}</option>}</For>
            </select>
          </label>
          <div class="task-tag-picker">
            <For each={state.tags}>
              {(tag) => (
                <button
                  type="button"
                  classList={{ 'is-selected': tags().includes(tag.id) }}
                  onClick={() => toggleTag(tag.id)}
                >
                  <TagChip tag={tag} />
                </button>
              )}
            </For>
          </div>
          <Show when={metadataDirty()}>
            <Button variant="secondary" size="sm" onClick={() => void saveEdits()}>
              Save metadata
            </Button>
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
                    state.columns.find((c) => c.id === sub.column)?.status === 'done'
                      ? 'success'
                      : 'neutral'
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
                  <Show when={entry.attachment?.kind === 'chat_log'}>
                    <button
                      class="chatlog-worklog-link"
                      onClick={() => props.onOpenChatLog?.(entry.attachment!.id)}
                    >
                      Review log <ExternalLink size={11} />
                    </button>
                  </Show>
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
          <Show when={otherWorkspaces().length > 0}>
            <select
              class="task-select"
              value=""
              title="Move this task (and its subtasks) to another workspace's board"
              onInput={(e) => {
                const ws = e.currentTarget.value;
                if (ws) void reassign(ws);
              }}
            >
              <option value="">Move to workspace…</option>
              <For each={otherWorkspaces()}>{(w) => <option value={w.id}>{w.name}</option>}</For>
            </select>
          </Show>
          <Button variant="danger" size="sm" icon={Trash2} onClick={() => void remove()}>
            Delete task
          </Button>
        </div>
      </Show>
    </div>
  );
}
