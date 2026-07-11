import { createSignal, For, Show } from 'solid-js';
import { Pencil, Plus, Trash2 } from 'lucide-solid';

import { Badge, Button, Card, Input } from '@forge/ui';
import {
  taskTemplateCreate,
  taskTemplateDelete,
  taskTemplateUpdate,
  type TaskTemplateArgs,
} from '../../api/client';
import { TASK_HARNESSES, type TaskTemplate } from '../../api/types';
import { taskman } from '../../state/taskman';
import type { Notify } from './Tasks';

// Ephemeral agent templates: the spec for an agent that gets spun up when a
// task is assigned to the template and destroyed when the task completes.
export default function TemplatesPanel(props: { notify: Notify }) {
  const state = taskman.state;
  const [editing, setEditing] = createSignal<TaskTemplate | null | 'new'>(null);

  const remove = async (tpl: TaskTemplate) => {
    if (!window.confirm(`Delete template "${tpl.name}"?`)) return;
    const ok = await taskman.mutate(() => taskTemplateDelete(tpl.id));
    if (ok) props.notify('success', 'Template deleted');
  };

  return (
    <div class="taskman-panel">
      <Card
        title="Agent templates"
        padded={false}
        action={
          <Button variant="secondary" size="sm" icon={Plus} onClick={() => setEditing('new')}>
            New template
          </Button>
        }
      >
        <Show
          when={state.templates.length > 0}
          fallback={
            <div class="empty taskman-card-empty">
              <p>No templates. A template describes the agent to spawn for a task.</p>
            </div>
          }
        >
          <table class="ftable">
            <thead>
              <tr>
                <th>Name</th>
                <th>Harness</th>
                <th>Directory</th>
                <th>On crash</th>
                <th />
              </tr>
            </thead>
            <tbody>
              <For each={state.templates}>
                {(tpl) => (
                  <tr>
                    <td>{tpl.name}</td>
                    <td class="col-mono">{tpl.harness}</td>
                    <td class="col-mono">{tpl.cwd}</td>
                    <td>
                      <Badge tone={tpl.restart_on_crash ? 'info' : 'neutral'}>
                        {tpl.restart_on_crash ? 'respawn once' : 'unassign'}
                      </Badge>
                    </td>
                    <td class="taskman-row-actions">
                      <Button
                        variant="ghost"
                        size="sm"
                        icon={Pencil}
                        onClick={() => setEditing(tpl)}
                      >
                        Edit
                      </Button>
                      <Button
                        variant="ghost"
                        size="sm"
                        icon={Trash2}
                        onClick={() => void remove(tpl)}
                      >
                        Delete
                      </Button>
                    </td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        </Show>
      </Card>

      <Show when={editing()}>
        <TemplateForm
          template={editing() === 'new' ? null : (editing() as TaskTemplate)}
          notify={props.notify}
          onClose={() => setEditing(null)}
        />
      </Show>
    </div>
  );
}

function TemplateForm(props: {
  template: TaskTemplate | null;
  notify: Notify;
  onClose: () => void;
}) {
  const tpl = props.template;
  const [name, setName] = createSignal(tpl?.name ?? '');
  const [harness, setHarness] = createSignal(tpl?.harness ?? 'claude');
  const [cwd, setCwd] = createSignal(tpl?.cwd ?? '');
  const [args, setArgs] = createSignal((tpl?.args ?? []).join(' '));
  const [env, setEnv] = createSignal(
    Object.entries(tpl?.env ?? {})
      .map(([k, v]) => `${k}=${v}`)
      .join('\n'),
  );
  const [boot, setBoot] = createSignal(tpl?.boot_message ?? '');
  const [restart, setRestart] = createSignal(tpl?.restart_on_crash ?? false);

  const parseEnv = (): Record<string, string> | null => {
    const out: Record<string, string> = {};
    for (const line of env().split('\n')) {
      const trimmed = line.trim();
      if (!trimmed) continue;
      const eq = trimmed.indexOf('=');
      if (eq <= 0) {
        props.notify('danger', `Environment lines must be KEY=VALUE ("${trimmed}")`);
        return null;
      }
      out[trimmed.slice(0, eq)] = trimmed.slice(eq + 1);
    }
    return out;
  };

  const submit = async () => {
    if (!name().trim() || !cwd().trim()) {
      props.notify('danger', 'Name and directory are required');
      return;
    }
    const parsedEnv = parseEnv();
    if (!parsedEnv) return;
    const fields: TaskTemplateArgs = {
      name: name().trim(),
      harness: harness(),
      cwd: cwd().trim(),
      args: args().split(/\s+/).filter(Boolean),
      env: parsedEnv,
      boot_message: boot().trim() ? boot() : null,
      restart_on_crash: restart(),
    };
    const ok = await taskman.mutate(() =>
      tpl ? taskTemplateUpdate(tpl.id, fields) : taskTemplateCreate(fields),
    );
    if (ok) {
      props.notify('success', tpl ? 'Template updated' : 'Template created');
      props.onClose();
    }
  };

  return (
    <div class="taskman-modal-backdrop" onClick={() => props.onClose()}>
      <div class="taskman-modal" onClick={(e) => e.stopPropagation()}>
        <h2>{tpl ? `Edit ${tpl.name}` : 'New template'}</h2>
        <Input
          label="Name"
          help="Lowercase kebab-case"
          value={name()}
          disabled={!!tpl}
          onInput={(e: InputEvent) => setName((e.currentTarget as HTMLInputElement).value)}
        />
        <label class="taskman-field">
          <span class="eyebrow">Harness</span>
          <select
            class="task-select"
            value={harness()}
            onInput={(e) => setHarness(e.currentTarget.value)}
          >
            <For each={TASK_HARNESSES}>{(h) => <option value={h}>{h}</option>}</For>
          </select>
        </label>
        <Input
          label="Working directory"
          help="Where the spawned agent runs"
          value={cwd()}
          onInput={(e: InputEvent) => setCwd((e.currentTarget as HTMLInputElement).value)}
        />
        <Input
          label="Extra arguments"
          help="Passed through to the harness, space-separated"
          value={args()}
          onInput={(e: InputEvent) => setArgs((e.currentTarget as HTMLInputElement).value)}
        />
        <label class="taskman-field">
          <span class="eyebrow">Environment (KEY=VALUE per line)</span>
          <textarea
            class="task-textarea"
            rows={3}
            value={env()}
            onInput={(e) => setEnv(e.currentTarget.value)}
          />
        </label>
        <label class="taskman-field">
          <span class="eyebrow">Boot message (delivered to the agent's mailbox on spawn)</span>
          <textarea
            class="task-textarea"
            rows={3}
            value={boot()}
            onInput={(e) => setBoot(e.currentTarget.value)}
          />
        </label>
        <label class="taskman-check">
          <input
            type="checkbox"
            checked={restart()}
            onInput={(e) => setRestart(e.currentTarget.checked)}
          />
          <span>Respawn once if the agent crashes mid-task</span>
        </label>
        <div class="taskman-modal-actions">
          <span class="taskman-modal-spacer" />
          <Button variant="ghost" size="sm" onClick={() => props.onClose()}>
            Cancel
          </Button>
          <Button variant="primary" size="sm" onClick={() => void submit()}>
            {tpl ? 'Save' : 'Create'}
          </Button>
        </div>
      </div>
    </div>
  );
}
