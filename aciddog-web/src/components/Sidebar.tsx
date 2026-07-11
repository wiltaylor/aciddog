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
  GitBranch,
  SquareKanban,
} from 'lucide-solid';

import { gitCreds, repoAdd } from '../api/client';
import type { GitCredential } from '../api/types';
import type { SessionStore } from '../state/session';
import { taskman } from '../state/taskman';
import { useIsMobile } from '../state/mobile';
import InlineEdit from './InlineEdit';

type SidebarView = 'workspace' | 'consoles' | 'agents' | 'repo';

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
  activeView?: SidebarView;
  activeRepo?: string | null;
  onView?: (view: SidebarView, repo?: string) => void;
  tasksActive?: boolean;
  onOpenTasks?: () => void;
}) {
  const state = props.session.state;
  const isMobile = useIsMobile();
  const [adding, setAdding] = createSignal(false);
  const [newName, setNewName] = createSignal('');
  // Inline add-repo form (per the active workspace's subnav).
  const [addingRepo, setAddingRepo] = createSignal(false);
  const [repoUrl, setRepoUrl] = createSignal('');
  const [repoName, setRepoName] = createSignal('');
  const [repoCred, setRepoCred] = createSignal('');
  const [creds, setCreds] = createSignal<GitCredential[]>([]);
  const [cloning, setCloning] = createSignal(false);
  const [repoError, setRepoError] = createSignal('');

  const toggleAddRepo = () => {
    setAddingRepo((v) => !v);
    setRepoError('');
    if (addingRepo())
      void gitCreds()
        .then(setCreds)
        .catch(() => {});
  };

  const submitAddRepo = async (workspaceId: string) => {
    const url = repoUrl().trim();
    if (!url || cloning()) return;
    setCloning(true);
    setRepoError('');
    try {
      const r = await repoAdd(
        workspaceId,
        url,
        repoName().trim() || undefined,
        repoCred() || undefined,
      );
      setAddingRepo(false);
      setRepoUrl('');
      setRepoName('');
      setRepoCred('');
      props.onView?.('repo', r.repo.name);
    } catch (e) {
      setRepoError(e instanceof Error ? e.message : String(e));
    } finally {
      setCloning(false);
    }
  };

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

  // The nav rows contain nested buttons, so they can't be <button>s themselves;
  // give the divs button semantics + keyboard activation instead.
  const keyActivate = (fn: () => void) => (e: KeyboardEvent) => {
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault();
      fn();
    }
  };

  const openTasks = () => {
    props.onOpenTasks?.();
    props.onClose?.();
  };

  return (
    <nav class="fsidebar" classList={{ 'is-open': props.open }}>
      <div
        class="side-item side-tasks"
        classList={{ 'is-active': props.tasksActive }}
        role="button"
        tabIndex={0}
        onClick={() => openTasks()}
        onKeyDown={keyActivate(() => openTasks())}
      >
        <SquareKanban size={14} strokeWidth={1.5} />
        <span class="side-label">Tasks</span>
        <Show when={taskman.unreadUser() > 0}>
          <span class="side-unread">{taskman.unreadUser()}</span>
        </Show>
      </div>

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
              onClick={() => {
                selectWorkspace(w.id);
                props.onView?.('workspace');
              }}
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
                  if (
                    window.confirm(
                      `Delete ${w.name} and every file in ${w.root}? This cannot be undone.`,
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
                <button
                  classList={{ 'is-active': props.activeView === 'consoles' }}
                  onClick={() => props.onView?.('consoles')}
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
                  onClick={() => props.onView?.('agents')}
                >
                  <Bot size={13} strokeWidth={1.5} />
                  <span>Agents</span>
                  <span class="side-count">
                    {state.panes.filter((p) => p.workspace_id === w.id && p.agent).length}
                  </span>
                </button>
                <For each={w.repos}>
                  {(r) => (
                    <button
                      classList={{
                        'is-active': props.activeView === 'repo' && props.activeRepo === r.name,
                      }}
                      title={r.url}
                      onClick={() => props.onView?.('repo', r.name)}
                    >
                      <GitBranch size={13} strokeWidth={1.5} />
                      <span>{r.name}</span>
                    </button>
                  )}
                </For>
                <button class="subnav-add-repo" onClick={toggleAddRepo}>
                  <Plus size={13} strokeWidth={1.5} />
                  <span>Add repo</span>
                </button>
                <Show when={addingRepo()}>
                  <form
                    class="repo-add-form"
                    onSubmit={(e) => {
                      e.preventDefault();
                      void submitAddRepo(w.id);
                    }}
                  >
                    <input
                      class="ws-add-input"
                      placeholder="Git URL (https or ssh)"
                      value={repoUrl()}
                      disabled={cloning()}
                      onInput={(e) => setRepoUrl(e.currentTarget.value)}
                      onKeyDown={(e) => e.key === 'Escape' && setAddingRepo(false)}
                    />
                    <input
                      class="ws-add-input"
                      placeholder="Name (optional)"
                      value={repoName()}
                      disabled={cloning()}
                      onInput={(e) => setRepoName(e.currentTarget.value)}
                    />
                    <select
                      class="ws-add-input"
                      value={repoCred()}
                      disabled={cloning()}
                      onInput={(e) => setRepoCred(e.currentTarget.value)}
                    >
                      <option value="">Ambient auth (ssh-agent / helpers)</option>
                      <For each={creds()}>{(c) => <option value={c.name}>{c.name}</option>}</For>
                    </select>
                    <Show when={repoError()}>
                      <span class="repo-add-error">{repoError()}</span>
                    </Show>
                    <button class="ws-add-submit" type="submit" disabled={cloning()}>
                      {cloning() ? 'Cloning…' : 'Clone'}
                    </button>
                  </form>
                </Show>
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
