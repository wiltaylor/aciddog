import { For, Show } from 'solid-js';
import { Plus, X } from 'lucide-solid';

import type { SessionStore } from '../state/session';
import InlineEdit from './InlineEdit';

// Tab bar across the top of the active workspace.
export default function TabStrip(props: { session: SessionStore }) {
  const state = props.session.state;
  const tabs = () => state.tabs.filter((t) => t.workspace_id === state.activeWorkspaceId);

  return (
    <div class="tabstrip">
      <For each={tabs()}>
        {(t) => (
          <div
            class="tab"
            classList={{ 'is-active': state.activeTabId === t.tab_id }}
            onClick={() => props.session.selectTab(t.tab_id)}
          >
            <InlineEdit
              class="tab-label"
              value={t.label}
              onRename={(label) => void props.session.renameTab(t.tab_id, label)}
            />
            <button
              class="tab-x"
              title="Close tab"
              onClick={(e) => {
                e.stopPropagation();
                void props.session.removeTab(t.tab_id);
              }}
            >
              <X size={11} strokeWidth={1.5} />
            </button>
          </div>
        )}
      </For>
      <Show when={state.activeWorkspaceId}>
        <button class="tab-add" title="New tab" onClick={() => void props.session.addTab()}>
          <Plus size={14} strokeWidth={1.5} />
        </button>
      </Show>
    </div>
  );
}
