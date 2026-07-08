import { For, Show } from 'solid-js';
import { Plus, X, Monitor, Globe, FolderTree } from 'lucide-solid';

import type { SessionStore } from '../state/session';
import InlineEdit from './InlineEdit';

// Tab bar across the top of the active workspace: herdr tabs, then client-side
// desktop/web tabs, then buttons to add each.
export default function TabStrip(props: { session: SessionStore }) {
  const state = props.session.state;
  const tabs = () => state.tabs.filter((t) => t.workspace_id === state.activeWorkspaceId);
  const extras = () =>
    state.activeWorkspaceId ? (state.extraTabs[state.activeWorkspaceId] ?? []) : [];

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
            classList={{ 'is-active': !state.activeExtraTabId && state.activeTabId === t.tab_id }}
            role="button"
            tabIndex={0}
            onClick={() => props.session.selectTab(t.tab_id)}
            onKeyDown={keyActivate(() => props.session.selectTab(t.tab_id))}
          >
            <InlineEdit
              class="tab-label"
              value={t.label}
              onRename={(label) => void props.session.renameTab(t.tab_id, label)}
            />
            <button
              class="tab-x"
              title="Close tab"
              aria-label="Close tab"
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

      <For each={extras()}>
        {(t) => (
          <div
            class="tab tab-extra"
            classList={{ 'is-active': state.activeExtraTabId === t.id }}
            role="button"
            tabIndex={0}
            onClick={() => props.session.selectExtraTab(t.id)}
            onKeyDown={keyActivate(() => props.session.selectExtraTab(t.id))}
          >
            {t.kind === 'desktop' ? (
              <Monitor size={13} strokeWidth={1.5} />
            ) : t.kind === 'files' ? (
              <FolderTree size={13} strokeWidth={1.5} />
            ) : (
              <Globe size={13} strokeWidth={1.5} />
            )}
            <InlineEdit
              class="tab-label"
              value={t.title}
              onRename={(title) => props.session.renameExtraTab(t.id, title)}
            />
            <button
              class="tab-x"
              title="Close"
              aria-label="Close tab"
              onClick={(e) => {
                e.stopPropagation();
                props.session.closeExtraTab(t.id);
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
          <Show when={state.features.desktop}>
            <button
              class="tab-add"
              title="New desktop tab"
              aria-label="New desktop tab"
              onClick={() => props.session.openExtraTab('desktop')}
            >
              <Monitor size={14} strokeWidth={1.5} />
            </button>
          </Show>
          <Show when={state.features.preview}>
            <button
              class="tab-add"
              title="New web page tab"
              aria-label="New web page tab"
              onClick={() => props.session.openExtraTab('web')}
            >
              <Globe size={14} strokeWidth={1.5} />
            </button>
          </Show>
          <button
            class="tab-add"
            title="New files tab"
            aria-label="New files tab"
            onClick={() => props.session.openExtraTab('files')}
          >
            <FolderTree size={14} strokeWidth={1.5} />
          </button>
        </div>
      </Show>
    </div>
  );
}
