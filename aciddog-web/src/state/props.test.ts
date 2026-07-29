import { createMemo, createRoot, createSignal } from 'solid-js';
import { createStore } from 'solid-js/store';
import { describe, expect, it } from 'vitest';

import { createValueEffect } from './props';

// The exact chain the settings sections sit on: session store → a memo that
// finds the active workspace → a JSX prop getter (`workspaceId={w().id}`).
// createRoot flushes the initial effects before it returns, so every
// assertion below runs outside the root callback.
function workspaceChain() {
  return createRoot((dispose) => {
    const [state, setState] = createStore({
      workspaces: [{ id: 'ws-1', name: 'Main' }],
      activeWorkspaceId: 'ws-1',
    });
    const workspace = createMemo(() =>
      state.workspaces.find((w) => w.id === state.activeWorkspaceId),
    );
    const seen: (string | undefined)[] = [];
    createValueEffect(
      () => workspace()?.id,
      (id) => seen.push(id),
    );
    return { seen, setState, dispose };
  });
}

describe('createValueEffect', () => {
  it('runs once at mount and not again for an unchanged value', () => {
    const { seen, setState, dispose } = workspaceChain();
    expect(seen).toEqual(['ws-1']);

    // What doRefresh() does on every background state_changed event: same
    // contents, fresh objects — without reconcile the memo's identity changes.
    setState({ workspaces: [{ id: 'ws-1', name: 'Main' }] });
    expect(seen).toEqual(['ws-1']);

    dispose();
  });

  it('runs again when the value really changes', () => {
    const { seen, setState, dispose } = workspaceChain();

    setState({
      workspaces: [
        { id: 'ws-1', name: 'Main' },
        { id: 'ws-2', name: 'Other' },
      ],
      activeWorkspaceId: 'ws-2',
    });
    expect(seen).toEqual(['ws-1', 'ws-2']);

    dispose();
  });

  it('does not subscribe to what the callback reads', () => {
    const { runs, setOther, dispose } = createRoot((dispose) => {
      const [other, setOther] = createSignal('a');
      const runs = { count: 0 };
      createValueEffect(
        () => 'stable',
        () => {
          other();
          runs.count++;
        },
      );
      return { runs, setOther, dispose };
    });
    expect(runs.count).toBe(1);

    setOther('b');
    expect(runs.count).toBe(1);

    dispose();
  });
});
