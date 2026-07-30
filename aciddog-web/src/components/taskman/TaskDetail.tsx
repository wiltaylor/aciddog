import { createEffect, createMemo, createSignal, For, onCleanup, Show } from 'solid-js';
import {
  Cable,
  CornerDownRight,
  ExternalLink,
  GitBranch,
  MessageCircleQuestion,
  OctagonPause,
  Paperclip,
  Trash2,
  X,
} from 'lucide-solid';

import { Badge, Button, Input } from '@forge/ui';
import {
  attachWorkspaceAgent,
  taskAssign,
  taskBlock,
  taskCreate,
  taskDelete,
  taskMove,
  taskReassign,
  taskUnassign,
  taskUnarchive,
  taskUnblock,
  taskUpdate,
  taskWorklog,
  workspaceAgents,
} from '../../api/client';
import type { AgentDef } from '../../api/types';
import {
  allowedTransitions,
  doneColumnId,
  taskAgentBadge,
  taskman,
  unansweredQuestions,
} from '../../state/taskman';
import { createResourceList } from '../../state/resourceList';
import type { SessionStore } from '../../state/session';
import type { TaskAttachment } from '../../api/types';
import AgentActivity from './AgentActivity';
import { createAttachmentCache } from './attachments';
import AttachmentsSection from './AttachmentsSection';
import AttachmentViewer from './AttachmentViewer';
import type { Notify } from './notify';
import QuestionsModal from './QuestionsModal';
import TagChip from './TagChip';

