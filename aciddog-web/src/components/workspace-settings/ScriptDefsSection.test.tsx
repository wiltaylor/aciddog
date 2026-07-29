// Same defect as AgentDefsSection (t-3762c78a9996): a background /api/state
// refresh must not tear down the open script editor.
import { createMemo, Show } from 'solid-js';
import { createStore } from 'solid-js/store';
import { render } from 'solid-js/web';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const api = vi.hoisted(() => ({
  deleteScriptDef: vi.fn(),
  saveScriptDef: vi.fn(),
  workspaceAgents: vi.fn(),
}));
vi.mock('../../api/client', () => api);

import ScriptDefsSection from './ScriptDefsSection';

let dispose: (() => void) | undefined;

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
        {(w) => <ScriptDefsSection workspaceId={w().id} notify={notify} />}
      </Show>
    );
  }, host);
  return {
    host,
    backgroundRefresh: () => setState({ workspaces: [{ id: 'ws-1' }, { id: 'ws-2' }] }),
    switchWorkspace: () => setState('activeWorkspaceId', 'ws-2'),
  };
}

function button(host: HTMLElement, label: string) {
  return [...host.querySelectorAll<HTMLButtonElement>('button')].find((element) =>
    element.textContent?.includes(label),
  )!;
}

const editorName = (host: HTMLElement) =>
  host.querySelector<HTMLInputElement>('form.script-def-editor input');

beforeEach(() => {
  api.workspaceAgents.mockResolvedValue({ defs: [], scripts: [], sessions: [] });
});

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
  vi.clearAllMocks();
});

describe('ScriptDefsSection', () => {
  it('keeps the open editor and its edits when a background state refresh lands', async () => {
    const { host, backgroundRefresh } = mount();
    await vi.waitFor(() => expect(api.workspaceAgents).toHaveBeenCalledWith('ws-1'));

    button(host, 'New script').click();
    const name = editorName(host)!;
    name.value = 'lint';
    name.dispatchEvent(new InputEvent('input', { bubbles: true }));

    backgroundRefresh();

    expect(editorName(host)).not.toBeNull();
    expect(editorName(host)!.value).toBe('lint');
    expect(api.workspaceAgents).toHaveBeenCalledTimes(1);
  });

  it('still closes the editor and reloads when the workspace really changes', async () => {
    const { host, switchWorkspace } = mount();
    await vi.waitFor(() => expect(api.workspaceAgents).toHaveBeenCalledWith('ws-1'));

    button(host, 'New script').click();
    expect(editorName(host)).not.toBeNull();

    switchWorkspace();

    expect(host.querySelector('form.script-def-editor')).toBeNull();
    await vi.waitFor(() => expect(api.workspaceAgents).toHaveBeenCalledWith('ws-2'));
  });
});
