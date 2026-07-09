import { For, Show } from 'solid-js';
import { FolderTree, Globe, Monitor, Plus, SquareTerminal, X } from 'lucide-solid';

import type { SessionStore } from '../state/session';
import InlineEdit from './InlineEdit';

// Tab bar across the top of the active workspace: the workspace's tabs, then a
// new-tab button and add-pane buttons (which split a pane into the active tab).
export default function TabStrip(props: { session: SessionStore }) {
  const state = props.session.state;
  const tabs = () => state.tabs.filter((t) => t.workspace_id === state.activeWorkspaceId);

  // Tabs contain nested buttons, so they can't be <button>s themselves; give
  // the divs button semantics + keyboard activation instead.
  const keyActivate = (fn: () => void) => (e: KeyboardEvent) => {
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      fn();
    }
  };

  return (
    <div class="tabstrip">
      <For each={tabs()}>
        {(t) => (
          <div
            class="tab"
            classList={{ 'is-active': state.activeTabId === t.id }}
            role="button"
            tabIndex={0}
            onClick={() => props.session.selectTab(t.id)}
            onKeyDown={keyActivate(() => props.session.selectTab(t.id))}
          >
            <InlineEdit
              class="tab-label"
              value={t.name}
              onRename={(name) => void props.session.renameTab(t.id, name)}
            />
            <button
              class="tab-x"
              title="Close tab"
              aria-label="Close tab"
              onClick={(e) => {
                e.stopPropagation();
                void props.session.removeTab(t.id);
              }}
            >
              <X size={11} strokeWidth={1.5} />
            </button>
          </div>
        )}
      </For>

      <Show when={state.activeWorkspaceId}>
        <div class="tab-adds">
          <button
            class="tab-add"
            title="New tab"
            aria-label="New tab"
            onClick={() => void props.session.addTab()}
          >
            <Plus size={14} strokeWidth={1.5} />
          </button>
          <button
            class="tab-add"
            title="Add terminal pane"
            aria-label="Add terminal pane"
            onClick={() => void props.session.addPane('terminal')}
          >
            <SquareTerminal size={14} strokeWidth={1.5} />
          </button>
          <Show when={state.features.desktop}>
            <button
              class="tab-add"
              title="Add desktop pane"
              aria-label="Add desktop pane"
              onClick={() => void props.session.addPane('desktop')}
            >
              <Monitor size={14} strokeWidth={1.5} />
            </button>
          </Show>
          <Show when={state.features.preview}>
            <button
              class="tab-add"
              title="Add web pane"
              aria-label="Add web pane"
              onClick={() => void props.session.addPane('web')}
            >
              <Globe size={14} strokeWidth={1.5} />
            </button>
          </Show>
          <button
            class="tab-add"
            title="Add files pane"
            aria-label="Add files pane"
            onClick={() => void props.session.addPane('files')}
          >
            <FolderTree size={14} strokeWidth={1.5} />
          </button>
        </div>
      </Show>
    </div>
  );
}
