import { createSignal, onCleanup, Show } from 'solid-js';
import {
  ArrowLeft,
  Blocks,
  Brain,
  GitBranch,
  KeyRound,
  Lock,
  SquareKanban,
  Wrench,
} from 'lucide-solid';

import { Toast } from '@forge/ui';
import type { createSessionStore } from '../state/session';
import HarnessesPanel from './pkg/HarnessesPanel';
import ReposPanel from './pkg/ReposPanel';
import PackagesPanel from './pkg/PackagesPanel';
import SubscriptionsPanel from './subman/SubscriptionsPanel';
import GitCredentialsPanel from './gitcred/GitCredentialsPanel';
import TaskDefaultsPanel from './taskman/TaskDefaultsPanel';
import MemoryVaultsPanel from './memory/MemoryVaultsPanel';

type Session = ReturnType<typeof createSessionStore>;

export type SettingsPage =
  'packages' | 'harnesses' | 'repos' | 'subscriptions' | 'gitcreds' | 'taskdefaults' | 'memory';

// Full-screen Settings: left nav, content on the right. Backed by aciddog-pkg
// and aciddog-subman through the bridge's /api/pkg/* and /api/subman/* routes.
// Container-global — not tied to a workspace (the Packages panel picks its
// own workspace for deploy scope).
export default function Settings(props: {
  session: Session;
  onClose: () => void;
  initialPage?: SettingsPage;
}) {
  const [page, setPage] = createSignal<SettingsPage>(props.initialPage ?? 'packages');
  const [toast, setToast] = createSignal<{ tone: 'success' | 'danger'; text: string } | null>(null);

  let toastTimer: number | undefined;
  const notify = (tone: 'success' | 'danger', text: string) => {
    setToast({ tone, text });
    if (toastTimer != null) clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => setToast(null), 3500);
  };
  onCleanup(() => toastTimer != null && clearTimeout(toastTimer));

  return (
    <div class="settings-view">
      <div class="settings-topbar">
        <button
          class="ftopbar-icon-btn"
          title="Back to dashboard"
          aria-label="Back to dashboard"
          onClick={() => props.onClose()}
        >
          <ArrowLeft size={16} strokeWidth={1.5} />
        </button>
        <h1>Settings</h1>
      </div>

      {/* The Packages page hosts the authoring tree+editor: give it the full
          viewport width instead of the readable-column cap. */}
      <div class="settings-layout" classList={{ 'is-wide': page() === 'packages' }}>
        <nav class="settings-nav">
          <div class="eyebrow">Packages</div>
          <a classList={{ 'is-active': page() === 'packages' }} onClick={() => setPage('packages')}>
            <Blocks size={14} strokeWidth={1.5} /> Packages
          </a>
          <a
            classList={{ 'is-active': page() === 'harnesses' }}
            onClick={() => setPage('harnesses')}
          >
            <Wrench size={14} strokeWidth={1.5} /> Harnesses
          </a>
          <a classList={{ 'is-active': page() === 'repos' }} onClick={() => setPage('repos')}>
            <GitBranch size={14} strokeWidth={1.5} /> Repositories
          </a>
          <div class="eyebrow">Accounts</div>
          <a
            classList={{ 'is-active': page() === 'subscriptions' }}
            onClick={() => setPage('subscriptions')}
          >
            <KeyRound size={14} strokeWidth={1.5} /> Subscriptions
          </a>
          <a classList={{ 'is-active': page() === 'gitcreds' }} onClick={() => setPage('gitcreds')}>
            <Lock size={14} strokeWidth={1.5} /> Git credentials
          </a>
          <div class="eyebrow">Tasks</div>
          <a
            classList={{ 'is-active': page() === 'taskdefaults' }}
            onClick={() => setPage('taskdefaults')}
          >
            <SquareKanban size={14} strokeWidth={1.5} /> Task defaults
          </a>
          <div class="eyebrow">Memory</div>
          <a classList={{ 'is-active': page() === 'memory' }} onClick={() => setPage('memory')}>
            <Brain size={14} strokeWidth={1.5} /> Global vaults
          </a>
        </nav>

        <div class="settings-content">
          <Show when={page() === 'packages'}>
            <PackagesPanel session={props.session} notify={notify} />
          </Show>
          <Show when={page() === 'harnesses'}>
            <HarnessesPanel notify={notify} />
          </Show>
          <Show when={page() === 'repos'}>
            <ReposPanel notify={notify} />
          </Show>
          <Show when={page() === 'subscriptions'}>
            <SubscriptionsPanel session={props.session} notify={notify} onClose={props.onClose} />
          </Show>
          <Show when={page() === 'gitcreds'}>
            <GitCredentialsPanel notify={notify} />
          </Show>
          <Show when={page() === 'taskdefaults'}>
            <TaskDefaultsPanel notify={notify} />
          </Show>
          <Show when={page() === 'memory'}>
            <MemoryVaultsPanel notify={notify} />
          </Show>
        </div>
      </div>

      <Show when={toast()}>
        <div class="cfg-toast">
          <Toast tone={toast()!.tone}>{toast()!.text}</Toast>
        </div>
      </Show>
    </div>
  );
}
