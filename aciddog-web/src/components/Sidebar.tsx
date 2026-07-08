import { For, Show } from 'solid-js';
import { Plus, X, RefreshCw, Sun, Moon, LogOut, Settings as SettingsIcon } from 'lucide-solid';

import { StatusDot } from '../forge/ui';
import type { SessionStore } from '../state/session';
import { useIsMobile } from '../state/mobile';
import { StatusBadge, statusTone } from './status';
import InlineEdit from './InlineEdit';

// Left nav: workspaces (primary) on top, agents below. On mobile it becomes an
// off-canvas drawer (open/onClose) and hosts the topbar actions in a footer.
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

  const wsLabel = (workspaceId: string) =>
    state.workspaces.find((w) => w.workspace_id === workspaceId)?.label ?? workspaceId;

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
          onClick={() => void props.session.addWorkspace()}
        >
          <Plus size={14} strokeWidth={1.5} />
        </button>
      </div>

      <For each={state.workspaces}>
        {(w) => (
          <div
            class="side-item"
            classList={{ 'is-active': state.activeWorkspaceId === w.workspace_id }}
            role="button"
            tabIndex={0}
            onClick={() => selectWorkspace(w.workspace_id)}
            onKeyDown={keyActivate(() => selectWorkspace(w.workspace_id))}
          >
            <StatusDot tone={statusTone(w.agent_status)} />
            <InlineEdit
              class="side-label"
              value={w.label}
              onRename={(label) => void props.session.renameWorkspace(w.workspace_id, label)}
            />
            <span class="side-count">{w.pane_count}</span>
            <button
              class="side-x"
              title="Close workspace"
              aria-label="Close workspace"
              onClick={(e) => {
                e.stopPropagation();
                void props.session.removeWorkspace(w.workspace_id);
              }}
            >
              <X size={12} strokeWidth={1.5} />
            </button>
          </div>
        )}
      </For>

      <div class="side-head side-head-agents">
        <span class="fsidebar-section">Agents</span>
      </div>

      <Show when={state.agents.length > 0} fallback={<div class="side-empty">No agents.</div>}>
        <For each={state.agents}>
          {(a) => (
            <div
              class="side-item"
              role="button"
              tabIndex={0}
              onClick={() => {
                props.session.jumpToAgent(a);
                props.onClose?.();
              }}
              onKeyDown={keyActivate(() => {
                props.session.jumpToAgent(a);
                props.onClose?.();
              })}
            >
              <StatusBadge status={a.agent_status} />
              <span class="side-label">{a.agent}</span>
              <span class="side-sub">{wsLabel(a.workspace_id)}</span>
            </div>
          )}
        </For>
      </Show>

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
