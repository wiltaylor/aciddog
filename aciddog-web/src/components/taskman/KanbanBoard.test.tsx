import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { TaskAgent, TaskColumn, TaskItem } from '../../api/types';
import type { SessionStore } from '../../state/session';

// The store is a module singleton driven by the daemon; the board only reads
// a handful of fields, so the board-level tests hand it a plain snapshot. The
// column helpers stay real — TaskCard's badge tests depend on them.
const hoisted = vi.hoisted(() => ({
  taskState: {
    workspace: 'ws-1' as string | null,
    boards: [] as unknown[],
    columns: [] as unknown[],
    tags: [] as unknown[],
    tasks: [] as unknown[],
    agents: [] as unknown[],
    detailId: null as string | null,
    detail: null as unknown,
  },
}));

vi.mock('../../state/taskman', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../state/taskman')>();
  return {
    ...actual,
    taskman: {
      state: hoisted.taskState,
      activeBoardId: () => 'ws-1',
      mutate: <T,>(fn: () => Promise<T>) => fn(),
      openTask: vi.fn(),
    },
  };
});

import KanbanBoard, { TaskCard } from './KanbanBoard';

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

const column = (over: Partial<TaskColumn> = {}): TaskColumn => ({
  id: 'c-backlog',
  board: 'ws-1',
  name: 'Backlog',
  order: 0,
  description: '',
  ...over,
});

const mountBoard = (columns: TaskColumn[]) => {
  hoisted.taskState.columns = columns;
  hoisted.taskState.boards = [{ id: 'ws-1', name: 'Main' }];
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(
    () => (
      <KanbanBoard
        session={{ state: { panes: [], workspaces: [] } } as unknown as SessionStore}
        notify={vi.fn()}
      />
    ),
    host,
  );
  return host;
};

afterEach(() => {
  hoisted.taskState.columns = [];
  hoisted.taskState.boards = [];
});

describe('KanbanBoard add-task button', () => {
  it('renders the + only in the leftmost column heading', () => {
    const host = mountBoard([
      column(),
      column({ id: 'c-doing', name: 'Doing', order: 1 }),
      column({ id: 'c-done', name: 'Done', order: 2 }),
    ]);
    const heads = [...host.querySelectorAll('.kanban-col-head')];
    expect(heads.map((h) => !!h.querySelector('.kanban-col-add'))).toEqual([true, false, false]);
    // The page head keeps the board name and loses its own add button.
    expect(host.querySelector('.page-head h1')!.textContent).toBe('Main');
    expect(host.querySelector('.page-actions')).toBeNull();
  });

  it('names the + for assistive tech and opens the new-task modal', () => {
    const host = mountBoard([column()]);
    const btn = host.querySelector<HTMLButtonElement>('.kanban-col-add')!;
    expect(btn.getAttribute('aria-label')).toBe('Add task');
    expect(btn.title).toBe('Add task');
    expect(host.querySelector('.taskman-modal')).toBeNull();
    btn.click();
    expect(host.querySelector('.taskman-modal')!.textContent).toContain('New task');
  });

  it('renders no + when the board has no columns', () => {
    const host = mountBoard([]);
    expect(host.querySelector('.kanban-col-add')).toBeNull();
  });
});
