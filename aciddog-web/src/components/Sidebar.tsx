import { createSignal, For, Show } from 'solid-js';
import { Plus, X, RefreshCw, Sun, Moon, LogOut, Settings as SettingsIcon } from 'lucide-solid';

import type { SessionStore } from '../state/session';
import { useIsMobile } from '../state/mobile';
import InlineEdit from './InlineEdit';

// Left nav: the workspace list. On mobile it becomes an off-canvas drawer
// (open/onClose) and hosts the topbar actions in a footer.
export default function Sidebar(props: {
  session: SessionStore;
  open?: boolean;
  onClose?: () => void;
  dark?: () => boolean;
  onRefresh?: () => void;
  onToggleTheme?: () => void;
  onLogout?: () => void;
  onOpenSettings?: () => void;
}) {
  const state = props.session.state;
  const isMobile = useIsMobile();
  const [adding, setAdding] = createSignal(false);
  const [newName, setNewName] = createSignal('');
  const [newRoot, setNewRoot] = createSignal('');

  const submitAdd = () => {
    const name = newName().trim();
    const root = newRoot().trim();
    void props.session.addWorkspace({
      name: name || undefined,
      root: root || undefined,
    });
    setAdding(false);
    setNewName('');
    setNewRoot('');
  };

  const paneCount = (workspaceId: string) =>
    state.panes.filter((p) => p.workspace_id === workspaceId).length;

  const selectWorkspace = (workspaceId: string) => {
    props.session.selectWorkspace(workspaceId);
    props.onClose?.();
  };

  // The nav rows contain nested buttons, so they can't be <button>s themselves;
  // give the divs button semantics + keyboard activation instead.
  const keyActivate = (fn: () => void) => (e: KeyboardEvent) => {
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      fn();
    }
  };

  return (
    <nav class="fsidebar" classList={{ 'is-open': props.open }}>
      <div class="side-head">
        <span class="fsidebar-section">Workspaces</span>
        <button
          class="side-add"
          title="New workspace"
          aria-label="New workspace"
          onClick={() => setAdding((v) => !v)}
        >
          <Plus size={14} strokeWidth={1.5} />
        </button>
      </div>

      <Show when={adding()}>
        <form
          class="ws-add-form"
          onSubmit={(e) => {
            e.preventDefault();
            submitAdd();
          }}
        >
          <input
            class="ws-add-input"
            placeholder="Name (optional)"
            value={newName()}
            onInput={(e) => setNewName(e.currentTarget.value)}
            onKeyDown={(e) => e.key === 'Escape' && setAdding(false)}
          />
          <input
            class="ws-add-input"
            placeholder="Root directory (~)"
            value={newRoot()}
            onInput={(e) => setNewRoot(e.currentTarget.value)}
            onKeyDown={(e) => e.key === 'Escape' && setAdding(false)}
          />
          <button class="ws-add-submit" type="submit">
            Create
          </button>
        </form>
      </Show>

      <For each={state.workspaces}>
        {(w) => (
          <div
            class="side-item"
            classList={{ 'is-active': state.activeWorkspaceId === w.id }}
            role="button"
            tabIndex={0}
            onClick={() => selectWorkspace(w.id)}
            onKeyDown={keyActivate(() => selectWorkspace(w.id))}
          >
            <InlineEdit
              class="side-label"
              value={w.name}
              onRename={(name) => void props.session.renameWorkspace(w.id, name)}
            />
            <span class="side-count">{paneCount(w.id)}</span>
            <button
              class="side-x"
              title="Close workspace"
              aria-label="Close workspace"
              onClick={(e) => {
                e.stopPropagation();
                void props.session.removeWorkspace(w.id);
              }}
            >
              <X size={12} strokeWidth={1.5} />
            </button>
          </div>
        )}
      </For>

      {/* On mobile the topbar collapses, so its actions live here. */}
      <Show when={isMobile()}>
        <div class="fsidebar-footer">
          <button
            class="ftopbar-icon-btn"
            title="Settings"
            aria-label="Settings"
            onClick={() => {
              props.onOpenSettings?.();
              props.onClose?.();
            }}
          >
            <SettingsIcon size={16} strokeWidth={1.5} />
          </button>
          <button
            class="ftopbar-icon-btn"
            title="Refresh"
            aria-label="Refresh"
            onClick={() => props.onRefresh?.()}
          >
            <RefreshCw size={16} strokeWidth={1.5} />
          </button>
          <button
            class="ftopbar-icon-btn"
            title="Toggle theme"
            aria-label="Toggle theme"
            onClick={() => props.onToggleTheme?.()}
          >
            <Show when={props.dark?.()} fallback={<Sun size={16} strokeWidth={1.5} />}>
              <Moon size={16} strokeWidth={1.5} />
            </Show>
          </button>
          <button
            class="ftopbar-icon-btn"
            title="Sign out"
            aria-label="Sign out"
            onClick={() => props.onLogout?.()}
          >
            <LogOut size={16} strokeWidth={1.5} />
          </button>
        </div>
      </Show>
    </nav>
  );
}
