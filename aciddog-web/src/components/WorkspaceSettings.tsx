import { createEffect, createMemo, createSignal, For, on, Show } from 'solid-js';
import {
  ArrowDown,
  ArrowRightLeft,
  ArrowUp,
  Bot,
  FileCode2,
  GitBranch,
  Pin,
  Plus,
  ScanSearch,
  Trash2,
} from 'lucide-solid';

import { Badge, Button, Input } from '@forge/ui';
import {
  deleteAgentDef,
  deleteScriptDef,
  createMemoryVault,
  deleteMemoryVault,
  gitCreds,
  pkgDiscoverTools,
  pkgHarnesses,
  memoryVaults,
  repoAdd,
  repoRemove,
  saveAgentDef,
  saveScriptDef,
  submanAccounts,
  taskBoard,
  taskBoardCreate,
  taskBoardDelete,
  taskBoardRename,
  taskColumnCreate,
  taskColumnDelete,
  taskColumnUpdate,
  taskTagCreate,
  taskTagDelete,
  taskTagsAddDefaults,
  taskTagUpdate,
  workspaceAgents,
} from '../api/client';
import type {
  AgentDef,
  GitCredential,
  HarnessTool,
  MemoryVault,
  ScriptDef,
  SubmanAccount,
  SystemPromptMode,
  TaskColumn,
  TaskTagColor,
  VaultGrant,
} from '../api/types';
import { PROVIDER_FOR_HARNESS, TASK_HARNESSES, TASK_TAG_COLORS } from '../api/types';
import type { SessionStore } from '../state/session';
import { taskman } from '../state/taskman';
import WorkspacePackagesSection from './WorkspacePackagesSection';
import { OfflineHint, ToastHost, createToast, type Notify } from './taskman/notify';

// Per-workspace settings (sidebar cog): rename, the board's columns, repos
// and agent definitions — one scrolling page of sections.
export default function WorkspaceSettings(props: { session: SessionStore }) {
  const state = props.session.state;
  const { notify, toast } = createToast();
  const workspace = createMemo(() =>
    state.workspaces.find((w) => w.id === state.activeWorkspaceId),
  );

  return (
    <section class="workspace-index workspace-settings">
      <header class="workspace-index-head">
        <div>
          <span class="eyebrow">workspace.wcl</span>
          <h1>Settings</h1>
          <p>Name, board automation, repositories, packages and agent definitions.</p>
        </div>
      </header>

      <Show when={workspace()}>
        {(w) => (
          <>
            <GeneralSection session={props.session} workspaceId={w().id} name={w().name} />
            <BoardsSection notify={notify} />
            <ColumnsSection notify={notify} />
            <TagsSection notify={notify} />
            <ReposSection
              session={props.session}
              workspaceId={w().id}
              repos={w().repos}
              notify={notify}
            />
            <WorkspacePackagesSection session={props.session} workspace={w()} notify={notify} />
            <WorkspaceVaultsSection workspaceId={w().id} notify={notify} />
            <AgentDefsSection workspaceId={w().id} notify={notify} />
            <ScriptDefsSection workspaceId={w().id} notify={notify} />
          </>
        )}
      </Show>
      <ToastHost toast={toast} />
    </section>
  );
}

function TagsSection(props: { notify: Notify }) {
  const state = taskman.state;
  const [name, setName] = createSignal('');
  const [color, setColor] = createSignal<TaskTagColor>('blue');
  const run = async (fn: () => Promise<unknown>, ok: string) => {
    const result = await taskman.mutate(fn);
    if (result !== undefined) props.notify('success', ok);
    return result;
  };
  const add = async () => {
    const board = taskman.activeBoardId();
    if (!board || !name().trim()) return;
    if (await run(() => taskTagCreate(board, name().trim(), color()), 'Tag added')) setName('');
  };
  return (
    <div class="ws-settings-section">
      <h2>Tags</h2>
      <p class="ws-settings-hint">
        Colored labels available to tasks on the active board. Moving a ticket to another board
        remaps its tags by name.
      </p>
      <Show when={state.available} fallback={<OfflineHint />}>
        <div class="column-rows">
          <For each={state.tags}>
            {(tag) => (
              <div class="column-row task-tag-row">
                <span class={`task-tag-swatch task-tag-${tag.color}`} />
                <input
                  class="ws-add-input"
                  value={tag.name}
                  onChange={(e) => {
                    const next = e.currentTarget.value.trim();
                    if (next && next !== tag.name)
                      void run(() => taskTagUpdate(tag.id, { name: next }), 'Tag renamed');
                  }}
                />
                <select
                  class="ws-add-input"
                  value={tag.color}
                  onInput={(e) =>
                    void run(
                      () => taskTagUpdate(tag.id, { color: e.currentTarget.value as TaskTagColor }),
                      'Tag color updated',
                    )
                  }
                >
                  <For each={TASK_TAG_COLORS}>{(c) => <option value={c}>{c}</option>}</For>
                </select>
                <button
                  class="column-row-btn"
                  title="Delete tag"
                  aria-label={`Delete ${tag.name}`}
                  onClick={() => {
                    if (window.confirm(`Delete tag "${tag.name}"? It will be removed from tasks.`))
                      void run(() => taskTagDelete(tag.id), 'Tag deleted');
                  }}
                >
                  <Trash2 size={13} strokeWidth={1.5} />
                </button>
              </div>
            )}
          </For>
        </div>
        <form
          class="ws-settings-row"
          onSubmit={(e) => {
            e.preventDefault();
            void add();
          }}
        >
          <input
            class="ws-add-input"
            placeholder="New tag name"
            value={name()}
            onInput={(e) => setName(e.currentTarget.value)}
          />
          <select
            class="ws-add-input"
            value={color()}
            onInput={(e) => setColor(e.currentTarget.value as TaskTagColor)}
          >
            <For each={TASK_TAG_COLORS}>{(c) => <option value={c}>{c}</option>}</For>
          </select>
          <Button size="sm" variant="secondary" type="submit" disabled={!name().trim()}>
            <Plus size={13} /> Add tag
          </Button>
          <Button
            size="sm"
            variant="ghost"
            type="button"
            onClick={() =>
              void run(() => taskTagsAddDefaults(taskman.activeBoardId()!), 'Default tags added')
            }
          >
            Add defaults
          </Button>
        </form>
      </Show>
    </div>
  );
}

