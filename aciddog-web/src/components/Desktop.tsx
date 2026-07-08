import { createSignal, onCleanup, onMount, Show } from 'solid-js';
import { RefreshCw } from 'lucide-solid';
import RFB from '@novnc/novnc';

import { Button, StatusDot } from '../forge/ui';

// noVNC view of the container's X session. Connects over the same-origin
// /websockify endpoint (nginx proxies it to websockify → x11vnc).
export default function Desktop() {
  let host: HTMLDivElement | undefined;
  let rfb: RFB | null = null;
  const [status, setStatus] = createSignal<'connecting' | 'connected' | 'disconnected'>(
    'connecting',
  );

  const connect = () => {
    if (!host) return;
    try {
      rfb?.disconnect();
    } catch {
      /* ignore */
    }
    host.innerHTML = '';
    setStatus('connecting');
    const proto = location.protocol === 'https:' ? 'wss' : 'ws';
    const url = `${proto}://${location.host}/websockify`;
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

  onMount(connect);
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
          <Button variant="secondary" size="sm" icon={RefreshCw} onClick={connect}>
            Reconnect
          </Button>
        </Show>
      </div>
      <div class="desktop-host" ref={host} />
    </div>
  );
}
