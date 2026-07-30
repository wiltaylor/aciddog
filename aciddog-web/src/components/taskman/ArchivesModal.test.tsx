import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { TaskItem } from '../../api/types';

// The store is a module singleton driven by the daemon; the modal only reads
// the workspace, the active board and the board's tags.
const hoisted = vi.hoisted(() => ({
  taskState: {
    workspace: 'ws-1' as string | null,
    tags: [] as unknown[],
  },
  taskman: {
    openTask: vi.fn(),
  },
  client: {
    taskArchived: vi.fn(),
    taskUnarchive: vi.fn(),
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
      openTask: hoisted.taskman.openTask,
    },
  };
});

vi.mock('../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/client')>()),
  ...hoisted.client,
}));

import ArchivesModal from './ArchivesModal';

const task = (over: Partial<TaskItem> = {}): TaskItem => ({
  id: 't-1',
  board: 'ws-1',
  title: 'Ship the badge',
  description: '',
  column: 'c-done',
  tags: [],
  worklog: [],
  archived_at: '2026-07-30T06:00:00Z',
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
  ...over,
});

let dispose: (() => void) | undefined;
const flush = () => new Promise((resolve) => setTimeout(resolve, 0));

beforeEach(() => {
  hoisted.taskman.openTask.mockReset();
  hoisted.client.taskArchived.mockReset();
  hoisted.client.taskUnarchive.mockReset();
  hoisted.taskState.tags = [{ id: 'tg-1', board: 'ws-1', name: 'infra', color: 'blue' }];
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
});

const mount = async () => {
  const notify = vi.fn();
  const onClose = vi.fn();
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(() => <ArchivesModal notify={notify} onClose={onClose} />, host);
  await flush();
  return { host, notify, onClose };
};

const rows = (host: HTMLElement) => [...host.querySelectorAll<HTMLElement>('.taskman-archive-row')];

describe('ArchivesModal', () => {
  it('lists the board archives with their id, tags and archived date', async () => {
    hoisted.client.taskArchived.mockResolvedValue([
      task({ tags: ['tg-1'] }),
      task({ id: 't-2', title: 'Older card' }),
    ]);
    const { host } = await mount();

    // Its own fetch, board-scoped: archived cards are absent from the board
    // snapshot, so they cannot come from the store.
    expect(hoisted.client.taskArchived).toHaveBeenCalledWith('ws-1', 'ws-1');
    expect(rows(host)).toHaveLength(2);
    expect(rows(host)[0].textContent).toContain('Ship the badge');
    expect(rows(host)[0].textContent).toContain('t-1');
    expect(rows(host)[0].textContent).toContain('archived');
    expect(rows(host)[0].querySelector('.task-tag')).not.toBeNull();
  });

  it('opens the task drawer when the row itself is clicked', async () => {
    hoisted.client.taskArchived.mockResolvedValue([task()]);
    const { host, onClose } = await mount();

    rows(host)[0].click();
    await flush();

    expect(hoisted.taskman.openTask).toHaveBeenCalledWith('t-1');
    expect(onClose).toHaveBeenCalled();
  });

  it('unarchives a row and refetches the list instead of opening the card', async () => {
    hoisted.client.taskArchived.mockResolvedValueOnce([task()]).mockResolvedValueOnce([]);
    hoisted.client.taskUnarchive.mockResolvedValue({ unarchived: 1 });
    const { host, notify, onClose } = await mount();

    const button = [...rows(host)[0].querySelectorAll<HTMLButtonElement>('button')].find((b) =>
      /Unarchive/.test(b.textContent ?? ''),
    )!;
    button.click();
    await flush();

    expect(hoisted.client.taskUnarchive).toHaveBeenCalledWith('t-1');
    expect(notify).toHaveBeenCalledWith('success', expect.stringContaining('Ship the badge'));
    // The row click must not fire as well, and the modal stays open.
    expect(hoisted.taskman.openTask).not.toHaveBeenCalled();
    expect(onClose).not.toHaveBeenCalled();
    expect(hoisted.client.taskArchived).toHaveBeenCalledTimes(2);
    expect(rows(host)).toHaveLength(0);
  });

  it('says so when the board has no archives', async () => {
    hoisted.client.taskArchived.mockResolvedValue([]);
    const { host } = await mount();
    expect(host.querySelector('.taskman-archives-empty')!.textContent).toBe(
      'No archived cards on this board.',
    );
  });

  it('keeps the failure visible instead of showing an empty archive', async () => {
    hoisted.client.taskArchived.mockRejectedValue(new Error('taskd_unavailable'));
    const { host } = await mount();
    expect(host.querySelector('.taskman-archives-empty')).toBeNull();
    expect(host.textContent).toContain('taskd_unavailable');
  });
});
