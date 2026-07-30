import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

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
  client: {
    taskArchiveColumn: vi.fn(),
    taskArchived: vi.fn(),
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

vi.mock('../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/client')>()),
  ...hoisted.client,
}));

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

// The heading buttons all share `.kanban-col-add`, so every assertion goes
// through the aria-label — which is also what a screen reader has to work with.
const headButton = (host: HTMLElement, label: string, colIndex = 0) =>
  [...host.querySelectorAll('.kanban-col-head')][colIndex]?.querySelector<HTMLButtonElement>(
    `[aria-label="${label}"]`,
  ) ?? null;

describe('KanbanBoard add-task button', () => {
  it('renders the + only in the leftmost column heading', () => {
    const host = mountBoard([
      column(),
      column({ id: 'c-doing', name: 'Doing', order: 1 }),
      column({ id: 'c-done', name: 'Done', order: 2 }),
    ]);
    const heads = [...host.querySelectorAll('.kanban-col-head')];
    expect(heads.map((h) => !!h.querySelector('[aria-label="Add task"]'))).toEqual([
      true,
      false,
      false,
    ]);
    // The page head keeps the board name and loses its own add button.
    expect(host.querySelector('.page-head h1')!.textContent).toBe('Main');
    expect(host.querySelector('.page-actions')).toBeNull();
  });

  it('names the + for assistive tech and opens the new-task modal', () => {
    const host = mountBoard([column()]);
    const btn = headButton(host, 'Add task')!;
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

describe('KanbanBoard archive buttons', () => {
  const columns = [
    column(),
    column({ id: 'c-doing', name: 'Doing', order: 1 }),
    column({ id: 'c-done', name: 'Done', order: 2 }),
  ];

  const mountWithNotify = (tasks: TaskItem[]) => {
    hoisted.taskState.columns = columns;
    hoisted.taskState.tasks = tasks;
    hoisted.taskState.boards = [{ id: 'ws-1', name: 'Main' }];
    const notify = vi.fn();
    const host = document.createElement('div');
    document.body.append(host);
    dispose = render(
      () => (
        <KanbanBoard
          session={{ state: { panes: [], workspaces: [] } } as unknown as SessionStore}
          notify={notify}
        />
      ),
      host,
    );
    return { host, notify };
  };
  const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

  beforeEach(() => {
    hoisted.client.taskArchiveColumn.mockReset();
    hoisted.client.taskArchived.mockReset();
    hoisted.client.taskArchived.mockResolvedValue([]);
  });
  afterEach(() => {
    hoisted.taskState.tasks = [];
    vi.unstubAllGlobals();
  });

  // Archiving is a Done-column concept; the other headings must stay clean.
  it('renders Archive and View archives only in the Done column heading', () => {
    const { host } = mountWithNotify([task({ column: 'c-done' })]);
    const heads = [...host.querySelectorAll('.kanban-col-head')];
    expect(heads.map((h) => !!h.querySelector('[aria-label="Archive Done"]'))).toEqual([
      false,
      false,
      true,
    ]);
    expect(heads.map((h) => !!h.querySelector('[aria-label="View archives"]'))).toEqual([
      false,
      false,
      true,
    ]);
  });

  // Nothing to file — but there may still be archives to read.
  it('disables Archive on an empty Done column and keeps View archives usable', () => {
    const { host } = mountWithNotify([task({ column: 'c-doing' })]);
    expect(headButton(host, 'Archive Done', 2)!.disabled).toBe(true);
    expect(headButton(host, 'View archives', 2)!.disabled).toBe(false);
  });

  it('archives the Done column after the confirm and reports what was skipped', async () => {
    window.confirm = vi.fn(() => true);
    hoisted.client.taskArchiveColumn.mockResolvedValue({
      archived: 2,
      skipped: [{ task: 't-9', reason: 'assigned' }],
    });
    const { host, notify } = mountWithNotify([
      task({ id: 't-1', column: 'c-done' }),
      task({ id: 't-2', column: 'c-done' }),
    ]);

    headButton(host, 'Archive Done', 2)!.click();
    await flush();

    expect(window.confirm).toHaveBeenCalledWith(
      'Archive 2 card(s) in Done? They stay readable under View archives.',
    );
    expect(hoisted.client.taskArchiveColumn).toHaveBeenCalledWith('c-done');
    expect(notify).toHaveBeenCalledWith('success', expect.stringContaining('skipped 1'));
  });

  // A whole column that archives nothing must not look like a no-op click.
  it('says why when every Done card was skipped', async () => {
    window.confirm = vi.fn(() => true);
    hoisted.client.taskArchiveColumn.mockResolvedValue({
      archived: 0,
      skipped: [{ task: 't-1', reason: 'blocked' }],
    });
    const { host, notify } = mountWithNotify([task({ id: 't-1', column: 'c-done' })]);

    headButton(host, 'Archive Done', 2)!.click();
    await flush();

    expect(notify).toHaveBeenCalledWith('danger', expect.stringContaining('Nothing to archive'));
  });

  it('archives nothing when the confirm is declined', async () => {
    window.confirm = vi.fn(() => false);
    const { host, notify } = mountWithNotify([task({ id: 't-1', column: 'c-done' })]);

    headButton(host, 'Archive Done', 2)!.click();
    await flush();

    expect(hoisted.client.taskArchiveColumn).not.toHaveBeenCalled();
    expect(notify).not.toHaveBeenCalled();
  });

  it('opens the archives modal from the Done heading', async () => {
    const { host } = mountWithNotify([]);
    expect(host.querySelector('.taskman-archives-modal')).toBeNull();

    headButton(host, 'View archives', 2)!.click();
    await flush();

    expect(host.querySelector('.taskman-archives-modal')!.textContent).toContain('Archived cards');
    expect(hoisted.client.taskArchived).toHaveBeenCalledWith('ws-1', 'ws-1');
  });
});
