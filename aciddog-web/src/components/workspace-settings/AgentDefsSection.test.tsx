// Regression test for "Bug: While editing screens close" (t-3762c78a9996).
//
// The settings sections take `workspaceId={w().id}` where `w()` is a memo over
// the session store. A background `state_changed` event refetches /api/state,
// and before the fix that replaced state.workspaces with fresh objects, so the
// memo changed identity even though the workspace id never did. Every effect
// that read props.workspaceId re-ran — and those effects call setEditor(null),
// wiping the open form and any unsaved edits.
import { createMemo, Show } from 'solid-js';
import { createStore } from 'solid-js/store';
import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({
  deleteAgentDef: vi.fn(),
  health: vi.fn(),
  memoryVaults: vi.fn(),
  pkgDiscoverTools: vi.fn(),
  pkgHarnesses: vi.fn(),
  saveAgentDef: vi.fn(),
  submanAccounts: vi.fn(),
  workspaceAgents: vi.fn(),
  remoteControlCall: vi.fn(),
}));
vi.mock('../../api/client', () => api);

import AgentDefsSection from './AgentDefsSection';

let dispose: (() => void) | undefined;

// Same shape as WorkspaceSettings.tsx: a memo over the store, a non-keyed
// <Show>, and the id handed down as a prop getter.
function mount() {
  const host = document.createElement('div');
  document.body.append(host);
  const [state, setState] = createStore({
    workspaces: [{ id: 'ws-1' }, { id: 'ws-2' }],
    activeWorkspaceId: 'ws-1',
  });
  const notify = vi.fn();
  dispose = render(() => {
    const workspace = createMemo(() =>
      state.workspaces.find((w) => w.id === state.activeWorkspaceId),
    );
    return (
      <Show when={workspace()}>
        {(w) => <AgentDefsSection workspaceId={w().id} notify={notify} />}
      </Show>
    );
  }, host);
  return {
    host,
    notify,
    // What doRefresh() does on every state_changed event, without reconcile.
    backgroundRefresh: () => setState({ workspaces: [{ id: 'ws-1' }, { id: 'ws-2' }] }),
    switchWorkspace: () => setState('activeWorkspaceId', 'ws-2'),
  };
}

function button(host: HTMLElement, label: string) {
  return [...host.querySelectorAll<HTMLButtonElement>('button')].find((element) =>
    element.textContent?.includes(label),
  )!;
}

function type(input: HTMLInputElement, value: string) {
  input.value = value;
  input.dispatchEvent(new InputEvent('input', { bubbles: true }));
}

const editorName = (host: HTMLElement) =>
  host.querySelector<HTMLInputElement>('form.agent-def-editor input');

beforeEach(() => {
  api.workspaceAgents.mockResolvedValue({ defs: [], scripts: [], sessions: [] });
  api.health.mockResolvedValue({ apiGrantsEnforced: true });
  api.memoryVaults.mockResolvedValue([]);
  api.pkgHarnesses.mockResolvedValue([]);
  api.submanAccounts.mockResolvedValue([]);
  api.remoteControlCall.mockResolvedValue({ machines: [] });
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
  vi.clearAllMocks();
});

describe('AgentDefsSection', () => {
  it('keeps the open editor and its edits when a background state refresh lands', async () => {
    const { host, backgroundRefresh } = mount();
    await vi.waitFor(() => expect(api.workspaceAgents).toHaveBeenCalledWith('ws-1'));

    button(host, 'New agent').click();
    type(editorName(host)!, 'my-agent');
    expect(editorName(host)!.value).toBe('my-agent');

    // A pane opens / an agent changes state / a task moves elsewhere in the
    // app. Nothing about this workspace's agent definitions changed.
    backgroundRefresh();

    expect(editorName(host)).not.toBeNull();
    expect(editorName(host)!.value).toBe('my-agent');
    expect(api.workspaceAgents).toHaveBeenCalledTimes(1);
  });

  it('still closes the editor and reloads when the workspace really changes', async () => {
    const { host, switchWorkspace } = mount();
    await vi.waitFor(() => expect(api.workspaceAgents).toHaveBeenCalledWith('ws-1'));

    button(host, 'New agent').click();
    expect(editorName(host)).not.toBeNull();

    switchWorkspace();

    expect(host.querySelector('form.agent-def-editor')).toBeNull();
    await vi.waitFor(() => expect(api.workspaceAgents).toHaveBeenCalledWith('ws-2'));
  });
});
