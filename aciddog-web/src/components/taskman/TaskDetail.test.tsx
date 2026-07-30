import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

import type { Pane, TaskAgent, TaskItem } from '../../api/types';
import type { SessionStore } from '../../state/session';

// The store is a module singleton driven by the daemon; the drawer only reads
// a handful of fields, so tests hand it a plain snapshot. `taskAgentBadge` and
// the column helpers stay real — the badge mapping is what we're asserting.
const hoisted = vi.hoisted(() => ({
  taskState: {
    workspace: 'ws-1' as string | null,
    columns: [] as unknown[],
    tags: [] as unknown[],
    boards: [] as unknown[],
    agents: [] as unknown[],
    detail: null as unknown,
  },
  client: {
    attachWorkspaceAgent: vi.fn(),
    workspaceAgents: vi.fn(),
    // The Recent activity section polls these; stubbed so the drawer's own
    // tests never reach the network (AgentActivity.test.tsx owns its states).
    chatLogs: vi.fn(),
    chatLogRead: vi.fn(),
  },
}));

vi.mock('../../state/taskman', async (importOriginal) => {
  const actual = await importOriginal<typeof import('../../state/taskman')>();
  return {
    ...actual,
    taskman: {
      state: hoisted.taskState,
      mutate: <T,>(fn: () => Promise<T>) => fn(),
      openTask: vi.fn(),
    },
  };
});

vi.mock('../../api/client', async (importOriginal) => ({
  ...(await importOriginal<typeof import('../../api/client')>()),
  ...hoisted.client,
}));

import TaskDetail from './TaskDetail';

