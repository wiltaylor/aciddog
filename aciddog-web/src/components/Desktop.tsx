import { createSignal, onMount, Show } from 'solid-js';
import { RefreshCw } from 'lucide-solid';
import { VncViewer, type DesktopApi, type DesktopStatus } from '@forge/desktop';
import { Button, StatusDot } from '@forge/ui';

import { ensureDesktop, vncSocketUrl } from '../api/client';

// View of a workspace's isolated X desktop via the forge VNC widget: the
// bridge (forge-server) speaks RFB to the per-workspace Xvnc on
// 127.0.0.1:5900+N and streams RGBA rects; the viewer just blits and forwards
// input. Ensures the desktop is running first to learn its display number.
export default function Desktop(props: { workspaceId: string }) {
  let viewer: DesktopApi | undefined;
  const [display, setDisplay] = createSignal(0);
  const [status, setStatus] = createSignal<DesktopStatus>('connecting');

  const connect = async () => {
    setStatus('connecting');
    const n = await ensureDesktop(props.workspaceId);
    if (!n) {
      setStatus('error');
      return;
    }
    setDisplay(n);
    viewer?.connect();
  };

  onMount(() => void connect());

  const tone = () =>
    status() === 'ready' ? 'success' : status() === 'connecting' ? 'warning' : 'danger';

  return (
    <div class="desktop-view">
      <div class="desktop-bar">
        <span class="conn-status">
          <StatusDot tone={tone()} />
          {status()}
        </span>
        <Show when={status() === 'closed' || status() === 'error'}>
          <Button variant="secondary" size="sm" icon={RefreshCw} onClick={() => void connect()}>
            Reconnect
          </Button>
        </Show>
      </div>
      <div class="desktop-host">
        <VncViewer
          url={vncSocketUrl()}
          host="127.0.0.1"
          port={5900 + display()}
          scale="fit"
          toolbar={false}
          height="100%"
          ref={(v) => {
            viewer = v;
          }}
          onStatus={setStatus}
        />
      </div>
    </div>
  );
}
