import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

vi.mock('../../api/client', () => ({
  workspaceAgents: vi.fn(),
  taskChatCreate: vi.fn(),
  taskChatClose: vi.fn(),
  taskChatPost: vi.fn(),
}));

vi.mock('../../state/taskman', () => ({
  taskman: {
    state: { workspace: 'ws-1' },
    mutate: <T,>(fn: () => Promise<T>) => fn(),
  },
}));

import { taskChatCreate, workspaceAgents } from '../../api/client';
import type { AgentDef } from '../../api/types';
import { NewChatForm } from './WorkspaceChats';

const def = (name: string, over: Partial<AgentDef> = {}): AgentDef => ({
  name,
  harness: 'claude',
  vaults: [],
  pinned: false,
  mailbox: true,
  ...over,
});

let dispose: (() => void) | undefined;

beforeEach(() => {
  vi.mocked(taskChatCreate).mockReset();
  vi.mocked(workspaceAgents).mockReset();
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
});

const flush = () => new Promise((resolve) => setTimeout(resolve, 20));

const mount = async (defs: AgentDef[], onDone = vi.fn()) => {
  vi.mocked(workspaceAgents).mockResolvedValue({ defs, scripts: [], sessions: [] });
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(() => <NewChatForm onDone={onDone} />, host);
  await flush();
  return host;
};

const rows = (host: HTMLElement) => [...host.querySelectorAll('.chat-new-agent')];
const rowFor = (host: HTMLElement, name: string) =>
  rows(host).find((row) => row.textContent?.includes(name)) as HTMLElement;
const buttonWith = (root: HTMLElement, text: string) =>
  [...root.querySelectorAll('button')].find((b) => b.textContent?.includes(text));

describe('NewChatForm participant picker', () => {
  // Regression: the picker used to filter on `mailbox`, so mailbox-less defs
  // vanished silently and it looked like only pinned agents could join.
  // Chat no longer touches the mailbox, so every definition is eligible.
  it('lists every definition, mailbox or not, pinned or not', async () => {
    const host = await mount([
      def('organizer', { pinned: true }),
      def('jack'),
      def('jill', { mailbox: false }),
    ]);
    expect(rows(host)).toHaveLength(3);
    for (const name of ['organizer', 'jack', 'jill']) {
      expect(rowFor(host, name).querySelector('input')!.disabled).toBe(false);
    }
  });

  it('creates a chat with a mailbox-less non-pinned participant', async () => {
    const onDone = vi.fn();
    const host = await mount([def('jill', { mailbox: false })], onDone);
    vi.mocked(taskChatCreate).mockResolvedValue({
      chat: {
        id: 'ch-1',
        workspace: 'ws-1',
        title: 'standup',
        participants: ['jill'],
        status: 'open',
        created_at: '2026-01-01T00:00:00Z',
      },
    });

    const title = host.querySelector('input.finput') as HTMLInputElement;
    title.value = 'standup';
    title.dispatchEvent(new Event('input', { bubbles: true }));
    rowFor(host, 'jill').querySelector('input')!.click();
    await flush();

    buttonWith(host, 'Create')!.click();
    await flush();

    // Participants go over the wire as definition names.
    expect(taskChatCreate).toHaveBeenCalledWith('ws-1', 'standup', ['jill']);
    expect(onDone).toHaveBeenCalledWith('ch-1');
  });

  it('requires a title and at least one participant', async () => {
    const host = await mount([def('jack')]);
    expect(buttonWith(host, 'Create')!.disabled).toBe(true);

    const title = host.querySelector('input.finput') as HTMLInputElement;
    title.value = 'standup';
    title.dispatchEvent(new Event('input', { bubbles: true }));
    await flush();
    expect(buttonWith(host, 'Create')!.disabled).toBe(true);

    rowFor(host, 'jack').querySelector('input')!.click();
    await flush();
    expect(buttonWith(host, 'Create')!.disabled).toBe(false);
  });

  it('drops a pick whose definition disappears', async () => {
    const host = await mount([def('jack'), def('jill')]);
    rowFor(host, 'jill').querySelector('input')!.click();
    await flush();
    expect(rowFor(host, 'jill').querySelector('input')!.checked).toBe(true);

    // jill is deleted in settings; the form reloads without her.
    vi.mocked(workspaceAgents).mockResolvedValue({
      defs: [def('jack')],
      scripts: [],
      sessions: [],
    });
    dispose?.();
    const next = await mount([def('jack')]);
    expect(rows(next)).toHaveLength(1);
    expect(buttonWith(next, 'Create')!.disabled).toBe(true);
  });
});