function GeneralSection(props: { session: SessionStore; workspaceId: string; name: string }) {
  const [name, setName] = createSignal(props.name);
  createEffect(() => setName(props.name));
  const dirty = () => name().trim() !== props.name && name().trim().length > 0;
  return (
    <div class="ws-settings-section">
      <h2>General</h2>
      <div class="ws-settings-row">
        <Input
          label="Workspace name"
          value={name()}
          onInput={(e: InputEvent) => setName((e.currentTarget as HTMLInputElement).value)}
        />
        <Button
          size="sm"
          variant="secondary"
          disabled={!dirty()}
          onClick={() => void props.session.renameWorkspace(props.workspaceId, name().trim())}
        >
          Rename
        </Button>
      </div>
    </div>
  );
}

// The workspace's boards: one flow each. Create, rename and delete; every
// board's columns are edited below in "Board columns".
function BoardsSection(props: { notify: Notify }) {
  const state = taskman.state;
  const [name, setName] = createSignal('');
  const run = async (fn: () => Promise<unknown>, ok: string) => {
    const result = await taskman.mutate(fn);
    if (result !== undefined) props.notify('success', ok);
    else if (state.error) props.notify('danger', state.error);
    return result;
  };
  const add = async () => {
    const ws = state.workspace;
    const n = name().trim();
    if (!ws || !n) return;
    if (await run(() => taskBoardCreate(ws, n), 'Board created')) setName('');
  };
  const rename = (id: string, next: string, prev: string) => {
    const n = next.trim();
    if (!n || n === prev) return;
    void run(() => taskBoardRename(id, n), 'Board renamed');
  };
  const remove = (id: string, boardName: string) => {
    if (
      !window.confirm(
        `Delete board "${boardName}" with all of its columns and tasks? This cannot be undone.`,
      )
    )
      return;
    void run(() => taskBoardDelete(id), 'Board deleted');
  };
  return (
    <div class="ws-settings-section">
      <h2>Boards</h2>
      <p class="ws-settings-hint">
        Separate flows for this workspace's tickets — each board has its own columns. Boards show up
        under <em>Board</em> in the sidebar; move tickets between them from the ticket drawer.
      </p>
      <Show when={state.available} fallback={<OfflineHint />}>
        <div class="column-rows">
          <For each={state.boards}>
            {(b) => (
              <div class="column-row">
                <input
                  class="ws-add-input"
                  value={b.name}
                  onChange={(e) => rename(b.id, e.currentTarget.value, b.name)}
                />
                <Show when={b.id === state.workspace}>
                  <Badge tone="neutral">default</Badge>
                </Show>
                <Show when={b.id !== state.workspace}>
                  <button
                    class="column-row-btn"
                    title="Delete board"
                    aria-label={`Delete ${b.name}`}
                    onClick={() => remove(b.id, b.name)}
                  >
                    <Trash2 size={13} strokeWidth={1.5} />
                  </button>
                </Show>
              </div>
            )}
          </For>
        </div>
        <form
          class="ws-settings-row"
          onSubmit={(e) => {
            e.preventDefault();
            void add();
          }}
        >
          <input
            class="ws-add-input"
            placeholder="New board name"
            value={name()}
            onInput={(e) => setName(e.currentTarget.value)}
          />
          <Button size="sm" variant="secondary" type="submit" disabled={!name().trim()}>
            <Plus size={13} /> Add board
          </Button>
        </form>
      </Show>
    </div>
  );
}

