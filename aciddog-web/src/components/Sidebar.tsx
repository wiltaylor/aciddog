import { createSignal, For, Show } from 'solid-js';
import {
  Plus,
  X,
  RefreshCw,
  Sun,
  Moon,
  LogOut,
  Settings as SettingsIcon,
  PanelsTopLeft,
  Bot,
  Crown,
  GitBranch,
  SquareKanban,
  Inbox,
  MessagesSquare,
  FlaskConical,
  FolderTree,
  LayoutDashboard,
} from 'lucide-solid';

import type { SessionStore } from '../state/session';
import { taskman } from '../state/taskman';
import { testsStore } from '../state/tests';
import { useIsMobile } from '../state/mobile';
import InlineEdit from './InlineEdit';

// The active workspace's sub-pages. 'workspace' is the tabbed pane grid;
// everything else is a full-body index view (App.tsx switches on this).
export type WorkspaceView =
  | 'workspace'
  | 'consoles'
  | 'agents'
  | 'tests'
  | 'files'
  | 'repo'
  | 'board'
  | 'mail'
  | 'chats'
  | 'chatlogs'
  | 'settings';

// Left nav: the container-global Dashboard entry, then the workspace list. On
// mobile it becomes an off-canvas drawer (open/onClose) and hosts the topbar
// actions in a footer.
export default function Sidebar(props: {
  session: SessionStore;
  open?: boolean;
  onClose?: () => void;
  dark?: () => boolean;
  onRefresh?: () => void;
  onToggleTheme?: () => void;
  onLogout?: () => void;
  onOpenSettings?: () => void;
  activeView?: WorkspaceView;
  activeRepo?: string | null;
  onView?: (view: WorkspaceView, repo?: string) => void;
  onLeader?: (workspaceId: string, name: string) => void;
  // App-level scope: true while the container-global dashboard is showing.
  dashboardActive?: boolean;
  onDashboard?: () => void;
}) {
  const state = props.session.state;
  const isMobile = useIsMobile();
  const [adding, setAdding] = createSignal(false);
  const [newName, setNewName] = createSignal('');

  const submitAdd = () => {
    const name = newName().trim();
    void props.session.addWorkspace({
      name: name || undefined,
    });
    setAdding(false);
    setNewName('');
  };

  const paneCount = (workspaceId: string) =>
    state.panes.filter((p) => p.workspace_id === workspaceId).length;

  const selectWorkspace = (workspaceId: string) => {
    props.session.selectWorkspace(workspaceId);
    props.onClose?.();
  };

  // Activating a workspace row. This must go through onView as well as the
  // selection: onView reaches App's selectView(), which is what leaves the
  // app-global dashboard scope. Click and keyboard both call it — a row that
  // only swapped the selection would silently change the active workspace
  // under a screen that never changes.
  const openWorkspace = (workspaceId: string) => {
    selectWorkspace(workspaceId);
    props.onView?.('workspace');
  };

  // Navigate to a sub-page of the active workspace (and close the drawer —
  // on mobile the subnav is the primary navigation).
  const goView = (view: WorkspaceView, repo?: string) => {
    props.onView?.(view, repo);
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
      {/* App-global, above the workspace list: it does not change the active
          workspace, so the subnav and the taskman/tests stores keep working. */}
      <button
        class="side-dashboard"
        classList={{ 'is-active': props.dashboardActive }}
        onClick={() => {
          props.onDashboard?.();
          props.onClose?.();
        }}
      >
        <LayoutDashboard size={14} strokeWidth={1.5} />
        <span>Dashboard</span>
      </button>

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
          <button class="ws-add-submit" type="submit">
            Create
          </button>
        </form>
      </Show>

      <For each={state.workspaces}>
        {(w) => (
          <>
            <div
              class="side-item"
              classList={{ 'is-active': state.activeWorkspaceId === w.id }}
              role="button"
              tabIndex={0}
              onClick={() => openWorkspace(w.id)}
              onKeyDown={keyActivate(() => openWorkspace(w.id))}
            >
              <InlineEdit
                class="side-label"
                value={w.name}
                onRename={(name) => void props.session.renameWorkspace(w.id, name)}
              />
              <span class="side-count">{paneCount(w.id)}</span>
              <button
                class="side-x side-gear"
                title="Workspace settings"
                aria-label="Workspace settings"
                onClick={(e) => {
                  e.stopPropagation();
                  props.session.selectWorkspace(w.id);
                  goView('settings');
                }}
              >
                <SettingsIcon size={12} strokeWidth={1.5} />
              </button>
              <button
                class="side-x"
                title="Close workspace"
                aria-label="Close workspace"
                onClick={(e) => {
                  e.stopPropagation();
                  if (
                    window.confirm(
                      `Delete ${w.name} and every file in ${w.root}? ` +
                        `Its task board is deleted too. This cannot be undone.`,
                    )
                  ) {
                    void props.session.removeWorkspace(w.id);
                  }
                }}
              >
                <X size={12} strokeWidth={1.5} />
              </button>
            </div>
            <Show when={state.activeWorkspaceId === w.id}>
              <div class="workspace-subnav">
                {/* Leader agents: one entry each, opening their instance. */}
                <For each={w.leaders}>
                  {(name) => (
                    <button
                      onClick={() => {
                        props.onLeader?.(w.id, name);
                        props.onClose?.();
                      }}
                    >
                      <Crown size={13} strokeWidth={1.5} />
                      <span>{name}</span>
                    </button>
                  )}
                </For>
                <button
                  classList={{ 'is-active': props.activeView === 'board' }}
                  onClick={() => goView('board')}
                >
                  <SquareKanban size={13} strokeWidth={1.5} />
                  <span>Board</span>
                </button>
                {/* One sub-item per board once the workspace has extra flows. */}
                <Show when={taskman.state.boards.length > 1}>
                  <For each={taskman.state.boards}>
                    {(b) => (
                      <button
                        class="subnav-child"
                        classList={{
                          'is-active':
                            props.activeView === 'board' && taskman.activeBoardId() === b.id,
                        }}
                        onClick={() => {
                          taskman.setBoard(b.id);
                          goView('board');
                        }}
                      >
                        <span>{b.name}</span>
                      </button>
                    )}
                  </For>
                </Show>
                <button
                  classList={{ 'is-active': props.activeView === 'mail' }}
                  onClick={() => goView('mail')}
                >
                  <Inbox size={13} strokeWidth={1.5} />
                  <span>Mail</span>
                  <Show when={taskman.unreadForWorkspace(w.id) > 0}>
                    <span class="side-unread">{taskman.unreadForWorkspace(w.id)}</span>
                  </Show>
                </button>
                <button
                  classList={{ 'is-active': props.activeView === 'chats' }}
                  onClick={() => goView('chats')}
                >
                  <MessagesSquare size={13} strokeWidth={1.5} />
                  <span>Chats</span>
                  <Show when={taskman.state.chats.some((c) => c.status === 'open')}>
                    <span class="side-count">
                      {taskman.state.chats.filter((c) => c.status === 'open').length}
                    </span>
                  </Show>
                </button>
                <button
                  classList={{ 'is-active': props.activeView === 'consoles' }}
                  onClick={() => goView('consoles')}
                >
                  <PanelsTopLeft size={13} strokeWidth={1.5} />
                  <span>Consoles</span>
                  <span class="side-count">
                    {
                      state.panes.filter((p) => p.workspace_id === w.id && p.kind !== 'files')
                        .length
                    }
                  </span>
                </button>
                <button
                  classList={{ 'is-active': props.activeView === 'agents' }}
                  onClick={() => goView('agents')}
                >
                  <Bot size={13} strokeWidth={1.5} />
                  <span>Agents</span>
                  <span class="side-count">
                    {state.panes.filter((p) => p.workspace_id === w.id && p.agent).length}
                  </span>
                </button>
                <Show when={w.tests.length > 0}>
                  <button
                    classList={{ 'is-active': props.activeView === 'tests' }}
                    onClick={() => goView('tests')}
                  >
                    <FlaskConical size={13} strokeWidth={1.5} />
                    <span>Tests</span>
                    <Show when={testsStore.state.runs.some((r) => r.status === 'running')}>
                      <span class="side-count">
                        {testsStore.state.runs.filter((r) => r.status === 'running').length}
                      </span>
                    </Show>
                  </button>
                </Show>
                {/* The workspace root itself, then the repos checked out
                    inside it. */}
                <button
                  classList={{ 'is-active': props.activeView === 'files' }}
                  title={w.root}
                  onClick={() => goView('files')}
                >
                  <FolderTree size={13} strokeWidth={1.5} />
                  <span>Files</span>
                </button>
                <For each={w.repos}>
                  {(r) => (
                    <button
                      classList={{
                        'is-active': props.activeView === 'repo' && props.activeRepo === r.name,
                      }}
                      title={r.url}
                      onClick={() => goView('repo', r.name)}
                    >
                      <GitBranch size={13} strokeWidth={1.5} />
                      <span>{r.name}</span>
                    </button>
                  )}
                </For>
              </div>
            </Show>
          </>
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
