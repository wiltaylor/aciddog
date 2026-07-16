import { createEffect, createMemo, createSignal, For, on, Show } from 'solid-js';
import { ArrowDown, ArrowRightLeft, ArrowUp, Plus, Trash2 } from 'lucide-solid';

import { Button } from '@forge/ui';
import {
  taskBoard,
  taskColumnCreate,
  taskColumnDelete,
  taskColumnUpdate,
  workspaceAgents,
} from '../../api/client';
import type { AgentDef, ScriptDef, TaskColumn } from '../../api/types';
import { taskman } from '../../state/taskman';
import { OfflineHint, type Notify } from '../taskman/notify';

// A board's columns: rename, description, transitions, automation binding, WIP
// limit, reorder, add and delete. The board picker fetches the selected
// board's snapshot locally so any board is editable regardless of which one
// the Board page is showing.
export default function ColumnsSection(props: { notify: Notify }) {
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
      .catch((e) => {
        setAgentDefs([]);
        setScriptDefs([]);
        props.notify(
          'danger',
          `Failed to load automations: ${e instanceof Error ? e.message : String(e)}`,
        );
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
