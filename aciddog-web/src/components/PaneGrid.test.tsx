import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { Pane } from '../api/types';
import type { SessionStore } from '../state/session';

// The pane bodies talk to the bridge (terminal WebSocket, chat polling); the
// header is what this file is about, so stub them out.
vi.mock('./Terminal', () => ({
  default: () => <div class="stub-terminal" />,
  fitTerminal: vi.fn(),
}));
vi.mock('./agent/AgentChat', () => ({ default: () => <div class="stub-agent-chat" /> }));

import PaneGrid from './PaneGrid';

let dispose: (() => void) | undefined;

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
});

const agentPane = (overrides: Partial<Pane> = {}): Pane => ({
  id: 'p1',
  workspace_id: 'ws-1',
  tab_id: 'tab-1',
  kind: 'terminal',
  title: 'aciddog-worker',
  agent: 'claude',
  agent_name: 'aciddog-worker',
  agent_session_pid: 4242,
  ...overrides,
});

function mount(pane: Pane) {
  const host = document.createElement('div');
  document.body.append(host);
  const session = {
    state: {
      tabs: [{ id: 'tab-1', workspace_id: 'ws-1', name: 'agents' }],
      panes: [pane],
      layouts: { 'tab-1': { type: 'leaf', pane_id: pane.id } },
      activeTabId: 'tab-1',
      activePaneId: pane.id,
      agentStates: {},
      agentViews: {},
    },
    setActivePane: vi.fn(),
    setAgentView: vi.fn(),
    renamePane: vi.fn(),
  } as unknown as SessionStore;
  dispose = render(() => <PaneGrid session={session} tabId="tab-1" />, host);
  return host;
}

const chips = (host: HTMLElement) =>
  [...host.querySelectorAll('.pane-frame-agent-meta')].map((el) => ({
    title: el.getAttribute('title'),
    text: el.textContent,
  }));

describe('PaneGrid agent pane header', () => {
  // The title used to be `harness · pid`; it is the definition name now, so
  // the pid has to stay reachable somewhere.
  it('shows the definition name as the title and the pid as a chip', () => {
    const host = mount(agentPane());
    expect(host.querySelector('.pane-frame-label')?.textContent).toBe('aciddog-worker');
    expect(chips(host)).toEqual([
      { title: 'harness', text: 'claude' },
      { title: 'aciddog-run session pid', text: '4242' },
    ]);
  });

  it('omits the pid chip until the session is known', () => {
    const host = mount(
      agentPane({ title: 'claude', agent_name: null, agent_session_pid: undefined }),
    );
    expect(chips(host)).toEqual([{ title: 'harness', text: 'claude' }]);
  });
});