// A board's columns: rename, description, transitions, automation binding, WIP
// limit, reorder, add and delete. The board picker fetches the selected
// board's snapshot locally so any board is editable regardless of which one
// the Board page is showing.
function ColumnsSection(props: { notify: Notify }) {
  const state = taskman.state;
  const [boardId, setBoardId] = createSignal<string | null>(null); // null = default board
  const [columnsRaw, setColumnsRaw] = createSignal<TaskColumn[]>([]);
  const [agentDefs, setAgentDefs] = createSignal<AgentDef[]>([]);
  const [scriptDefs, setScriptDefs] = createSignal<ScriptDef[]>([]);
  const [newName, setNewName] = createSignal('');
  const [newDesc, setNewDesc] = createSignal('');
  // Column whose transition list is expanded for editing.
  const [transitionsFor, setTransitionsFor] = createSignal<string | null>(null);

  const columns = createMemo(() => [...columnsRaw()].sort((a, b) => a.order - b.order));
  const editedBoard = () => boardId() ?? state.workspace ?? '';

  const loadAutomations = (workspace = state.workspace) => {
    if (!workspace) return Promise.resolve();
    return workspaceAgents(workspace)
      .then((response) => {
        if (state.workspace !== workspace) return;
        setAgentDefs(response.defs);
        setScriptDefs(response.scripts ?? []);
      })
      .catch(() => {
        setAgentDefs([]);
        setScriptDefs([]);
      });
  };

  const load = async () => {
    const ws = state.workspace;
    if (!ws) return;
    const id = boardId();
    const board = await taskman.guard(() => taskBoard(ws, id ?? undefined));
    if (board && state.workspace === ws && boardId() === id) setColumnsRaw(board.columns ?? []);
  };
  // Keyed on the workspace only (`on`) — load() reads boardId(), which the
  // picker writes; tracking it here would snap the picker back to default.
  createEffect(
    on(
      () => state.workspace,
      (ws) => {
        setBoardId(null);
        setColumnsRaw([]);
        if (!ws) return;
        void load();
        void loadAutomations(ws);
      },
    ),
  );

  const run = async (fn: () => Promise<unknown>, okMsg?: string) => {
    const result = await taskman.mutate(fn);
    if (result !== undefined && okMsg) props.notify('success', okMsg);
    else if (result === undefined && state.error) props.notify('danger', state.error);
    await load();
    return result;
  };

  const add = async () => {
    const name = newName().trim();
    if (!name || !editedBoard()) return;
    if (
      await run(
        () => taskColumnCreate(editedBoard(), name, { description: newDesc().trim() }),
        'Column added',
      )
    ) {
      setNewName('');
      setNewDesc('');
    }
  };

  // The columns a card in `col` may move to when no explicit list is set.
  const adjacentOf = (col: TaskColumn) => {
    const sorted = columns();
    const pos = sorted.findIndex((c) => c.id === col.id);
    const out: string[] = [];
    if (pos > 0) out.push(sorted[pos - 1].id);
    if (pos >= 0 && pos + 1 < sorted.length) out.push(sorted[pos + 1].id);
    return out;
  };
  const effectiveTransitions = (col: TaskColumn) => col.transitions ?? adjacentOf(col);
  const toggleTransition = (col: TaskColumn, target: string) => {
    const current = effectiveTransitions(col);
    const next = current.includes(target)
      ? current.filter((id) => id !== target)
      : [...current, target];
    void run(() => taskColumnUpdate(col.id, { transitions: next }), 'Transitions updated');
  };

  const rename = (id: string, name: string, prev: string) => {
    const next = name.trim();
    if (!next || next === prev) return;
    void run(() => taskColumnUpdate(id, { name: next }), 'Column renamed');
  };

  const remove = (id: string, name: string) => {
    if (!window.confirm(`Delete column "${name}"? It must be empty.`)) return;
    void run(() => taskColumnDelete(id), 'Column deleted');
  };

  const setLimit = (id: string, raw: string, prev: number | null | undefined) => {
    const trimmed = raw.trim();
    const next = trimmed === '' ? null : Number.parseInt(trimmed, 10);
    if (next !== null && (!Number.isFinite(next) || next < 1)) {
      props.notify('danger', 'Max tickets must be a number ≥ 1 (blank for no limit)');
      void load(); // restore the displayed value
      return;
    }
    if (next === (prev ?? null)) return;
    void run(
      () => taskColumnUpdate(id, { max_tasks: next }),
      next === null ? 'Ticket limit removed' : 'Ticket limit updated',
    );
  };

  return (
    <div class="ws-settings-section">
      <div class="ws-settings-section-head">
        <h2>Board columns</h2>
        <Show when={state.boards.length > 1}>
          <select
            class="ws-add-input"
            value={editedBoard()}
            onInput={(e) => {
              const id = e.currentTarget.value;
              setBoardId(id === state.workspace ? null : id);
              void load();
            }}
          >
            <For each={state.boards}>{(b) => <option value={b.id}>{b.name}</option>}</For>
          </select>
        </Show>
      </div>
      <p class="ws-settings-hint">
        The column a card sits in is its status; the <em>rightmost</em> column is the done column —
        automations complete cards by moving them there along the allowed transitions (adjacent
        columns unless customized). Cards entering a column can launch one <em>agent or script</em>;
        <em>max</em> caps active cards — overflow entries wait queued.
      </p>
      <Show when={state.available} fallback={<OfflineHint />}>
        <div class="column-rows">
          <For each={columns()}>
            {(col, i) => (
              <>
                <div class="column-row">
                  <input
                    class="ws-add-input"
                    value={col.name}
                    onChange={(e) => rename(col.id, e.currentTarget.value, col.name)}
                  />
                  <input
                    class="ws-add-input column-row-desc"
                    placeholder="Describe this stage so agents know when cards belong here"
                    title="Shown to agents working the board"
                    value={col.description ?? ''}
                    onChange={(e) =>
                      void run(
                        () => taskColumnUpdate(col.id, { description: e.currentTarget.value }),
                        'Description updated',
                      )
                    }
                  />
                  <select
                    class="ws-add-input"
                    title="Automation launched when a card enters this column"
                    onFocus={() => void loadAutomations()}
                    value={
                      col.agent ? `agent:${col.agent}` : col.script ? `script:${col.script}` : ''
                    }
                    onInput={(e) => {
                      const [kind, name = ''] = e.currentTarget.value.split(':', 2);
                      void run(
                        () =>
                          taskColumnUpdate(col.id, {
                            agent: kind === 'agent' ? name : null,
                            script: kind === 'script' ? name : null,
                          }),
                        'Column automation updated',
                      );
                    }}
                  >
                    <option value="">No automation</option>
                    <Show
                      when={col.agent && !agentDefs().some((agent) => agent.name === col.agent)}
                    >
                      <option value={`agent:${col.agent}`}>@{col.agent} (missing)</option>
                    </Show>
                    <Show
                      when={
                        col.script && !scriptDefs().some((script) => script.name === col.script)
                      }
                    >
                      <option value={`script:${col.script}`}>{col.script} (missing)</option>
                    </Show>
                    <optgroup label="Agents">
                      <For each={agentDefs()}>
                        {(agent) => <option value={`agent:${agent.name}`}>@{agent.name}</option>}
                      </For>
                    </optgroup>
                    <optgroup label="Scripts">
                      <For each={scriptDefs()}>
                        {(script) => <option value={`script:${script.name}`}>{script.name}</option>}
                      </For>
                    </optgroup>
                  </select>
                  <input
                    class="ws-add-input column-max-input"
                    type="number"
                    min="1"
                    placeholder="max"
                    title="Max active tickets; overflow entries wait queued (blank = no limit)"
                    value={col.max_tasks ?? ''}
                    onChange={(e) => setLimit(col.id, e.currentTarget.value, col.max_tasks)}
                  />
                  <button
                    class="column-row-btn"
                    classList={{ 'is-active': transitionsFor() === col.id }}
                    title="Edit which columns cards can move to from here"
                    aria-label={`Edit transitions of ${col.name}`}
                    onClick={() => setTransitionsFor(transitionsFor() === col.id ? null : col.id)}
                  >
                    <ArrowRightLeft size={13} strokeWidth={1.5} />
                  </button>
                  <button
                    class="column-row-btn"
                    title="Move up"
                    aria-label={`Move ${col.name} up`}
                    disabled={i() === 0}
                    onClick={() => void run(() => taskColumnUpdate(col.id, { order: i() - 1 }))}
                  >
                    <ArrowUp size={13} strokeWidth={1.5} />
                  </button>
                  <button
                    class="column-row-btn"
                    title="Move down"
                    aria-label={`Move ${col.name} down`}
                    disabled={i() === columns().length - 1}
                    onClick={() => void run(() => taskColumnUpdate(col.id, { order: i() + 1 }))}
                  >
                    <ArrowDown size={13} strokeWidth={1.5} />
                  </button>
                  <button
                    class="column-row-btn"
                    title="Delete column"
                    aria-label={`Delete ${col.name}`}
                    onClick={() => remove(col.id, col.name)}
                  >
                    <Trash2 size={13} strokeWidth={1.5} />
                  </button>
                </div>
                <Show when={transitionsFor() === col.id}>
                  <div class="column-transitions">
                    <span class="eyebrow">
                      Cards in {col.name} can move to
                      {col.transitions == null ? ' (adjacent default)' : ''}
                    </span>
                    <div class="column-transitions-options">
                      <For each={columns().filter((c) => c.id !== col.id)}>
                        {(target) => (
                          <label class="taskman-check">
                            <input
                              type="checkbox"
                              checked={effectiveTransitions(col).includes(target.id)}
                              onInput={() => toggleTransition(col, target.id)}
                            />
                            <span>{target.name}</span>
                          </label>
                        )}
                      </For>
                      <Show when={col.transitions != null}>
                        <Button
                          size="sm"
                          variant="ghost"
                          onClick={() =>
                            void run(
                              () => taskColumnUpdate(col.id, { transitions: null }),
                              'Transitions reset to adjacent',
                            )
                          }
                        >
                          Use adjacent default
                        </Button>
                      </Show>
                    </div>
                  </div>
                </Show>
              </>
            )}
          </For>
        </div>
        <form
          class="ws-settings-row"
          onSubmit={(e) => {
            e.preventDefault();
            void add();
          }}
        >
          <input
            class="ws-add-input"
            placeholder="New column name"
            value={newName()}
            onInput={(e) => setNewName(e.currentTarget.value)}
          />
          <input
            class="ws-add-input column-row-desc"
            placeholder="Description (what this stage means)"
            value={newDesc()}
            onInput={(e) => setNewDesc(e.currentTarget.value)}
          />
          <Button size="sm" variant="secondary" type="submit" disabled={!newName().trim()}>
            <Plus size={13} /> Add column
          </Button>
        </form>
      </Show>
    </div>
  );
}

