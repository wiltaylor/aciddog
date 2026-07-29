import { For, Show } from 'solid-js';
import { FolderTree, Globe, Monitor, Plus, SquareTerminal, X } from 'lucide-solid';

import type { SessionStore } from '../state/session';
import { dropTarget, paneDrag } from '../state/paneDrag';
import InlineEdit from './InlineEdit';

// Tab bar across the top of the active workspace: the workspace's tabs, then a
// new-tab button and add-pane buttons (which split a pane into the active tab).
// Agents launch through workspace agent definitions, not from here.
export default function TabStrip(props: { session: SessionStore }) {
  const state = props.session.state;
  const tabs = () => state.tabs.filter((t) => t.workspace_id === state.activeWorkspaceId);

  // Drop-target feedback during a pane drag (hit testing lives in PaneGrid;
  // the data attrs below are its targets, these classes the highlights).
  const tabDropId = () => {
    const t = dropTarget();
    return t?.type === 'tab' ? t.tabId : null;
  };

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
            classList={{
              'is-active': state.activeTabId === t.id,
              'is-drop-target': tabDropId() === t.id,
              'is-drop-dim': paneDrag()?.fromTabId === t.id,
            }}
            data-drop-tab={t.id}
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
            classList={{ 'is-drop-target': dropTarget()?.type === 'new-tab' }}
            data-drop-new-tab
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
          {/* Ungated — unlike desktop/web, a files pane needs no bridge
              feature, it just browses the workspace root. */}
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
