import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { SessionStore } from '../state/session';
import TabStrip from './TabStrip';

let dispose: (() => void) | undefined;

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
});

function mount(features = { desktop: false, preview: false }) {
  const host = document.createElement('div');
  document.body.append(host);
  const addPane = vi.fn().mockResolvedValue(undefined);
  const session = {
    state: { tabs: [], activeWorkspaceId: 'ws-1', activeTabId: null, features },
    addPane,
  } as unknown as SessionStore;
  dispose = render(() => <TabStrip session={session} />, host);
  return { host, addPane };
}

const addButton = (host: HTMLElement, label: string) =>
  host.querySelector<HTMLButtonElement>(`.tab-adds button[aria-label="${label}"]`);

describe('TabStrip add-pane row', () => {
  // Regression: Files was only reachable from PaneGrid's empty-tab prompt, so
  // a tab that already had a pane could not add one.
  it('offers a files pane', () => {
    const { host, addPane } = mount();
    const button = addButton(host, 'Add files pane');
    expect(button).toBeTruthy();
    button!.click();
    expect(addPane).toHaveBeenCalledWith('files');
  });

  it('offers files even though desktop and web are feature-gated off', () => {
    const { host } = mount({ desktop: false, preview: false });
    expect(addButton(host, 'Add desktop pane')).toBeNull();
    expect(addButton(host, 'Add web pane')).toBeNull();
    expect(addButton(host, 'Add files pane')).toBeTruthy();
  });
});
