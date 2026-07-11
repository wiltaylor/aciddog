import { createEffect, createSignal, For, onCleanup, Show } from 'solid-js';
import { Bot, Cable, Pencil, Play, Plus, RefreshCw, Square, Trash2, X } from 'lucide-solid';
import { Badge, Button, Input } from '@forge/ui';

import {
  attachWorkspaceAgent,
  deleteAgentDef,
  pkgHarnesses,
  repoInfo,
  saveAgentDef,
  spawnWorkspaceAgent,
  stopWorkspaceAgent,
  workspaceAgents,
} from '../api/client';
import type { AgentSpawnTarget } from '../api/client';
import type { AgentDef, RunnerSession } from '../api/types';
import { TASK_HARNESSES } from '../api/types';
import type { SessionStore } from '../state/session';
import { agentBadge } from '../state/session';

interface EditorState {
  // Definition name being edited; null = creating a new one.
  prevName: string | null;
  name: string;
  harness: string;
  model: string;
  prompt: string;
}

export default function WorkspaceAgents(props: { session: SessionStore; onOpen: () => void }) {
  const state = props.session.state;
  const [defs, setDefs] = createSignal<AgentDef[]>([]);
  const [sessions, setSessions] = createSignal<RunnerSession[]>([]);
  const [loading, setLoading] = createSignal(false);
  // Poll/fetch errors: cleared by the next successful poll.
  const [loadError, setLoadError] = createSignal('');
  // Action errors (spawn/stop/attach/save): sticky until dismissed or
  // replaced — the 2s poll must not wipe them before they can be read.
  const [actionError, setActionError] = createSignal('');
  const [editor, setEditor] = createSignal<EditorState | null>(null);
  const [saving, setSaving] = createSignal(false);
  // Pids with a spawn/stop in flight; def names with a spawn in flight.
  const [busy, setBusy] = createSignal<Set<string>>(new Set());
  const [harnessOptions, setHarnessOptions] = createSignal<string[]>(TASK_HARNESSES);
  // Spawn-target picker: which def's picker is open, the encoded target
  // ('root' | 'main:<repo>' | 'wt:<repo>:<name>' | 'new:<repo>'), the name for
  // a new worktree, and each repo's known worktrees (lazily fetched).
  const [spawnPicker, setSpawnPicker] = createSignal<string | null>(null);
  const [spawnTarget, setSpawnTarget] = createSignal('root');
  const [newWtName, setNewWtName] = createSignal('');
  const [repoTrees, setRepoTrees] = createSignal<Record<string, string[]>>({});
  let timer: number | undefined;

  const activeWorkspace = () => state.workspaces.find((w) => w.id === state.activeWorkspaceId);
  const workspaceRepos = () => activeWorkspace()?.repos ?? [];

  const openSpawnPicker = (def: AgentDef) => {
    setSpawnTarget('root');
    setNewWtName('');
    setSpawnPicker(def.name);
    const ws = state.activeWorkspaceId;
    if (!ws) return;
    for (const r of workspaceRepos()) {
      void repoInfo(ws, r.name)
        .then((info) =>
          setRepoTrees((prev) => ({
            ...prev,
            [r.name]: info.checkouts.filter((c) => c.kind === 'worktree').map((c) => c.name),
          })),
        )
        .catch(() => {});
    }
  };

  const parseSpawnTarget = (): AgentSpawnTarget | undefined => {
    const t = spawnTarget();
    if (t === 'root') return undefined;
    const [kind, repo, ...rest] = t.split(':');
    if (kind === 'main') return { repo };
    if (kind === 'wt') return { repo, worktree: rest.join(':') };
    if (kind === 'new') return { repo, newWorktree: newWtName().trim() };
    return undefined;
  };

  // Where an instance runs, relative to the workspace root:
  // "workspace" | "<repo>" | "<repo> : <wt>" | the cwd tail as a fallback.
  const locationLabel = (cwd: string) => {
    const root = activeWorkspace()?.root;
    if (!root) return null;
    if (cwd === root) return 'workspace';
    if (!cwd.startsWith(`${root}/`)) return cwd.split('/').pop() ?? cwd;
    const rel = cwd.slice(root.length + 1);
    const [repo, tree, wt] = rel.split('/');
    if (tree === '.tree' && wt) return `${repo} : ${wt}`;
    return rel;
  };

  const markBusy = (key: string, on: boolean) => {
    const next = new Set(busy());
    if (on) next.add(key);
    else next.delete(key);
    setBusy(next);
  };

  const attachedPane = (pid: number) =>
    state.panes.find(
      (pane) => pane.workspace_id === state.activeWorkspaceId && pane.agent_session_pid === pid,
    );

  const load = async () => {
    const workspace = state.activeWorkspaceId;
    if (!workspace) return;
    setLoading(true);
    try {
      const r = await workspaceAgents(workspace);
      setDefs(r.defs);
      setSessions(r.sessions);
      setLoadError('');
    } catch (e) {
      setLoadError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  };
  createEffect(() => {
    const workspace = state.activeWorkspaceId;
    setEditor(null);
    window.clearInterval(timer);
    if (!workspace) return;
    void load();
    timer = window.setInterval(() => void load(), 2000);
  });
  onCleanup(() => window.clearInterval(timer));
  // Detected harnesses for the editor select; fall back to the static list.
  void pkgHarnesses()
    .then((hs) => {
      const detected = hs.filter((h) => h.detected).map((h) => h.harness);
      if (detected.length) setHarnessOptions(detected);
    })
    .catch(() => {});

  const instancesOf = (def: AgentDef) => sessions().filter((s) => s.agent_name === def.name);
  const otherSessions = () =>
    sessions().filter((s) => !s.agent_name || !defs().some((d) => d.name === s.agent_name));

  const attach = async (agent: RunnerSession) => {
    const workspace = state.activeWorkspaceId;
    if (!workspace) return;
    const existing = attachedPane(agent.pid);
    if (existing) {
      props.session.selectTab(existing.tab_id);
      props.session.setActivePane(existing.id);
      props.onOpen();
      return;
    }
    try {
      const pane = await attachWorkspaceAgent(workspace, agent.pid, state.activeTabId ?? undefined);
      await props.session.refresh();
      props.session.selectTab(pane.tab_id);
      props.session.setActivePane(pane.id);
      props.onOpen();
    } catch (e) {
      setActionError(e instanceof Error ? e.message : String(e));
    }
  };

  const spawn = async (def: AgentDef, target?: AgentSpawnTarget) => {
    const workspace = state.activeWorkspaceId;
    if (!workspace) return;
    markBusy(`spawn:${def.name}`, true);
    try {
      await spawnWorkspaceAgent(workspace, def.name, target);
      setSpawnPicker(null);
      await load();
    } catch (e) {
      setActionError(e instanceof Error ? e.message : String(e));
    } finally {
      markBusy(`spawn:${def.name}`, false);
    }
  };

  const stop = async (pid: number) => {
    const workspace = state.activeWorkspaceId;
    if (!workspace) return;
    markBusy(`pid:${pid}`, true);
    try {
      await stopWorkspaceAgent(workspace, pid);
      await load();
    } catch (e) {
      setActionError(e instanceof Error ? e.message : String(e));
    } finally {
      markBusy(`pid:${pid}`, false);
    }
  };

  const remove = async (def: AgentDef) => {
    const workspace = state.activeWorkspaceId;
    if (!workspace) return;
    if (!window.confirm(`Delete agent "${def.name}"? Running instances keep running.`)) return;
    try {
      setDefs(await deleteAgentDef(workspace, def.name));
    } catch (e) {
      setActionError(e instanceof Error ? e.message : String(e));
    }
  };

  const openEditor = (def?: AgentDef) =>
    setEditor(
      def
        ? {
            prevName: def.name,
            name: def.name,
            harness: def.harness,
            model: def.model ?? '',
            prompt: def.prompt ?? '',
          }
        : {
            prevName: null,
            name: '',
            harness: harnessOptions()[0] ?? 'claude',
            model: '',
            prompt: '',
          },
    );

  const save = async () => {
    const workspace = state.activeWorkspaceId;
    const e = editor();
    if (!workspace || !e) return;
    setSaving(true);
    try {
      const next = await saveAgentDef(
        workspace,
        {
          name: e.name.trim(),
          harness: e.harness,
          model: e.model.trim() || null,
          prompt: e.prompt || null,
        },
        e.prevName ?? undefined,
      );
      setDefs(next);
      setEditor(null);
      setActionError('');
    } catch (err) {
      setActionError(err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const instanceRow = (agent: RunnerSession, extra?: { harness?: boolean }) => {
    const badge = () =>
      agent.state ? agentBadge(agent.state) : { label: 'online', tone: 'neutral' as const };
    return (
      <div class="agent-instance-row">
        <Badge tone={badge().tone} dot>
          {badge().label}
        </Badge>
        <span class="agent-instance-id">
          <Show when={extra?.harness}>
            <strong>{agent.harness}</strong>
          </Show>
          PID {agent.pid}
        </span>
        <Show when={locationLabel(agent.cwd)}>
          <span class="agent-instance-location col-mono" title={agent.cwd}>
            {locationLabel(agent.cwd)}
          </span>
        </Show>
        <span class="agent-instance-meta">
          {agent.attachments ?? 0} attached · started{' '}
          {new Date(agent.started_at).toLocaleTimeString()}
        </span>
        <span class="agent-instance-actions">
          <Button size="sm" variant="secondary" onClick={() => void attach(agent)}>
            <Cable size={13} /> {attachedPane(agent.pid) ? 'Open' : 'Attach'}
          </Button>
          <Button
            size="sm"
            variant="ghost"
            disabled={busy().has(`pid:${agent.pid}`)}
            onClick={() => void stop(agent.pid)}
          >
            <Square size={13} /> Stop
          </Button>
        </span>
      </div>
    );
  };

  return (
    <section class="workspace-index">
      <header class="workspace-index-head">
        <div>
          <span class="eyebrow">workspace.wcl</span>
          <h1>Agents</h1>
          <p>
            Agent definitions for this workspace. Spawn instances headless, then attach a console.
          </p>
        </div>
        <div class="workspace-index-actions">
          <Button size="sm" variant="secondary" disabled={loading()} onClick={() => void load()}>
            <RefreshCw size={13} /> Refresh
          </Button>
          <Button size="sm" variant="primary" onClick={() => openEditor()}>
            <Plus size={13} /> New agent
          </Button>
        </div>
      </header>
      <Show when={actionError()}>
        <div class="workspace-inline-error is-dismissable">
          <span>{actionError()}</span>
          <button
            type="button"
            class="workspace-inline-error-dismiss"
            aria-label="Dismiss error"
            onClick={() => setActionError('')}
          >
            <X size={13} />
          </button>
        </div>
      </Show>
      <Show when={loadError()}>
        <div class="workspace-inline-error">{loadError()}</div>
      </Show>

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

      <div class="agent-def-list">
        <Show
          when={defs().length || editor()}
          fallback={
            <div class="workspace-empty">
              <Bot size={28} />
              <strong>No agents defined</strong>
              <span>Define one to spawn harness instances from it.</span>
              <Button size="sm" variant="secondary" onClick={() => openEditor()}>
                <Plus size={13} /> New agent
              </Button>
            </div>
          }
        >
          <For each={defs()}>
            {(def) => (
              <article class="agent-def-card">
                <div class="agent-def-head">
                  <div class="agent-runtime-mark">
                    <Bot size={20} />
                  </div>
                  <div class="agent-def-title">
                    <div>
                      <strong>{def.name}</strong>
                      <Badge tone="neutral">{def.harness}</Badge>
                      <Show when={def.model}>
                        <code>{def.model}</code>
                      </Show>
                    </div>
                    <Show when={def.prompt}>
                      <p class="agent-def-prompt-preview">{def.prompt}</p>
                    </Show>
                  </div>
                  <div class="agent-def-actions">
                    <Button
                      size="sm"
                      variant="secondary"
                      disabled={busy().has(`spawn:${def.name}`)}
                      onClick={() => {
                        if (workspaceRepos().length === 0) void spawn(def);
                        else if (spawnPicker() === def.name) setSpawnPicker(null);
                        else openSpawnPicker(def);
                      }}
                    >
                      <Play size={13} /> New instance
                    </Button>
                    <Button size="sm" variant="ghost" onClick={() => openEditor(def)}>
                      <Pencil size={13} />
                    </Button>
                    <Button size="sm" variant="ghost" onClick={() => void remove(def)}>
                      <Trash2 size={13} />
                    </Button>
                  </div>
                </div>
                <Show when={spawnPicker() === def.name}>
                  <form
                    class="agent-spawn-picker"
                    onSubmit={(ev) => {
                      ev.preventDefault();
                      void spawn(def, parseSpawnTarget());
                    }}
                  >
                    <label class="agent-def-field">
                      <span>Run in</span>
                      <select
                        class="agent-def-select"
                        value={spawnTarget()}
                        onInput={(ev) => setSpawnTarget(ev.currentTarget.value)}
                      >
                        <option value="root">Workspace root</option>
                        <For each={workspaceRepos()}>
                          {(r) => (
                            <>
                              <option value={`main:${r.name}`}>{r.name} (main)</option>
                              <For each={repoTrees()[r.name] ?? []}>
                                {(wt) => (
                                  <option value={`wt:${r.name}:${wt}`}>
                                    {r.name} : {wt}
                                  </option>
                                )}
                              </For>
                              <option value={`new:${r.name}`}>{r.name} : new worktree…</option>
                            </>
                          )}
                        </For>
                      </select>
                    </label>
                    <Show when={spawnTarget().startsWith('new:')}>
                      <input
                        class="agent-def-select"
                        placeholder="Worktree name (becomes the branch)"
                        value={newWtName()}
                        onInput={(ev) => setNewWtName(ev.currentTarget.value)}
                      />
                    </Show>
                    <span class="agent-spawn-picker-actions">
                      <Button
                        size="sm"
                        variant="ghost"
                        type="button"
                        onClick={() => setSpawnPicker(null)}
                      >
                        Cancel
                      </Button>
                      <Button
                        size="sm"
                        variant="primary"
                        type="submit"
                        disabled={
                          busy().has(`spawn:${def.name}`) ||
                          (spawnTarget().startsWith('new:') && !newWtName().trim())
                        }
                      >
                        <Play size={13} /> Spawn
                      </Button>
                    </span>
                  </form>
                </Show>
                <div class="agent-instance-list">
                  <Show
                    when={instancesOf(def).length}
                    fallback={<span class="agent-instance-none">No running instances</span>}
                  >
                    <For each={instancesOf(def)}>{(agent) => instanceRow(agent)}</For>
                  </Show>
                </div>
              </article>
            )}
          </For>
        </Show>
      </div>

      <Show when={otherSessions().length}>
        <h2 class="agent-section-title">Other sessions</h2>
        <p class="agent-section-sub">
          Running aciddog-run sessions in this workspace that no definition claims.
        </p>
        <div class="agent-def-list">
          <For each={otherSessions()}>
            {(agent) => (
              <article class="agent-def-card">
                <div class="agent-instance-list is-bare">
                  {instanceRow(agent, { harness: true })}
                </div>
              </article>
            )}
          </For>
        </div>
      </Show>
    </section>
  );
}
