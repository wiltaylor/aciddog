import { createSignal, For, onCleanup, Show } from 'solid-js';
import { Portal } from 'solid-js/web';
import { Bot, FolderTree, Globe, Monitor, Plus, SquareTerminal, X } from 'lucide-solid';

import { pkgHarnesses } from '../api/client';
import type { HarnessStatus } from '../api/types';
import type { SessionStore } from '../state/session';
import { dropTarget, paneDrag } from '../state/paneDrag';
import InlineEdit from './InlineEdit';

// Tab bar across the top of the active workspace: the workspace's tabs, then a
// new-tab button and add-pane buttons (which split a pane into the active tab).
export default function TabStrip(props: { session: SessionStore }) {
  const state = props.session.state;
  const tabs = () => state.tabs.filter((t) => t.workspace_id === state.activeWorkspaceId);

  // Launch-agent dropdown: harness list fetched lazily on first open. The
  // menu renders through a Portal with fixed positioning — the tabstrip is a
  // short overflow-x:auto row that would clip an absolutely-positioned child.
  const [agentMenu, setAgentMenu] = createSignal(false);
  const [menuPos, setMenuPos] = createSignal({ top: 0, left: 0 });
  const [harnesses, setHarnesses] = createSignal<HarnessStatus[] | null>(null);
  const [harnessError, setHarnessError] = createSignal(false);
  const [loadingHarnesses, setLoadingHarnesses] = createSignal(false);
  let agentBtn: HTMLButtonElement | undefined;

  const loadHarnesses = () => {
    setLoadingHarnesses(true);
    setHarnessError(false);
    pkgHarnesses()
      .then((list) => setHarnesses(list.filter((h) => h.detected)))
      .catch(() => setHarnessError(true))
      .finally(() => setLoadingHarnesses(false));
  };

  const toggleAgentMenu = () => {
    const open = !agentMenu();
    if (open && agentBtn) {
      const r = agentBtn.getBoundingClientRect();
      setMenuPos({
        top: r.bottom + 4,
        left: Math.max(8, Math.min(r.left, window.innerWidth - 180)),
      });
    }
    setAgentMenu(open);
    if (open && harnesses() === null && !loadingHarnesses()) loadHarnesses();
  };

  const launchAgent = (harness: string) => {
    setAgentMenu(false);
    void props.session.addPane('terminal', { agent: harness });
  };

  const onDocClick = (e: MouseEvent) => {
    const t = e.target as HTMLElement;
    if (!t.closest('.agent-launch') && !t.closest('.agent-menu')) setAgentMenu(false);
  };
  const onDocKey = (e: KeyboardEvent) => {
    if (e.key === 'Escape') setAgentMenu(false);
  };
  document.addEventListener('click', onDocClick);
  document.addEventListener('keydown', onDocKey);
  onCleanup(() => {
    document.removeEventListener('click', onDocClick);
    document.removeEventListener('keydown', onDocKey);
  });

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
          <span class="agent-launch">
            <button
              ref={agentBtn}
              class="tab-add"
              title="Launch agent"
              aria-label="Launch agent"
              aria-expanded={agentMenu()}
              onClick={toggleAgentMenu}
            >
              <Bot size={14} strokeWidth={1.5} />
            </button>
            <Show when={agentMenu()}>
              <Portal>
                <div
                  class="agent-menu"
                  role="menu"
                  style={{ top: `${menuPos().top}px`, left: `${menuPos().left}px` }}
                >
                  <Show
                    when={!loadingHarnesses()}
                    fallback={<span class="agent-menu-note">Loading…</span>}
                  >
                    <Show
                      when={!harnessError()}
                      fallback={
                        <>
                          <span class="agent-menu-note">Could not load agents</span>
                          <button role="menuitem" onClick={loadHarnesses}>
                            Retry
                          </button>
                        </>
                      }
                    >
                      <Show
                        when={(harnesses() ?? []).length > 0}
                        fallback={<span class="agent-menu-note">No agents installed</span>}
                      >
                        <For each={harnesses() ?? []}>
                          {(h) => (
                            <button role="menuitem" onClick={() => launchAgent(h.harness)}>
                              <span>{h.harness}</span>
                              <Show when={h.version}>
                                <span class="agent-menu-version">{h.version}</span>
                              </Show>
                            </button>
                          )}
                        </For>
                      </Show>
                    </Show>
                  </Show>
                </div>
              </Portal>
            </Show>
          </span>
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
