import { For } from 'solid-js';
import { FolderTree, Globe, Monitor, SquareTerminal } from 'lucide-solid';

import type { PaneKind } from '../api/types';
import type { SessionStore } from '../state/session';
import { displayPaneId, tabPanes } from '../state/session';

// Secondary tab row (mobile): one tab per pane of the active tab, so panes
// that would sit side-by-side in the grid can be switched one at a time.
// Selecting a tab sets the display pane (PaneGrid shows only that one).
export default function PaneTabs(props: { session: SessionStore }) {
  const state = props.session.state;
  const panes = () => tabPanes(state, state.activeTabId);

  return (
    <div class="pane-tabs">
      <For each={panes()}>
        {(p) => (
          <div
            class="pane-tab"
            classList={{ 'is-active': displayPaneId(state) === p.id }}
            onClick={() => props.session.setActivePane(p.id)}
          >
            <KindIcon kind={p.kind} />
            {p.title || p.id}
          </div>
        )}
      </For>
    </div>
  );
}

function KindIcon(props: { kind: PaneKind }) {
  switch (props.kind) {
    case 'terminal':
      return <SquareTerminal size={12} strokeWidth={1.5} />;
    case 'desktop':
      return <Monitor size={12} strokeWidth={1.5} />;
    case 'web':
      return <Globe size={12} strokeWidth={1.5} />;
    case 'files':
      return <FolderTree size={12} strokeWidth={1.5} />;
  }
}
