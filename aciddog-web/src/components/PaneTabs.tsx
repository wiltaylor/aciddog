import { For } from 'solid-js';

import type { SessionStore } from '../state/session';
import { displayPaneId } from '../state/session';

// Secondary tab row (mobile): one tab per pane of the active herdr tab, so panes
// that would sit side-by-side in a TUI split can be switched one at a time.
// Selecting a tab sets the web display pane (PaneCanvas shows only that one).
export default function PaneTabs(props: { session: SessionStore }) {
  const state = props.session.state;
  const panes = () => state.layout?.panes ?? [];

  const paneLabel = (paneId: string) => {
    const p = state.panes.find((pp) => pp.pane_id === paneId);
    return p?.label ?? p?.agent ?? paneId.split(':').pop() ?? paneId;
  };

  return (
    <div class="pane-tabs">
      <For each={panes()}>
        {(p) => (
          <div
            class="pane-tab"
            classList={{ 'is-active': displayPaneId(state) === p.pane_id }}
            onClick={() => props.session.setActivePane(p.pane_id)}
          >
            {paneLabel(p.pane_id)}
          </div>
        )}
      </For>
    </div>
  );
}
