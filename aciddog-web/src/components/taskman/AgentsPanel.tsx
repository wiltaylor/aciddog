import { createMemo, For, Show } from 'solid-js';
import { Power, Trash2 } from 'lucide-solid';

import { Badge, Button, Card } from '@forge/ui';
import { taskAgentDeregister, taskAgentRemove } from '../../api/client';
import type { TaskAgent } from '../../api/types';
import { taskAgentBadge, taskman } from '../../state/taskman';
import type { Notify } from './Tasks';

// Registered agents with their live state and current assignment. Persistent
// agents are aciddog-run sessions that registered themselves (--task-agent /
// config); ephemeral ones were spawned by the daemon for a template
// assignment and vanish when the task completes.
export default function AgentsPanel(props: {
  notify: Notify;
  openBoardTask: (taskId: string) => void;
}) {
  const state = taskman.state;

  const persistent = createMemo(() => state.agents.filter((a) => a.kind === 'persistent'));
  const ephemeral = createMemo(() => state.agents.filter((a) => a.kind === 'ephemeral'));

  const assignedTask = (agent: TaskAgent) =>
    state.tasks.find((t) => t.assignee === agent.id) ?? null;
  const templateName = (id: string | null | undefined) =>
    id ? (state.templates.find((t) => t.id === id)?.name ?? id) : '-';

  const deregister = async (agent: TaskAgent) => {
    const ok = await taskman.mutate(() => taskAgentDeregister(agent.id));
    if (ok) props.notify('success', `${agent.name} deregistered`);
  };
  const remove = async (agent: TaskAgent) => {
    if (!window.confirm(`Remove the registration for "${agent.name}"?`)) return;
    const ok = await taskman.mutate(() => taskAgentRemove(agent.id));
    if (ok) props.notify('success', `${agent.name} removed`);
  };

  const agentRow = (agent: TaskAgent, extra?: string) => {
    const badge = () => taskAgentBadge(agent);
    const task = () => assignedTask(agent);
    return (
      <tr>
        <td>{agent.name}</td>
        <td class="col-mono">{agent.harness ?? '-'}</td>
        <td>
          <Badge tone={badge().tone} dot>
            {badge().label}
          </Badge>
        </td>
        <td>
          <Show when={task()} fallback={<span class="taskman-muted">-</span>}>
            <a class="taskman-link" onClick={() => props.openBoardTask(task()!.id)}>
              {task()!.title}
            </a>
          </Show>
        </td>
        <td class="col-mono">{extra ?? agent.cwd ?? '-'}</td>
        <td class="taskman-row-actions">
          <Show when={agent.status === 'online' && agent.kind === 'persistent'}>
            <Button variant="ghost" size="sm" icon={Power} onClick={() => void deregister(agent)}>
              Deregister
            </Button>
          </Show>
          <Show when={agent.kind === 'persistent'}>
            <Button variant="ghost" size="sm" icon={Trash2} onClick={() => void remove(agent)}>
              Remove
            </Button>
          </Show>
          <Show when={agent.kind === 'ephemeral'}>
            <Button variant="ghost" size="sm" icon={Trash2} onClick={() => void deregister(agent)}>
              Destroy
            </Button>
          </Show>
        </td>
      </tr>
    );
  };

  return (
    <div class="taskman-panel">
      <Card title="Agents" padded={false}>
        <Show
          when={persistent().length > 0}
          fallback={
            <div class="empty taskman-card-empty">
              <p>No agents registered.</p>
              <p class="col-mono">aciddog-run run claude --task-agent my-agent</p>
            </div>
          }
        >
          <table class="ftable">
            <thead>
              <tr>
                <th>Name</th>
                <th>Harness</th>
                <th>State</th>
                <th>Assigned task</th>
                <th>Directory</th>
                <th />
              </tr>
            </thead>
            <tbody>
              <For each={persistent()}>{(a) => agentRow(a)}</For>
            </tbody>
          </table>
        </Show>
      </Card>

      <Card title="Ephemeral agents" padded={false}>
        <Show
          when={ephemeral().length > 0}
          fallback={
            <div class="empty taskman-card-empty">
              <p>None running. Assign a task to a template to spawn one.</p>
            </div>
          }
        >
          <table class="ftable">
            <thead>
              <tr>
                <th>Name</th>
                <th>Harness</th>
                <th>State</th>
                <th>Assigned task</th>
                <th>Template</th>
                <th />
              </tr>
            </thead>
            <tbody>
              <For each={ephemeral()}>{(a) => agentRow(a, templateName(a.template))}</For>
            </tbody>
          </table>
        </Show>
      </Card>
    </div>
  );
}