function ReposSection(props: {
  session: SessionStore;
  workspaceId: string;
  repos: { name: string; url: string; credential?: string | null }[];
  notify: Notify;
}) {
  const [url, setUrl] = createSignal('');
  const [name, setName] = createSignal('');
  const [cred, setCred] = createSignal('');
  const [creds, setCreds] = createSignal<GitCredential[]>([]);
  const [cloning, setCloning] = createSignal(false);

  void gitCreds()
    .then(setCreds)
    .catch(() => {});

  const add = async () => {
    const u = url().trim();
    if (!u || cloning()) return;
    setCloning(true);
    try {
      const r = await repoAdd(
        props.workspaceId,
        u,
        name().trim() || undefined,
        cred() || undefined,
      );
      props.notify('success', `Cloned ${r.repo.name}`);
      setUrl('');
      setName('');
      setCred('');
      await props.session.refresh();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setCloning(false);
    }
  };

  const remove = async (repoName: string) => {
    if (!window.confirm(`Remove repo "${repoName}" from this workspace?`)) return;
    const deleteFiles = window.confirm(
      `Also delete the checkout directory for "${repoName}"? Cancel keeps the files on disk.`,
    );
    try {
      await repoRemove(props.workspaceId, repoName, deleteFiles);
      props.notify('success', `Removed ${repoName}`);
      await props.session.refresh();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <div class="ws-settings-section">
      <h2>Repos</h2>
      <For each={props.repos}>
        {(r) => (
          <div class="ws-settings-row ws-settings-repo">
            <GitBranch size={13} strokeWidth={1.5} />
            <span class="ws-settings-repo-name">{r.name}</span>
            <span class="ws-settings-repo-url col-mono" title={r.url}>
              {r.url}
            </span>
            <Show when={r.credential}>
              <Badge tone="neutral">{r.credential}</Badge>
            </Show>
            <button
              class="column-row-btn"
              title="Remove repo"
              aria-label={`Remove ${r.name}`}
              onClick={() => void remove(r.name)}
            >
              <Trash2 size={13} strokeWidth={1.5} />
            </button>
          </div>
        )}
      </For>
      <form
        class="ws-settings-row"
        onSubmit={(e) => {
          e.preventDefault();
          void add();
        }}
      >
        <input
          class="ws-add-input"
          placeholder="Git URL (https or ssh)"
          value={url()}
          disabled={cloning()}
          onInput={(e) => setUrl(e.currentTarget.value)}
        />
        <input
          class="ws-add-input"
          placeholder="Name (optional)"
          value={name()}
          disabled={cloning()}
          onInput={(e) => setName(e.currentTarget.value)}
        />
        <select
          class="ws-add-input"
          value={cred()}
          disabled={cloning()}
          onInput={(e) => setCred(e.currentTarget.value)}
        >
          <option value="">Ambient auth (ssh-agent / helpers)</option>
          <For each={creds()}>{(c) => <option value={c.name}>{c.name}</option>}</For>
        </select>
        <Button size="sm" variant="secondary" type="submit" disabled={cloning() || !url().trim()}>
          {cloning() ? 'Cloning…' : 'Clone'}
        </Button>
      </form>
    </div>
  );
}

function WorkspaceVaultsSection(props: { workspaceId: string; notify: Notify }) {
  const [vaults, setVaults] = createSignal<MemoryVault[]>([]);
  const [name, setName] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const load = (workspaceId = props.workspaceId) =>
    memoryVaults(workspaceId).then((items) =>
      setVaults(items.filter((vault) => vault.scope === 'workspace')),
    );
  createEffect(() => {
    const workspaceId = props.workspaceId;
    void load(workspaceId).catch(() => setVaults([]));
  });
  const add = async () => {
    if (!name().trim()) return;
    setBusy(true);
    try {
      await createMemoryVault(name().trim(), 'workspace', props.workspaceId);
      setName('');
      await load();
      props.notify('success', 'Workspace vault created');
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const remove = async (vault: MemoryVault) => {
    if (!window.confirm(`Delete vault "${vault.name}" and all of its memories?`)) return;
    try {
      await deleteMemoryVault(vault.name, 'workspace', props.workspaceId);
      await load();
      props.notify('success', 'Workspace vault deleted');
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <div class="ws-settings-section">
      <div class="ws-settings-section-head">
        <h2>Memory vaults</h2>
      </div>
      <p class="ws-settings-hint">
        Workspace-only graph databases. Grant access from an agent definition below.
      </p>
      <For each={vaults()}>
        {(vault) => (
          <div class="ws-settings-row">
            <span class="ws-settings-repo-name">{vault.name}</span>
            <Badge tone="neutral">workspace</Badge>
            <Button size="sm" variant="ghost" onClick={() => void remove(vault)}>
              <Trash2 size={13} />
            </Button>
          </div>
        )}
      </For>
      <form
        class="ws-add-form"
        onSubmit={(event) => {
          event.preventDefault();
          void add();
        }}
      >
        <input
          class="ws-add-input"
          placeholder="project-knowledge"
          value={name()}
          onInput={(event) => setName(event.currentTarget.value)}
        />
        <Button size="sm" variant="secondary" type="submit" disabled={busy() || !name().trim()}>
          <Plus size={13} /> New vault
        </Button>
      </form>
    </div>
  );
}

interface DefEditor {
  // Definition name being edited; null = creating a new one.
  prevName: string | null;
  name: string;
  harness: string;
  model: string;
  prompt: string;
  systemPrompt: string;
  systemPromptMode: SystemPromptMode;
  // subman account name; '' = the globally active account.
  subscription: string;
  vaults: VaultGrant[];
  disabledTools: string[];
  pinned: boolean;
  taskWorktree: boolean;
}

const DEFAULT_SYSTEM_PROMPT_MODES: Record<string, SystemPromptMode[]> = Object.fromEntries(
  TASK_HARNESSES.map((harness) => [
    harness,
    harness === 'copilot' ? [] : (['append', 'replace'] satisfies SystemPromptMode[]),
  ]),
);

// Agent-definition CRUD (spawning/attaching instances lives in the Agents
// sub-page — this owns the definitions in workspace.wcl).
function AgentDefsSection(props: { workspaceId: string; notify: Notify }) {
  const [defs, setDefs] = createSignal<AgentDef[]>([]);
  const [editor, setEditor] = createSignal<DefEditor | null>(null);
  const [saving, setSaving] = createSignal(false);
  const [harnessOptions, setHarnessOptions] = createSignal<string[]>(TASK_HARNESSES);
  const [availableVaults, setAvailableVaults] = createSignal<MemoryVault[]>([]);
  // harness name → toggleable-tool catalog, from /api/pkg/harnesses.
  const [harnessTools, setHarnessTools] = createSignal<Record<string, HarnessTool[]>>({});
  // harness name → when its tool list was discovered (null = static table).
  const [harnessToolsAt, setHarnessToolsAt] = createSignal<Record<string, string | null>>({});
  const [harnessPromptModes, setHarnessPromptModes] = createSignal<
    Record<string, SystemPromptMode[]>
  >(DEFAULT_SYSTEM_PROMPT_MODES);
  const [discovering, setDiscovering] = createSignal(false);
  // Subscription accounts for the picker; [] when subman is unavailable.
  const [accounts, setAccounts] = createSignal<SubmanAccount[]>([]);

  createEffect(() => {
    setEditor(null);
    void workspaceAgents(props.workspaceId)
      .then((r) => setDefs(r.defs))
      .catch(() => {});
    void memoryVaults(props.workspaceId)
      .then(setAvailableVaults)
      .catch(() => setAvailableVaults([]));
  });
  // Detected harnesses for the editor select; fall back to the static list.
  // Re-run after tool discovery so the checkboxes reflect the new catalog.
  const refreshHarnesses = () =>
    pkgHarnesses()
      .then((hs) => {
        const detected = hs.filter((h) => h.detected).map((h) => h.harness);
        if (detected.length) setHarnessOptions(detected);
        setHarnessTools(Object.fromEntries(hs.map((h) => [h.harness, h.tools ?? []])));
        setHarnessToolsAt(
          Object.fromEntries(hs.map((h) => [h.harness, h.tools_discovered_at ?? null])),
        );
        setHarnessPromptModes(
          Object.fromEntries(
            hs.map((h) => [
              h.harness,
              h.system_prompt_modes ?? (h.harness === 'copilot' ? [] : ['append', 'replace']),
            ]),
          ),
        );
      })
      .catch(() => {});
  void refreshHarnesses();

  // Probe the live harness for its real tool list (incl. MCP tools).
  const discoverTools = async (harness: string) => {
    setDiscovering(true);
    try {
      await pkgDiscoverTools(harness);
      await refreshHarnesses();
      props.notify('success', `Detected ${harness} tools`);
    } catch (err) {
      props.notify('danger', err instanceof Error ? err.message : String(err));
    } finally {
      setDiscovering(false);
    }
  };
  void submanAccounts()
    .then(setAccounts)
    .catch(() => setAccounts([]));

  // Accounts usable by a harness (its provider's), and the selected one.
  const accountsFor = (harness: string) => {
    const provider = PROVIDER_FOR_HARNESS[harness];
    return provider ? accounts().filter((a) => a.provider === provider) : [];
  };
  const selectedAccount = (e: DefEditor) =>
    accountsFor(e.harness).find((a) => a.name === e.subscription);
  // The account whose model list feeds the Model dropdown: the selected
  // subscription, else the provider's active account (what a spawn without
  // --subscription runs on). No account at all = free-text fallback.
  const modelAccount = (e: DefEditor) =>
    selectedAccount(e) ?? accountsFor(e.harness).find((a) => a.active);
  const accountMissing = (def: AgentDef) =>
    !!def.subscription && !accountsFor(def.harness).some((a) => a.name === def.subscription);

  const openEditor = (def?: AgentDef) =>
    setEditor(
      def
        ? {
            prevName: def.name,
            name: def.name,
            harness: def.harness,
            model: def.model ?? '',
            prompt: def.prompt ?? '',
            systemPrompt: def.system_prompt ?? '',
            systemPromptMode: def.system_prompt_mode ?? 'append',
            subscription: def.subscription ?? '',
            vaults: def.vaults ?? [],
            disabledTools: def.disabled_tools ?? [],
            pinned: def.pinned,
            taskWorktree: def.task_worktree ?? true,
          }
        : {
            prevName: null,
            name: '',
            harness: harnessOptions()[0] ?? 'claude',
            model: '',
            prompt: '',
            systemPrompt: '',
            systemPromptMode: 'append',
            subscription: '',
            vaults: [],
            disabledTools: [],
            pinned: false,
            taskWorktree: true,
          },
    );

  const save = async () => {
    const e = editor();
    if (!e) return;
    setSaving(true);
    try {
      const next = await saveAgentDef(
        props.workspaceId,
        {
          name: e.name.trim(),
          harness: e.harness,
          model: e.model.trim() || null,
          prompt: e.prompt || null,
          system_prompt: e.systemPrompt || null,
          system_prompt_mode: e.systemPrompt ? e.systemPromptMode : null,
          subscription: e.subscription || null,
          vaults: e.vaults,
          disabled_tools: e.disabledTools,
          pinned: e.pinned,
          task_worktree: e.taskWorktree,
        },
        e.prevName ?? undefined,
      );
      setDefs(next);
      setEditor(null);
      props.notify('success', e.prevName ? 'Agent saved' : 'Agent created');
    } catch (err) {
      props.notify('danger', err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const remove = async (def: AgentDef) => {
    if (!window.confirm(`Delete agent "${def.name}"? Running instances keep running.`)) return;
    try {
      setDefs(await deleteAgentDef(props.workspaceId, def.name));
      props.notify('success', `Deleted ${def.name}`);
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <div class="ws-settings-section">
      <div class="ws-settings-section-head">
        <h2>Agent definitions</h2>
        <Button size="sm" variant="secondary" onClick={() => openEditor()}>
          <Plus size={13} /> New agent
        </Button>
      </div>
      <p class="ws-settings-hint">
        Pin an organizer to keep one supervised instance running for the lifetime of the workspace.
      </p>
      <For each={defs()}>
        {(def) => (
          <div class="ws-settings-row ws-settings-def">
            <Bot size={13} strokeWidth={1.5} />
            <span class="ws-settings-repo-name">{def.name}</span>
            <Badge tone="neutral">{def.harness}</Badge>
            <Show when={def.pinned}>
              <Badge tone="success">
                <Pin size={10} /> Always on
              </Badge>
            </Show>
            <Show when={def.model}>
              <code>{def.model}</code>
            </Show>
            <Show when={def.subscription}>
              <Badge tone={accountMissing(def) ? 'danger' : 'info'}>
                {def.subscription}
                {accountMissing(def) ? ' (missing)' : ''}
              </Badge>
            </Show>
            <Show when={def.disabled_tools?.length}>
              <Badge tone="warning">{def.disabled_tools!.length} tools off</Badge>
            </Show>
            <Show when={def.system_prompt}>
              <Badge tone={def.system_prompt_mode === 'replace' ? 'warning' : 'info'}>
                system · {def.system_prompt_mode ?? 'append'}
              </Badge>
            </Show>
            <Badge tone={def.task_worktree === false ? 'warning' : 'neutral'}>
              {def.task_worktree === false ? 'main checkout' : 'task worktree'}
            </Badge>
            <span class="ws-settings-def-actions">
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
      <Show when={editor()}>
        {(e) => (
          <form
            class="agent-def-editor"
            onSubmit={(ev) => {
              ev.preventDefault();
              void save();
            }}
          >
            <div class="agent-def-editor-grid">
              <Input
                label="Name"
                placeholder="kebab-case-slug"
                value={e().name}
                disabled={saving()}
                onInput={(ev: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...e(), name: ev.currentTarget.value })
                }
              />
              <label class="agent-def-field">
                <span>Harness</span>
                <select
                  class="agent-def-select"
                  value={e().harness}
                  disabled={saving()}
                  onInput={(ev) => {
                    const harness = ev.currentTarget.value;
                    const promptModes = harnessPromptModes()[harness] ?? [];
                    if (
                      e().systemPrompt &&
                      promptModes.length === 0 &&
                      !window.confirm(
                        `${harness} does not support per-session system prompts. Clear this system prompt and switch harness?`,
                      )
                    ) {
                      ev.currentTarget.value = e().harness;
                      return;
                    }
                    const valid = new Set((harnessTools()[harness] ?? []).map((t) => t.id));
                    setEditor({
                      ...e(),
                      harness,
                      // Tool ids and accounts are harness-specific; drop
                      // ones the new harness doesn't know (mirrors server
                      // validation).
                      disabledTools: e().disabledTools.filter((t) => valid.has(t)),
                      subscription: accountsFor(harness).some((a) => a.name === e().subscription)
                        ? e().subscription
                        : '',
                      systemPrompt: promptModes.length ? e().systemPrompt : '',
                      systemPromptMode: promptModes.includes(e().systemPromptMode)
                        ? e().systemPromptMode
                        : (promptModes[0] ?? 'append'),
                    });
                  }}
                >
                  <For each={harnessOptions()}>{(h) => <option value={h}>{h}</option>}</For>
                </select>
              </label>
              <Show when={PROVIDER_FOR_HARNESS[e().harness]}>
                <label class="agent-def-field">
                  <span>Subscription</span>
                  <select
                    class="agent-def-select"
                    value={e().subscription}
                    disabled={saving()}
                    onInput={(ev) => setEditor({ ...e(), subscription: ev.currentTarget.value })}
                  >
                    <option value="">(active account)</option>
                    <For each={accountsFor(e().harness)}>
                      {(a) => <option value={a.name}>{a.name}</option>}
                    </For>
                    {/* A referenced account that no longer exists stays
                        selectable so the def can be inspected and fixed. */}
                    <Show when={e().subscription && !selectedAccount(e())}>
                      <option value={e().subscription}>{e().subscription} (missing)</option>
                    </Show>
                  </select>
                </label>
              </Show>
              <Show
                when={modelAccount(e())}
                fallback={
                  <Input
                    label="Model"
                    placeholder="optional, e.g. claude-sonnet-5"
                    value={e().model}
                    disabled={saving()}
                    onInput={(ev: InputEvent & { currentTarget: HTMLInputElement }) =>
                      setEditor({ ...e(), model: ev.currentTarget.value })
                    }
                  />
                }
              >
                {(account) => (
                  <label class="agent-def-field">
                    <span>Model</span>
                    <select
                      class="agent-def-select"
                      value={e().model}
                      disabled={saving()}
                      onInput={(ev) => setEditor({ ...e(), model: ev.currentTarget.value })}
                    >
                      <option value="">(harness default)</option>
                      <For each={account().models}>{(m) => <option value={m}>{m}</option>}</For>
                      {/* Keep a saved model visible even if it left the
                          account's list — never silently drop it. */}
                      <Show when={e().model && !account().models.includes(e().model)}>
                        <option value={e().model}>{e().model} (not in the account's list)</option>
                      </Show>
                    </select>
                  </label>
                )}
              </Show>
            </div>
            <label class="agent-def-field">
              <span>Initial user prompt</span>
              <textarea
                class="agent-def-prompt"
                rows={5}
                placeholder="Submitted to the harness when an instance starts (optional)"
                value={e().prompt}
                disabled={saving()}
                onInput={(ev) => setEditor({ ...e(), prompt: ev.currentTarget.value })}
              />
            </label>
            <Show
              when={(harnessPromptModes()[e().harness] ?? []).length > 0}
              fallback={
                <div class="agent-system-prompt-unsupported">
                  <strong>System prompt unavailable</strong>
                  <span>{e().harness} has no safe native per-session system prompt override.</span>
                </div>
              }
            >
              <div class="agent-system-prompt-editor">
                <div class="agent-system-prompt-head">
                  <div>
                    <span>System prompt</span>
                    <small>Applied before the initial user prompt and memory context.</small>
                  </div>
                  <label>
                    Mode
                    <select
                      class="agent-def-select"
                      value={e().systemPromptMode}
                      disabled={saving()}
                      onInput={(ev) =>
                        setEditor({
                          ...e(),
                          systemPromptMode: ev.currentTarget.value as SystemPromptMode,
                        })
                      }
                    >
                      <For each={harnessPromptModes()[e().harness] ?? []}>
                        {(mode) => <option value={mode}>{mode}</option>}
                      </For>
                    </select>
                  </label>
                </div>
                <textarea
                  class="agent-def-prompt"
                  rows={6}
                  placeholder="Role, behavior and constraints for this agent (optional)"
                  value={e().systemPrompt}
                  disabled={saving()}
                  onInput={(ev) => setEditor({ ...e(), systemPrompt: ev.currentTarget.value })}
                />
                <Show when={e().systemPromptMode === 'replace' && e().systemPrompt}>
                  <p class="agent-system-prompt-warning">
                    Replace removes the harness default and built-in system guidance. Tool behavior
                    may change.
                  </p>
                </Show>
              </div>
            </Show>
            <fieldset class="agent-def-field">
              <legend>Memory vault access</legend>
              <For each={availableVaults()}>
                {(vault) => {
                  const selector = `${vault.scope}/${vault.name}`;
                  const grant = () => e().vaults.find((item) => item.vault === selector);
                  return (
                    <div class="memory-grant-row">
                      <label>
                        <input
                          type="checkbox"
                          checked={!!grant()}
                          onChange={(ev) =>
                            setEditor({
                              ...e(),
                              vaults: ev.currentTarget.checked
                                ? [...e().vaults, { vault: selector, access: 'read' }]
                                : e().vaults.filter((item) => item.vault !== selector),
                            })
                          }
                        />
                        <span>{selector}</span>
                      </label>
                      <Show when={grant()}>
                        {(current) => (
                          <select
                            class="agent-def-select"
                            value={current().access}
                            onInput={(ev) =>
                              setEditor({
                                ...e(),
                                vaults: e().vaults.map((item) =>
                                  item.vault === selector
                                    ? {
                                        ...item,
                                        access: ev.currentTarget.value as 'read' | 'write',
                                      }
                                    : item,
                                ),
                              })
                            }
                          >
                            <option value="read">Read only</option>
                            <option value="write">Read and write</option>
                          </select>
                        )}
                      </Show>
                    </div>
                  );
                }}
              </For>
            </fieldset>
            <fieldset class="agent-def-field">
              <legend>
                Tools
                <Button
                  size="sm"
                  variant="ghost"
                  icon={ScanSearch}
                  disabled={saving() || discovering()}
                  title="Detect this harness's real tools, including MCP ones (spawns a headless session; needs the harness to be logged in; up to ~2 min)"
                  onClick={() => void discoverTools(e().harness)}
                >
                  {discovering() ? 'Detecting…' : 'Detect tools'}
                </Button>
              </legend>
              <Show when={harnessToolsAt()[e().harness]}>
                <p class="ws-settings-hint">
                  Detected from the harness{' '}
                  {new Date(harnessToolsAt()[e().harness]!).toLocaleString()}
                </p>
              </Show>
              <Show
                when={(harnessTools()[e().harness] ?? []).length}
                fallback={
                  <p class="ws-settings-hint">
                    {Object.keys(harnessTools()).length
                      ? 'No toggleable tools known for this harness — try Detect tools.'
                      : 'Tool catalog unavailable.'}
                  </p>
                }
              >
                <For each={harnessTools()[e().harness] ?? []}>
                  {(tool) => (
                    <div class="memory-grant-row">
                      <label title={tool.description}>
                        <input
                          type="checkbox"
                          checked={!e().disabledTools.includes(tool.id)}
                          disabled={saving()}
                          onChange={(ev) =>
                            setEditor({
                              ...e(),
                              disabledTools: ev.currentTarget.checked
                                ? e().disabledTools.filter((t) => t !== tool.id)
                                : [...e().disabledTools, tool.id],
                            })
                          }
                        />
                        <span>{tool.label}</span>
                      </label>
                    </div>
                  )}
                </For>
                {/* Saved ids the catalog no longer knows stay visible so
                    they can be re-enabled rather than silently dropped. */}
                <For
                  each={e().disabledTools.filter(
                    (t) => !(harnessTools()[e().harness] ?? []).some((tool) => tool.id === t),
                  )}
                >
                  {(tool) => (
                    <div class="memory-grant-row">
                      <label>
                        <input
                          type="checkbox"
                          checked={false}
                          disabled={saving()}
                          onChange={() =>
                            setEditor({
                              ...e(),
                              disabledTools: e().disabledTools.filter((t) => t !== tool),
                            })
                          }
                        />
                        <span>{tool} (unknown)</span>
                      </label>
                    </div>
                  )}
                </For>
              </Show>
            </fieldset>
            <label class="pinned-agent-control">
              <input
                type="checkbox"
                checked={e().taskWorktree}
                disabled={saving()}
                onChange={(ev) => setEditor({ ...e(), taskWorktree: ev.currentTarget.checked })}
              />
              <span class="pinned-agent-switch" aria-hidden="true" />
              <span>
                <strong>Open task assignments in their worktree</strong>
                <small>
                  Clear this for merge agents that should start in the repository's main checkout.
                </small>
              </span>
            </label>
            <label class="pinned-agent-control">
              <input
                type="checkbox"
                checked={e().pinned}
                disabled={saving()}
                onChange={(ev) => setEditor({ ...e(), pinned: ev.currentTarget.checked })}
              />
              <span class="pinned-agent-switch" aria-hidden="true" />
              <span>
                <strong>Keep this agent running</strong>
                <small>Start it with the workspace and reopen it whenever it exits.</small>
              </span>
            </label>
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
                disabled={saving() || !e().name.trim()}
              >
                {e().prevName ? 'Save agent' : 'Create agent'}
              </Button>
            </div>
          </form>
        )}
      </Show>
    </div>
  );
}

interface ScriptEditor {
  prevName: string | null;
  name: string;
  command: string;
  timeout: string;
}

function ScriptDefsSection(props: { workspaceId: string; notify: Notify }) {
  const [scripts, setScripts] = createSignal<ScriptDef[]>([]);
  const [editor, setEditor] = createSignal<ScriptEditor | null>(null);
  const [saving, setSaving] = createSignal(false);

  createEffect(() => {
    const workspaceId = props.workspaceId;
    setEditor(null);
    void workspaceAgents(workspaceId)
      .then((response) => setScripts(response.scripts ?? []))
      .catch(() => setScripts([]));
  });

  const openEditor = (script?: ScriptDef) =>
    setEditor(
      script
        ? {
            prevName: script.name,
            name: script.name,
            command: script.command,
            timeout: String(script.timeout_secs ?? 600),
          }
        : { prevName: null, name: '', command: '', timeout: '600' },
    );

  const save = async () => {
    const value = editor();
    if (!value) return;
    const timeout = Number.parseInt(value.timeout, 10);
    if (!Number.isFinite(timeout) || timeout < 1 || timeout > 86_400) {
      props.notify('danger', 'Timeout must be between 1 and 86400 seconds');
      return;
    }
    setSaving(true);
    try {
      const next = await saveScriptDef(
        props.workspaceId,
        {
          name: value.name.trim(),
          command: value.command,
          timeout_secs: timeout,
        },
        value.prevName ?? undefined,
      );
      setScripts(next);
      setEditor(null);
      props.notify('success', value.prevName ? 'Script saved' : 'Script created');
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setSaving(false);
    }
  };

  const remove = async (script: ScriptDef) => {
    if (
      !window.confirm(
        `Delete script "${script.name}"? Columns still referencing it will block entering cards.`,
      )
    )
      return;
    try {
      setScripts(await deleteScriptDef(props.workspaceId, script.name));
      props.notify('success', `Deleted ${script.name}`);
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <div class="ws-settings-section script-def-section">
      <div class="ws-settings-section-head">
        <div>
          <h2>Column scripts</h2>
          <span class="eyebrow">deterministic gates</span>
        </div>
        <Button size="sm" variant="secondary" onClick={() => openEditor()}>
          <Plus size={13} /> New script
        </Button>
      </div>
      <p class="ws-settings-hint">
        Scripts run through <code>/bin/sh</code> in the ticket worktree with{' '}
        <code>ACIDDOG_TASK_TASK</code> set. A successful script must move the card with{' '}
        <code>aciddog-task</code> or block it; otherwise the bridge blocks it and records the
        output. Unblocking does not rerun a gate—move the card out and back in.
      </p>
      <div class="script-def-list">
        <For each={scripts()}>
          {(script) => (
            <div class="script-def-row">
              <span class="script-def-mark" aria-hidden="true">
                <FileCode2 size={15} strokeWidth={1.5} />
              </span>
              <span class="script-def-identity">
                <strong>{script.name}</strong>
                <code title={script.command}>{script.command}</code>
              </span>
              <Badge tone="neutral">{script.timeout_secs ?? 600}s</Badge>
              <span class="ws-settings-def-actions">
                <Button size="sm" variant="ghost" onClick={() => openEditor(script)}>
                  Edit
                </Button>
                <Button size="sm" variant="ghost" onClick={() => void remove(script)}>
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
                placeholder="lint"
                value={value().name}
                disabled={saving()}
                onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...value(), name: event.currentTarget.value })
                }
              />
              <Input
                label="Timeout (seconds)"
                type="number"
                min="1"
                max="86400"
                placeholder="600"
                value={value().timeout}
                disabled={saving()}
                onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...value(), timeout: event.currentTarget.value })
                }
              />
            </div>
            <label class="agent-def-field">
              <span>Command</span>
              <textarea
                class="agent-def-prompt script-command-input"
                rows={5}
                maxlength={4096}
                spellcheck={false}
                placeholder={
                  'cargo clippy && aciddog-task task move $ACIDDOG_TASK_TASK <next-column>'
                }
                value={value().command}
                disabled={saving()}
                onInput={(event) => setEditor({ ...value(), command: event.currentTarget.value })}
              />
            </label>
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
                disabled={saving() || !value().name.trim() || !value().command.trim()}
              >
                {value().prevName ? 'Save script' : 'Create script'}
              </Button>
            </div>
          </form>
        )}
      </Show>
    </div>
  );
}
