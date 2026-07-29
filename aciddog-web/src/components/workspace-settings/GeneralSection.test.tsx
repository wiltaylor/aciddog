// t-3762c78a9996: a background /api/state refresh must not clobber the rename
// input while the user is typing in it — but a name changed on the server (or
// a workspace switch) still has to land.
import { createMemo, Show } from 'solid-js';
import { createStore } from 'solid-js/store';
import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { SessionStore } from '../../state/session';
import GeneralSection from './GeneralSection';

let dispose: (() => void) | undefined;

function mount() {
  const host = document.createElement('div');
  document.body.append(host);
  const [state, setState] = createStore({
    workspaces: [
      { id: 'ws-1', name: 'Main' },
      { id: 'ws-2', name: 'Other' },
    ],
    activeWorkspaceId: 'ws-1',
  });
  const renameWorkspace = vi.fn().mockResolvedValue(undefined);
  const session = { renameWorkspace } as unknown as SessionStore;
  dispose = render(() => {
    const workspace = createMemo(() =>
      state.workspaces.find((w) => w.id === state.activeWorkspaceId),
    );
    return (
      <Show when={workspace()}>
        {(w) => <GeneralSection session={session} workspaceId={w().id} name={w().name} />}
      </Show>
    );
  }, host);
  return {
    host,
    renameWorkspace,
    backgroundRefresh: () =>
      setState({
        workspaces: [
          { id: 'ws-1', name: 'Main' },
          { id: 'ws-2', name: 'Other' },
        ],
      }),
    renameOnServer: () => setState('workspaces', 0, 'name', 'Renamed elsewhere'),
    switchWorkspace: () => setState('activeWorkspaceId', 'ws-2'),
  };
}

const input = (host: HTMLElement) => host.querySelector<HTMLInputElement>('input')!;

function type(host: HTMLElement, value: string) {
  const field = input(host);
  field.value = value;
  field.dispatchEvent(new InputEvent('input', { bubbles: true }));
}

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
  vi.clearAllMocks();
});

describe('GeneralSection', () => {
  it('does not overwrite a half-typed name on a background state refresh', () => {
    const { host, backgroundRefresh } = mount();
    expect(input(host).value).toBe('Main');

    type(host, 'Main workspa');
    backgroundRefresh();

    expect(input(host).value).toBe('Main workspa');
  });

  it('adopts a name that really changed, and follows a workspace switch', () => {
    const { host, renameOnServer, switchWorkspace } = mount();

    type(host, 'half typed');
    renameOnServer();
    expect(input(host).value).toBe('Renamed elsewhere');

    switchWorkspace();
    expect(input(host).value).toBe('Other');
  });

  it('renames through the session store', () => {
    const { host, renameWorkspace } = mount();

    type(host, ' Renamed ');
    [...host.querySelectorAll<HTMLButtonElement>('button')]
      .find((element) => element.textContent?.includes('Rename'))!
      .click();

    expect(renameWorkspace).toHaveBeenCalledWith('ws-1', 'Renamed');
  });
});
