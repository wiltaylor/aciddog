import { createSignal, onCleanup, Show } from 'solid-js';
import { ArrowLeft, Blocks, GitBranch, Wrench } from 'lucide-solid';

import { Toast } from '@forge/ui';
import type { createSessionStore } from '../state/session';
import HarnessesPanel from './pkg/HarnessesPanel';
import ReposPanel from './pkg/ReposPanel';
import PackagesPanel from './pkg/PackagesPanel';

type Session = ReturnType<typeof createSessionStore>;

// Full-screen Settings: left nav, content on the right. Backed by aciddog-pkg
// through the bridge's /api/pkg/* routes. Container-global — not tied to a
// workspace (the Packages panel picks its own workspace for deploy scope).
export default function Settings(props: { session: Session; onClose: () => void }) {
  const [page, setPage] = createSignal<'packages' | 'harnesses' | 'repos'>('packages');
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

      <div class="settings-layout">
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