const task = (over: Partial<TaskItem> = {}): TaskItem => ({
  id: 't-1',
  board: 'ws-1',
  title: 'Ship the badge',
  description: '',
  column: 'c-doing',
  assignee: 'a-1',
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

const pane = (over: Partial<Pane> = {}): Pane => ({
  id: 'p-1',
  workspace_id: 'ws-1',
  tab_id: 'tab-9',
  kind: 'terminal',
  title: 'coder',
  agent: 'claude',
  agent_session_pid: 4242,
  ...over,
});

const sessionStub = (panes: Pane[]) => ({
  state: { panes, workspaces: [{ id: 'ws-1', name: 'ws', repos: [] }], activeTabId: 'tab-1' },
  selectTab: vi.fn(),
  setActivePane: vi.fn(),
  refresh: vi.fn().mockResolvedValue(undefined),
});

let dispose: (() => void) | undefined;

beforeEach(() => {
  hoisted.client.attachWorkspaceAgent.mockReset();
  hoisted.client.workspaceAgents.mockReset();
  hoisted.client.workspaceAgents.mockResolvedValue({ defs: [], scripts: [], sessions: [] });
  hoisted.client.chatLogs.mockReset();
  hoisted.client.chatLogs.mockResolvedValue([]);
  hoisted.client.chatLogRead.mockReset();
  hoisted.taskState.workspace = 'ws-1';
  hoisted.taskState.agents = [];
  hoisted.taskState.detail = null;
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
});

const flush = () => new Promise((resolve) => setTimeout(resolve, 20));

const mount = async (assignee: TaskAgent | null, panes: Pane[] = []) => {
  hoisted.taskState.agents = assignee ? [assignee] : [];
  hoisted.taskState.detail = { task: task(), children: [] };
  const session = sessionStub(panes);
  const onOpenWorkspace = vi.fn();
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(
    () => (
      <TaskDetail
        session={session as unknown as SessionStore}
        notify={vi.fn()}
        onOpenWorkspace={onOpenWorkspace}
      />
    ),
    host,
  );
  await flush();
  return { host, session, onOpenWorkspace };
};

// The Assignee section, found by its eyebrow so the assertions can't drift
// onto another section's badges or buttons.
const assigneeSection = (host: HTMLElement) =>
  [...host.querySelectorAll<HTMLElement>('.task-detail-section')].find(
    (section) => section.querySelector('.eyebrow')?.textContent?.trim() === 'Assignee',
  )!;
const attachButton = (host: HTMLElement) =>
  [...assigneeSection(host).querySelectorAll<HTMLButtonElement>('button')].find((b) =>
    /Attach|Open/.test(b.textContent ?? ''),
  );

describe('TaskDetail assigned agent', () => {
  it('badges the assignee and offers Attach when no pane holds its runner', async () => {
    const { host, session, onOpenWorkspace } = await mount(agent());
    const section = assigneeSection(host);
    expect(section.textContent).toContain('@coder');
    expect(section.querySelector('.fbadge')!.textContent!.trim()).toBe('working');

    const button = attachButton(host)!;
    expect(button.textContent).toContain('Attach');

    hoisted.client.attachWorkspaceAgent.mockResolvedValue(pane({ id: 'p-new', tab_id: 'tab-3' }));
    button.click();
    await flush();

    // The active tab is offered as the attach target, as in WorkspaceAgents.
    expect(hoisted.client.attachWorkspaceAgent).toHaveBeenCalledWith('ws-1', 4242, 'tab-1');
    expect(session.selectTab).toHaveBeenCalledWith('tab-3');
    expect(session.setActivePane).toHaveBeenCalledWith('p-new');
    expect(onOpenWorkspace).toHaveBeenCalled();
  });

  it('reads Open and re-focuses the existing pane instead of attaching twice', async () => {
    const { host, session, onOpenWorkspace } = await mount(agent(), [pane()]);
    const button = attachButton(host)!;
    expect(button.textContent).toContain('Open');

    button.click();
    await flush();

    expect(hoisted.client.attachWorkspaceAgent).not.toHaveBeenCalled();
    expect(session.selectTab).toHaveBeenCalledWith('tab-9');
    expect(session.setActivePane).toHaveBeenCalledWith('p-1');
    expect(onOpenWorkspace).toHaveBeenCalled();
  });

  // A pane in another workspace happens to share the pid space; it must not
  // be mistaken for this agent's pane.
  it('ignores a same-pid pane belonging to another workspace', async () => {
    const { host } = await mount(agent(), [pane({ workspace_id: 'ws-2' })]);
    expect(attachButton(host)!.textContent).toContain('Attach');
  });

  it('shows the offline badge and no attach button for a dead agent', async () => {
    const { host } = await mount(agent({ status: 'offline', run_state: null, run_pid: null }));
    expect(assigneeSection(host).querySelector('.fbadge')!.textContent!.trim()).toBe('offline');
    expect(attachButton(host)).toBeUndefined();
  });

  // Registered over the CLI without a runner session: online, but nothing to
  // attach to.
  it('shows no attach button for an online agent with no runner pid', async () => {
    const { host } = await mount(agent({ run_pid: null, run_state: null }));
    expect(assigneeSection(host).querySelector('.fbadge')!.textContent!.trim()).toBe('online');
    expect(attachButton(host)).toBeUndefined();
  });

  // The drawer's half of the Recent activity section: it is mounted, and it is
  // pointed at the live assignee's session (its own states are covered by
  // AgentActivity.test.tsx).
  it('previews the live assignee’s transcript inline, without leaving the board', async () => {
    const log = {
      id: 'chat-1-4242',
      harness: 'claude',
      cwd: '/work/ws',
      pid: 4242,
      started_at: '2026-07-30T05:18:14Z',
      status: 'active' as const,
      events: 1,
    };
    hoisted.client.chatLogs.mockResolvedValue([log]);
    hoisted.client.chatLogRead.mockResolvedValue({
      manifest: log,
      records: [
        {
          record: 'event',
          seq: 1,
          at: '2026-07-30T05:18:20Z',
          raw: {
            type: 'assistant',
            message: { id: 'm-1', content: [{ type: 'text', text: 'reading the drawer' }] },
          },
        },
      ],
    });

    const { host } = await mount(agent());
    expect(hoisted.client.chatLogs).toHaveBeenCalledWith('ws-1');
    const row = host.querySelector('.agent-activity-row')!;
    expect(row.textContent).toContain('reading the drawer');
  });

  it('issues no chat-log reads for an offline assignee', async () => {
    await mount(agent({ status: 'offline', run_state: null, run_pid: null }));
    expect(hoisted.client.chatLogs).not.toHaveBeenCalled();
  });
});

// An archived card is off the board: the daemon refuses every board-state
// change on it, but `state.columns` still resolves the column, so the controls
// that would 409 have to be hidden here rather than merely fail politely.
describe('TaskDetail archived card', () => {
  const mountArchived = async (over: Partial<TaskItem> = {}) => {
    hoisted.taskState.agents = [];
    hoisted.taskState.columns = [
      { id: 'c-doing', board: 'ws-1', name: 'Doing', order: 0, description: '' },
      { id: 'c-done', board: 'ws-1', name: 'Done', order: 1, description: '' },
    ];
    hoisted.taskState.boards = [
      { id: 'ws-1', name: 'Main' },
      { id: 'b-2', name: 'Other' },
    ];
    hoisted.taskState.detail = {
      task: task({ column: 'c-done', assignee: null, ...over }),
      children: [],
    };
    const host = document.createElement('div');
    document.body.append(host);
    dispose = render(
      () => <TaskDetail session={sessionStub([]) as unknown as SessionStore} notify={vi.fn()} />,
      host,
    );
    await flush();
    return host;
  };
  const buttonNamed = (host: HTMLElement, name: RegExp) =>
    [...host.querySelectorAll<HTMLButtonElement>('button')].find((b) =>
      name.test(b.textContent ?? ''),
    );

  afterEach(() => {
    hoisted.taskState.columns = [];
    hoisted.taskState.boards = [];
  });

  it('badges the card, drops the board-state controls and offers Unarchive', async () => {
    const host = await mountArchived({ archived_at: '2026-07-30T06:00:00Z' });

    const badges = [...host.querySelectorAll('.task-detail-meta .fbadge')].map((b) =>
      b.textContent?.trim(),
    );
    expect(badges).toContain('archived');
    expect(
      host.querySelector('.task-detail-meta [title="Archived 2026-07-30T06:00:00Z"]'),
    ).not.toBeNull();
    expect(buttonNamed(host, /^Unarchive$/)).not.toBeUndefined();
    // Move-to-column, move-to-board and Block would all be refused with a 409.
    expect([...host.querySelectorAll('option')].map((o) => o.textContent)).not.toContain(
      'Move to…',
    );
    expect([...host.querySelectorAll('option')].map((o) => o.textContent)).not.toContain(
      'Move to board…',
    );
    expect(buttonNamed(host, /^Block$/)).toBeUndefined();
    // The assign picker is gone too — the card can no longer take an agent.
    expect(buttonNamed(host, /Launch & assign/)).toBeUndefined();
    // Reading and maintaining it stays open.
    expect(buttonNamed(host, /^Log$/)).not.toBeUndefined();
    expect(buttonNamed(host, /Delete task/)).not.toBeUndefined();
  });

  it('keeps every control on a live card', async () => {
    const host = await mountArchived();
    expect(
      [...host.querySelectorAll('.task-detail-meta .fbadge')].map((b) => b.textContent?.trim()),
    ).not.toContain('archived');
    expect(buttonNamed(host, /^Unarchive$/)).toBeUndefined();
    expect([...host.querySelectorAll('option')].map((o) => o.textContent)).toContain('Move to…');
    expect(buttonNamed(host, /^Block$/)).not.toBeUndefined();
    expect(buttonNamed(host, /Launch & assign/)).not.toBeUndefined();
  });
});
