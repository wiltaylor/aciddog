import { createSignal, onCleanup, onMount, Show } from 'solid-js';
import { RefreshCw } from 'lucide-solid';
import RFB from '@novnc/novnc';

import { Button, StatusDot } from '../forge/ui';
import { ensureDesktop, getAuthToken } from '../api/client';

// noVNC view of a workspace's isolated X desktop. Ensures the desktop is
// running, then connects to the per-workspace VNC via the websockify token
// (?token=<display number>).
export default function Desktop(props: { workspaceId: string }) {
  let host: HTMLDivElement | undefined;
  let rfb: RFB | null = null;
  const [status, setStatus] = createSignal<'connecting' | 'connected' | 'disconnected'>(
    'connecting',
  );

  const connect = async () => {
    if (!host) return;
    try {
      rfb?.disconnect();
    } catch {
      /* ignore */
    }
    host.innerHTML = '';
    setStatus('connecting');

    const token = await ensureDesktop(props.workspaceId);
    if (!token) {
      setStatus('disconnected');
      return;
    }
    const proto = location.protocol === 'https:' ? 'wss' : 'ws';
    // `token` routes websockify to the right display; `auth` is the JWT nginx
    // validates (auth_request) before letting the websocket through.
    const auth = encodeURIComponent(getAuthToken() ?? '');
    const url = `${proto}://${location.host}/websockify?token=${token}&auth=${auth}`;
    try {
      rfb = new RFB(host, url, {});
      rfb.scaleViewport = true;
      rfb.background = '#0B0D10';
      rfb.addEventListener('connect', () => setStatus('connected'));
      rfb.addEventListener('disconnect', () => setStatus('disconnected'));
    } catch {
      setStatus('disconnected');
    }
  };

  onMount(() => void connect());
  onCleanup(() => {
    try {
      rfb?.disconnect();
    } catch {
      /* ignore */
    }
  });

  const tone = () =>
    status() === 'connected' ? 'success' : status() === 'connecting' ? 'warning' : 'danger';

  return (
    <div class="desktop-view">
      <div class="desktop-bar">
        <span class="conn-status">
          <StatusDot tone={tone()} />
          {status()}
        </span>
        <Show when={status() === 'disconnected'}>
          <Button variant="secondary" size="sm" icon={RefreshCw} onClick={() => void connect()}>
            Reconnect
          </Button>
        </Show>
      </div>
      <div class="desktop-host" ref={host} />
    </div>
  );
}
