import { createSignal, Show } from 'solid-js';
import {
  ArrowLeft,
  Blocks,
  Brain,
  Chrome,
  KeyRound,
  Lock,
  RadioTower,
  SquareKanban,
  ShieldCheck,
  Wrench,
} from 'lucide-solid';

import type { createSessionStore } from '../state/session';
import { createToast, ToastHost } from './taskman/notify';
import HarnessesPanel from './pkg/HarnessesPanel';
import PackagesPanel from './pkg/PackagesPanel';
import PlaywrightPanel from './pkg/PlaywrightPanel';
import SubscriptionsPanel from './subman/SubscriptionsPanel';
import GitCredentialsPanel from './gitcred/GitCredentialsPanel';
import TaskDefaultsPanel from './taskman/TaskDefaultsPanel';
import MemoryVaultsPanel from './memory/MemoryVaultsPanel';
import RemoteControlPanel from './remote/RemoteControlPanel';
import UpdatePanel from './update/UpdatePanel';
import type { MemoryVault } from '../api/types';

type Session = ReturnType<typeof createSessionStore>;

export type SettingsPage =
  | 'packages'
  | 'harnesses'
  | 'playwright'
  | 'subscriptions'
  | 'gitcreds'
  | 'taskdefaults'
  | 'memory'
  | 'remote'
  | 'update';

// Full-screen Settings: left nav, content on the right. Backed by aciddog-pkg
// and aciddog-subman through the bridge's /api/pkg/* and /api/subman/* routes.
// Container-global — not tied to a workspace (the Packages panel picks its
// own workspace for deploy scope).
export default function Settings(props: {
  session: Session;
  onClose: () => void;
  initialPage?: SettingsPage;
  /** Raised by the Global vaults panel; App.tsx renders the graph viewer as a
   *  sibling layer ABOVE this overlay, so closing it lands back here. */
  onOpenVault?: (vault: MemoryVault) => void;
}) {
  const [page, setPage] = createSignal<SettingsPage>(props.initialPage ?? 'packages');
  const { notify, toast } = createToast();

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

      {/* The Packages page hosts the repository/package workshop: give it the
          full viewport width instead of the readable-column cap. */}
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
          <a
            classList={{ 'is-active': page() === 'playwright' }}
            onClick={() => setPage('playwright')}
          >
            <Chrome size={14} strokeWidth={1.5} /> Playwright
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
          <div class="eyebrow">Systems</div>
          <a classList={{ 'is-active': page() === 'remote' }} onClick={() => setPage('remote')}>
            <RadioTower size={14} strokeWidth={1.5} /> Remote control
          </a>
          <a classList={{ 'is-active': page() === 'update' }} onClick={() => setPage('update')}>
            <ShieldCheck size={14} strokeWidth={1.5} /> Update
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
          <Show when={page() === 'playwright'}>
            <PlaywrightPanel notify={notify} />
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
            <MemoryVaultsPanel notify={notify} onOpenVault={props.onOpenVault} />
          </Show>
          <Show when={page() === 'remote'}>
            <RemoteControlPanel notify={notify} />
          </Show>
          <Show when={page() === 'update'}>
            <UpdatePanel notify={notify} />
          </Show>
        </div>
      </div>

      <ToastHost toast={toast} />
    </div>
  );
}
