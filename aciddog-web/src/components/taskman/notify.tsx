import { createSignal, onCleanup, Show, type Accessor, type JSX } from 'solid-js';

import { Button, Toast } from '@forge/ui';
import { taskman } from '../../state/taskman';

export type Notify = (tone: 'success' | 'danger', text: string) => void;

// The shared toast-timer block: pages call `notify(...)` and render
// `<ToastHost toast={toast} />` (bottom-corner .cfg-toast, 3.5s).
export function createToast(): {
  notify: Notify;
  toast: Accessor<{ tone: 'success' | 'danger'; text: string } | null>;
} {
  const [toast, setToast] = createSignal<{ tone: 'success' | 'danger'; text: string } | null>(null);
  let timer: number | undefined;
  const notify: Notify = (tone, text) => {
    setToast({ tone, text });
    if (timer != null) clearTimeout(timer);
    timer = window.setTimeout(() => setToast(null), 3500);
  };
  onCleanup(() => timer != null && clearTimeout(timer));
  return { notify, toast };
}

export function ToastHost(props: {
  toast: Accessor<{ tone: 'success' | 'danger'; text: string } | null>;
}): JSX.Element {
  return (
    <Show when={props.toast()}>
      <div class="cfg-toast">
        <Toast tone={props.toast()!.tone}>{props.toast()!.text}</Toast>
      </div>
    </Show>
  );
}

// Shown wherever task data would render while the daemon is unreachable.
export function OfflineHint(): JSX.Element {
  return (
    <div class="empty taskman-offline">
      <p>The aciddog-task daemon is not running.</p>
      <p class="col-mono">aciddog-task daemon</p>
      <Button variant="secondary" size="sm" onClick={() => void taskman.recheck()}>
        Retry
      </Button>
    </div>
  );
}