// Right-side drawer over the board: description, subtasks, worklog, assignee,
// column moves and cross-workspace reassignment for one task. Data comes from
// the store's `detail` (task.get with children), which the event-driven
// refetch keeps current.
export default function TaskDetail(props: {
  session: SessionStore;
  notify: Notify;
  onOpenChatLog?: (id: string) => void;
  // Leave the board for the workspace pane view (after attaching an agent).
  onOpenWorkspace?: () => void;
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
  const agentDefs = createResourceList<AgentDef>(() =>
    workspaceAgents(state.workspace!).then((result) => result.defs),
  );
  const [launching, setLaunching] = createSignal(false);
  const [repository, setRepository] = createSignal('');
  const [tags, setTags] = createSignal<string[]>([]);
  const [metadataDirty, setMetadataDirty] = createSignal(false);
  const [showQuestions, setShowQuestions] = createSignal(false);
  const [showBlockInput, setShowBlockInput] = createSignal(false);
  const [blockReason, setBlockReason] = createSignal('');
  const [viewing, setViewing] = createSignal<TaskAttachment | null>(null);
  // Fetched attachment payloads (blob URLs), one cache per drawer.
  const attachmentCache = createAttachmentCache();
  onCleanup(() => attachmentCache.dispose());
  let cachedTaskId: string | undefined;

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
      setShowBlockInput(false);
      setBlockReason('');
      if (t.id !== cachedTaskId) {
        cachedTaskId = t.id;
        setViewing(null);
        attachmentCache.dispose();
      }
    }
  });
  createEffect(() => {
    if (!state.workspace) return;
    void agentDefs.reload();
  });

  const close = () => void taskman.openTask(null);

  const column = createMemo(() => state.columns.find((c) => c.id === task()?.column));
  const doneId = createMemo(() => doneColumnId(state.columns));
  // An archived card is off the board: the daemon refuses every board-state
  // change on it (move, assign, block, ask), and `state.columns` still
  // resolves, so those controls have to be hidden here or they render and 409.
  const archived = createMemo(() => !!task()?.archived_at);
  // Moves follow the column's transition rules (adjacent by default).
  const moveTargets = createMemo(() => {
    const t = task();
    if (!t || archived()) return [];
    return allowedTransitions(state.columns, t.column);
  });
  const openQuestions = createMemo(() => (task() ? unansweredQuestions(task()!) : []));
  const answeredQuestions = createMemo(() => (task()?.questions ?? []).filter((q) => q.answer));

  const assignee = createMemo(() => state.agents.find((a) => a.id === task()?.assignee));
  const assignableAgents = createMemo(() => agentDefs.items());

  // --- attach the assigned agent ---------------------------------------------
  // The daemon's `run_pid` is the same runner pid the bridge's attach endpoint
  // resolves, so a live assignee can be opened as a pane straight from here.
  // Offline assignees have no pid to attach to — they only get the badge.
  const attachedPane = createMemo(() => {
    const pid = assignee()?.run_pid;
    if (pid == null) return undefined;
    return props.session.state.panes.find(
      (pane) => pane.workspace_id === state.workspace && pane.agent_session_pid === pid,
    );
  });
  const attachable = createMemo(
    () => !!state.workspace && assignee()?.status === 'online' && assignee()?.run_pid != null,
  );

  const openAgent = async () => {
    const pid = assignee()?.run_pid;
    if (!state.workspace || pid == null) return;
    const existing = attachedPane();
    if (existing) {
      props.session.selectTab(existing.tab_id);
      props.session.setActivePane(existing.id);
      props.onOpenWorkspace?.();
      return;
    }
    try {
      const pane = await attachWorkspaceAgent(
        state.workspace,
        pid,
        props.session.state.activeTabId ?? undefined,
      );
      await props.session.refresh();
      props.session.selectTab(pane.tab_id);
      props.session.setActivePane(pane.id);
      props.onOpenWorkspace?.();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  };

  const otherWorkspaces = createMemo(() =>
    props.session.state.workspaces.filter((w) => w.id !== state.workspace),
  );
  // Sibling boards of this workspace the task isn't already on.
  const otherBoards = createMemo(() => state.boards.filter((b) => b.id !== task()?.board));
  const repos = createMemo(
    () => props.session.state.workspaces.find((w) => w.id === state.workspace)?.repos ?? [],
  );
  const assignedWorktree = createMemo(() =>
    repository() ? (task()?.worktree ?? task()?.id ?? '') : '',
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
      () => taskCreate({ workspace: state.workspace!, board: t.board, title, parent: t.id }),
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

  // Move to another board of this workspace, or to another workspace's
  // default board. Values are prefixed: `board:<id>` / `ws:<id>`.
  const reassign = async (target: string) => {
    const t = task();
    if (!t || !target) return;
    if (target.startsWith('board:')) {
      const id = target.slice('board:'.length);
      const name = state.boards.find((b) => b.id === id)?.name ?? id;
      if (await run(() => taskReassign(t.id, { board: id }), `Moved to ${name}`)) close();
      return;
    }
    const ws = target.slice('ws:'.length);
    const name = props.session.state.workspaces.find((w) => w.id === ws)?.name ?? ws;
    if (await run(() => taskReassign(t.id, { workspace: ws }), `Moved to ${name}`)) close();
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
        <div class="task-detail-body">
          <div class="task-detail-meta">
            <span class="col-mono">{task()!.id}</span>
            <Badge tone={column()?.id === doneId() ? 'success' : 'info'}>
              {column()?.name ?? '?'}
            </Badge>
            <Show when={task()!.queued_at}>
              <Badge tone="neutral">queued</Badge>
            </Show>
            <Show when={archived()}>
              {/* Badge takes no title, so the date rides on a wrapper. */}
              <span title={`Archived ${task()!.archived_at}`}>
                <Badge tone="neutral">archived</Badge>
              </span>
              <Button
                variant="secondary"
                size="sm"
                onClick={() =>
                  void run(() => taskUnarchive(task()!.id), 'Task restored to the board')
                }
              >
                Unarchive
              </Button>
            </Show>
            <Show when={moveTargets().length > 0}>
              <select
                class="task-select"
                value=""
                onInput={(e) => {
                  const to = e.currentTarget.value;
                  if (to) void run(() => taskMove(task()!.id, to), 'Task moved');
                }}
              >
                <option value="">Move to…</option>
                <For each={moveTargets()}>
                  {(c) => (
                    <option value={c.id}>
                      {c.name}
                      {c.description ? ` — ${c.description}` : ''}
                    </option>
                  )}
                </For>
              </select>
            </Show>
            <Show when={!task()!.blocked && !archived()}>
              <Button
                variant="ghost"
                size="sm"
                icon={OctagonPause}
                onClick={() => setShowBlockInput((v) => !v)}
              >
                Block
              </Button>
            </Show>
          </div>

          <Show when={showBlockInput() && !task()!.blocked && !archived()}>
            <div class="task-detail-section">
              <div class="eyebrow">Block task</div>
              <div class="task-assign-row">
                <Input
                  placeholder="Reason (optional)"
                  value={blockReason()}
                  onInput={(e) => setBlockReason(e.currentTarget.value)}
                />
                <Button
                  variant="secondary"
                  size="sm"
                  onClick={() =>
                    void run(
                      () => taskBlock(task()!.id, blockReason().trim() || undefined),
                      'Task blocked',
                    ).then(() => {
                      setShowBlockInput(false);
                      setBlockReason('');
                    })
                  }
                >
                  Block
                </Button>
              </div>
            </div>
          </Show>

          <Show when={task()!.blocked || (task()!.questions ?? []).length > 0}>
            <div class="task-detail-section task-blocked-section">
              <div class="eyebrow">{task()!.blocked ? 'Blocked' : 'Questions'}</div>
              <Show when={task()!.blocked}>
                <div class="task-blocked-info">
                  <Badge tone="warning">
                    <OctagonPause size={11} /> blocked
                  </Badge>
                  <span class="task-blocked-reason">{task()!.blocked!.reason}</span>
                  <span class="col-mono task-blocked-by">
                    by {actorName(task()!.blocked!.by)} at {task()!.blocked!.at}
                  </span>
                </div>
              </Show>
              <div class="task-assign-row">
                <Show when={openQuestions().length > 0}>
                  <Button
                    variant="primary"
                    size="sm"
                    icon={MessageCircleQuestion}
                    onClick={() => setShowQuestions(true)}
                  >
                    Answer questions ({openQuestions().length})
                  </Button>
                </Show>
                <Show when={openQuestions().length === 0 && answeredQuestions().length > 0}>
                  <Button variant="ghost" size="sm" onClick={() => setShowQuestions(true)}>
                    Review answers ({answeredQuestions().length})
                  </Button>
                </Show>
                <Show when={task()!.blocked && openQuestions().length === 0 && !archived()}>
                  <Button
                    variant="secondary"
                    size="sm"
                    onClick={() => void run(() => taskUnblock(task()!.id), 'Task unblocked')}
                  >
                    Unblock
                  </Button>
                </Show>
              </div>
            </div>
          </Show>

          {/* Kept at the top: on a long task these would otherwise sit past the
            end of the worklog and need scrolling to reach. */}
          <div class="task-detail-actions">
            <Show when={!archived() && (otherBoards().length > 0 || otherWorkspaces().length > 0)}>
              <select
                class="task-select"
                value=""
                title="Move this task (and its subtasks) to another board — it lands in the target's first column, unassigned"
                onInput={(e) => {
                  const target = e.currentTarget.value;
                  if (target) void reassign(target);
                }}
              >
                <option value="">Move to board…</option>
                <Show when={otherBoards().length > 0}>
                  <optgroup label="This workspace">
                    <For each={otherBoards()}>
                      {(b) => <option value={`board:${b.id}`}>{b.name}</option>}
                    </For>
                  </optgroup>
                </Show>
                <Show when={otherWorkspaces().length > 0}>
                  <optgroup label="Workspaces">
                    <For each={otherWorkspaces()}>
                      {(w) => <option value={`ws:${w.id}`}>{w.name}</option>}
                    </For>
                  </optgroup>
                </Show>
              </select>
            </Show>
            <Button variant="danger" size="sm" icon={Trash2} onClick={() => void remove()}>
              Delete task
            </Button>
          </div>

          <div class="task-detail-section">
            <div class="eyebrow">Assignee</div>
            <Show
              when={assignee()}
              fallback={
                <Show
                  when={!archived()}
                  fallback={<span class="col-mono">unassigned — the card is archived</span>}
                >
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
                    <Show when={agentDefs.error()}>
                      <small>Couldn't load agents: {agentDefs.error()}</small>
                    </Show>
                  </div>
                </Show>
              }
            >
              <div class="task-assign-row">
                <span>@{assignee()!.definition ?? assignee()!.name}</span>
                <Badge tone={taskAgentBadge(assignee()!).tone} dot>
                  {taskAgentBadge(assignee()!).label}
                </Badge>
                <Show when={attachable()}>
                  <Button variant="secondary" size="sm" onClick={() => void openAgent()}>
                    <Cable size={13} /> {attachedPane() ? 'Open' : 'Attach'}
                  </Button>
                </Show>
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

          {/* What the assignee is doing right now, read-only, so the board
            doesn't have to be left to find out. Falls back to the badge and
            the last worklog entry when there is no live session to read. */}
          <AgentActivity
            workspaceId={state.workspace}
            taskId={task()!.id}
            assignee={assignee()}
            worklog={task()!.worklog}
            attachable={attachable()}
            attachLabel={attachedPane() ? 'Open' : 'Attach'}
            onAttach={() => void openAgent()}
            actorName={actorName}
          />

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
            <Show when={assignedWorktree()}>
              <div class="task-worktree-assignment">
                <GitBranch size={13} strokeWidth={1.5} />
                <span>Assigned worktree</span>
                <code>
                  {repository()}/.tree/{assignedWorktree()}
                </code>
                <small>Created on first pickup if it does not exist.</small>
              </div>
            </Show>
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

          <AttachmentsSection
            task={task()!}
            cache={attachmentCache}
            notify={props.notify}
            run={run}
            onOpen={setViewing}
          />

          <div class="task-detail-section">
            <div class="eyebrow">Subtasks</div>
            <For each={children()}>
              {(sub) => (
                <div class="task-subtask" onClick={() => void taskman.openTask(sub.id)}>
                  <CornerDownRight size={12} strokeWidth={1.5} />
                  <span class="task-subtask-title">{sub.title}</span>
                  <Badge tone={sub.column === doneId() ? 'success' : 'neutral'}>
                    {state.columns.find((c) => c.id === sub.column)?.name ?? sub.column}
                  </Badge>
                </div>
              )}
            </For>
            <div class="task-assign-row">
              <Input
                placeholder="Add a subtask"
                value={subTitle()}
                onInput={(e: InputEvent) =>
                  setSubTitle((e.currentTarget as HTMLInputElement).value)
                }
                onKeyDown={(e: KeyboardEvent) => e.key === 'Enter' && void addSubtask()}
              />
              <Button variant="ghost" size="sm" onClick={() => void addSubtask()}>
                Add
              </Button>
            </div>
          </div>

          {/* Last section in the body, and the one that claims whatever height
            is left over — see `.task-detail-worklog` in custom.css. */}
          <div class="task-detail-section task-detail-worklog">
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
                    <Show when={entry.attachment?.kind === 'file' ? entry.attachment : undefined}>
                      {(att) => (
                        <button
                          class="chatlog-worklog-link"
                          onClick={() => {
                            const found = (task()!.attachments ?? []).find(
                              (a) => a.id === att().id,
                            );
                            if (found) setViewing(found);
                            else props.notify('danger', 'Attachment no longer exists');
                          }}
                        >
                          <Paperclip size={11} /> {att().name}
                        </button>
                      )}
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
        </div>

        <Show when={showQuestions()}>
          <QuestionsModal
            task={task()!}
            notify={props.notify}
            onClose={() => setShowQuestions(false)}
          />
        </Show>

        <Show when={viewing()} keyed>
          {(att) => (
            <AttachmentViewer
              taskId={task()!.id}
              attachment={att}
              attachments={task()!.attachments ?? []}
              cache={attachmentCache}
              notify={props.notify}
              onClose={() => setViewing(null)}
              onOpen={setViewing}
            />
          )}
        </Show>
      </Show>
    </div>
  );
}
