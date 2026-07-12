import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import { ArrowDown, ArrowUp, Bot, GitBranch, Pin, Plus, Trash2 } from 'lucide-solid';

import { Badge, Button, Input } from '@forge/ui';
import {
  deleteAgentDef,
  createMemoryVault,
  deleteMemoryVault,
  gitCreds,
  pkgHarnesses,
  memoryVaults,
  repoAdd,
  repoRemove,
  saveAgentDef,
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
  MemoryVault,
  TaskColumnStatus,
  TaskTagColor,
  VaultGrant,
} from '../api/types';
import { TASK_HARNESSES, TASK_TAG_COLORS } from '../api/types';
import type { SessionStore } from '../state/session';
import { taskman } from '../state/taskman';
import { OfflineHint, ToastHost, createToast, type Notify } from './taskman/notify';

const COLUMN_STATUSES: TaskColumnStatus[] = ['todo', 'in_progress', 'done'];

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
          <p>Name, board columns, repos and agent definitions for this workspace.</p>
        </div>
      </header>

      <Show when={workspace()}>
        {(w) => (
          <>
            <GeneralSection session={props.session} workspaceId={w().id} name={w().name} />
            <ColumnsSection notify={notify} />
            <TagsSection notify={notify} />
            <ReposSection
              session={props.session}
              workspaceId={w().id}
              repos={w().repos}
              notify={notify}
            />
            <WorkspaceVaultsSection workspaceId={w().id} notify={notify} />
            <AgentDefsSection workspaceId={w().id} notify={notify} />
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
    if (!state.workspace || !name().trim()) return;
    if (await run(() => taskTagCreate(state.workspace!, name().trim(), color()), 'Tag added'))
      setName('');
  };
  return (
    <div class="ws-settings-section">
      <h2>Tags</h2>
      <p class="ws-settings-hint">Colored labels available to tasks in this workspace.</p>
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
              void run(() => taskTagsAddDefaults(state.workspace!), 'Default tags added')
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

// The board's columns: rename, status mapping, reorder, add and delete.
// Data comes from the taskman store (already pointed at this workspace).
function ColumnsSection(props: { notify: Notify }) {
  const state = taskman.state;
  const [newName, setNewName] = createSignal('');
  const [newStatus, setNewStatus] = createSignal<TaskColumnStatus>('todo');

  const columns = createMemo(() => [...state.columns].sort((a, b) => a.order - b.order));

  const run = async (fn: () => Promise<unknown>, okMsg?: string) => {
    const result = await taskman.mutate(fn);
    if (result !== undefined && okMsg) props.notify('success', okMsg);
    else if (result === undefined && state.error) props.notify('danger', state.error);
    return result;
  };

  const add = async () => {
    const name = newName().trim();
    const ws = state.workspace;
    if (!name || !ws) return;
    if (await run(() => taskColumnCreate(ws, name, { status: newStatus() }), 'Column added')) {
      setNewName('');
      setNewStatus('todo');
    }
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

  return (
    <div class="ws-settings-section">
      <h2>Board columns</h2>
      <p class="ws-settings-hint">
        Each column maps to a workflow status — agents complete tasks by moving them into a{' '}
        <em>done</em> column, whatever it's named.
      </p>
      <Show when={state.available} fallback={<OfflineHint />}>
        <div class="column-rows">
          <For each={columns()}>
            {(col, i) => (
              <div class="column-row">
                <input
                  class="ws-add-input"
                  value={col.name}
                  onChange={(e) => rename(col.id, e.currentTarget.value, col.name)}
                />
                <select
                  class="ws-add-input"
                  value={col.status}
                  onInput={(e) =>
                    void run(
                      () =>
                        taskColumnUpdate(col.id, {
                          status: e.currentTarget.value as TaskColumnStatus,
                        }),
                      'Status updated',
                    )
                  }
                >
                  <For each={COLUMN_STATUSES}>{(s) => <option value={s}>{s}</option>}</For>
                </select>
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
          <select
            class="ws-add-input"
            value={newStatus()}
            onInput={(e) => setNewStatus(e.currentTarget.value as TaskColumnStatus)}
          >
            <For each={COLUMN_STATUSES}>{(s) => <option value={s}>{s}</option>}</For>
          </select>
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
  vaults: VaultGrant[];
  pinned: boolean;
}

// Agent-definition CRUD (spawning/attaching instances lives in the Agents
// sub-page — this owns the definitions in workspace.wcl).
function AgentDefsSection(props: { workspaceId: string; notify: Notify }) {
  const [defs, setDefs] = createSignal<AgentDef[]>([]);
  const [editor, setEditor] = createSignal<DefEditor | null>(null);
  const [saving, setSaving] = createSignal(false);
  const [harnessOptions, setHarnessOptions] = createSignal<string[]>(TASK_HARNESSES);
  const [availableVaults, setAvailableVaults] = createSignal<MemoryVault[]>([]);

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
  void pkgHarnesses()
    .then((hs) => {
      const detected = hs.filter((h) => h.detected).map((h) => h.harness);
      if (detected.length) setHarnessOptions(detected);
    })
    .catch(() => {});

  const openEditor = (def?: AgentDef) =>
    setEditor(
      def
        ? {
            prevName: def.name,
            name: def.name,
            harness: def.harness,
            model: def.model ?? '',
            prompt: def.prompt ?? '',
            vaults: def.vaults ?? [],
            pinned: def.pinned,
          }
        : {
            prevName: null,
            name: '',
            harness: harnessOptions()[0] ?? 'claude',
            model: '',
            prompt: '',
            vaults: [],
            pinned: false,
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
          vaults: e.vaults,
          pinned: e.pinned,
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
                  onInput={(ev) => setEditor({ ...e(), harness: ev.currentTarget.value })}
                >
                  <For each={harnessOptions()}>{(h) => <option value={h}>{h}</option>}</For>
                </select>
              </label>
              <Input
                label="Model"
                placeholder="optional, e.g. claude-sonnet-5"
                value={e().model}
                disabled={saving()}
                onInput={(ev: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...e(), model: ev.currentTarget.value })
                }
              />
            </div>
            <label class="agent-def-field">
              <span>Initial prompt</span>
              <textarea
                class="agent-def-prompt"
                rows={5}
                placeholder="Submitted to the harness when an instance starts (optional)"
                value={e().prompt}
                disabled={saving()}
                onInput={(ev) => setEditor({ ...e(), prompt: ev.currentTarget.value })}
              />
            </label>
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
