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
  let resizeObserver: ResizeObserver | undefined;
  const [status, setStatus] = createSignal<'connecting' | 'connected' | 'disconnected'>(
    'connecting',
  );

  // The X session follows the pane size (noVNC sends SetDesktopSize; Xvnc
  // resizes via RandR) — but only while the pane is actually laid out. A pane
  // in a hidden tab measures 0×0, and noVNC would happily request that, so
  // gate resizeSession on a real size. Re-enabling it fires the deferred
  // resize request, so a reveal snaps the desktop to the pane.
  const syncResizeSession = () => {
    if (!rfb || !host) return;
    rfb.resizeSession = host.clientWidth > 0 && host.clientHeight > 0;
  };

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
      // scaleViewport still covers the moments the remote size doesn't match
      // the pane yet (mid-resize, or a server that refuses SetDesktopSize).
      rfb.scaleViewport = true;
      rfb.background = '#0B0D10';
      rfb.addEventListener('connect', () => setStatus('connected'));
      rfb.addEventListener('disconnect', () => setStatus('disconnected'));
      syncResizeSession();
    } catch {
      setStatus('disconnected');
    }
  };

  onMount(() => {
    if (host) {
      resizeObserver = new ResizeObserver(syncResizeSession);
      resizeObserver.observe(host);
    }
    void connect();
  });
  onCleanup(() => {
    resizeObserver?.disconnect();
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
