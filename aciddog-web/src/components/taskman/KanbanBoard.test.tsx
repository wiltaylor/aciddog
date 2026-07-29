import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { TaskCard } from './KanbanBoard';
import type { TaskAgent, TaskItem } from '../../api/types';

const task = (over: Partial<TaskItem> = {}): TaskItem => ({
  id: 't-1',
  board: 'ws-1',
  title: 'Ship the badge',
  description: '',
  column: 'c-doing',
  tags: [],
  worklog: [],
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
  ...over,
});

const agent = (over: Partial<TaskAgent> = {}): TaskAgent => ({
  id: 'a-1',
  name: 'coder-1',
  definition: 'coder',
  status: 'online',
  run_state: 'working',
  run_pid: 4242,
  registered_at: '2026-01-01T00:00:00Z',
  last_seen_at: '2026-01-01T00:00:00Z',
  ...over,
});

let dispose: (() => void) | undefined;
afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
});

const mount = (props: Partial<Parameters<typeof TaskCard>[0]> = {}) => {
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(
    () => (
      <TaskCard
        task={props.task ?? task()}
        parentTitle={null}
        assignee={props.assignee ?? null}
        assigneeId={props.assigneeId ?? null}
        subtasks={props.subtasks ?? []}
        doneId="c-done"
        tags={[]}
        onPointerDown={vi.fn()}
        onToggleBlock={vi.fn()}
      />
    ),
    host,
  );
  return host;
};

const meta = (host: HTMLElement) => host.querySelector('.task-card-meta');
const badges = (host: HTMLElement) =>
  [...(meta(host)?.querySelectorAll('.fbadge') ?? [])].map((b) => b.textContent?.trim());

describe('TaskCard agent badge', () => {
  it('badges an online assignee with its live runner state', () => {
    const host = mount({ assignee: agent(), assigneeId: 'a-1' });
    expect(meta(host)!.textContent).toContain('@coder');
    expect(badges(host)).toEqual(['working']);
  });

  it('badges an offline assignee as offline', () => {
    const host = mount({
      assignee: agent({ status: 'offline', run_state: null, run_pid: null }),
      assigneeId: 'a-1',
    });
    expect(badges(host)).toEqual(['offline']);
  });

  it('renders no agent badge for an unassigned card', () => {
    const host = mount({ subtasks: [task({ id: 't-2', column: 'c-done' })] });
    expect(meta(host)!.textContent).not.toContain('@');
    expect(badges(host)).toEqual([]);
    expect(meta(host)!.textContent).toContain('1/1 subtasks');
  });

  // An assignee the board snapshot no longer carries still names the agent —
  // only the state badge (which we'd have to invent) goes missing.
  it('falls back to the bare assignee id when the agent is unknown', () => {
    const host = mount({ assigneeId: 'a-gone' });
    expect(meta(host)!.textContent).toContain('@a-gone');
    expect(badges(host)).toEqual([]);
  });
});
