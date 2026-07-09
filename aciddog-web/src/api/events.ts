// Streamed events from the bridge, SSE wire format over a POST fetch.
//
// Historically this was an EventSource, but Cloudflare quick tunnels buffer
// GET streams indefinitely (a documented TryCloudflare limitation) while POST
// responses stream in real time — and fetch also lets the JWT ride in the
// Authorization header instead of a query param. The frames are unchanged;
// this parses `data:` lines itself and reconnects like EventSource did.
//
// Message shapes (all bridge-generated):
//   { type: 'bridge_connected' | 'bridge_disconnected' }              — stream status
//   { type: 'state_changed', reason } / { type: 'pane_exited', … }    — session changes
//   { type: 'ui.open_url' | 'ui.open_desktop', workspace_id, tab_id, pane_id, … }

export interface BridgeEvent {
  type?: string;
  [k: string]: unknown;
}

export interface EventConnection {
  close: () => void;
}

const RETRY_MS = 3000;

export function connectEvents(
  token: string,
  onEvent: (ev: BridgeEvent) => void,
  onOpen: () => void,
  onError: () => void,
): EventConnection {
  let closed = false;
  let retryTimer: number | undefined;
  let abort: AbortController | null = null;

  // Mirrors EventSource's behavior: report the drop, then retry — unless the
  // error callback decided to close() us (e.g. the token expired).
  const scheduleRetry = () => {
    if (closed) return;
    onError();
    if (closed) return;
    retryTimer = window.setTimeout(() => void run(), RETRY_MS);
  };

  async function run() {
    abort = new AbortController();
    try {
      const res = await fetch('/api/events', {
        method: 'POST',
        headers: { Authorization: `Bearer ${token}` },
        signal: abort.signal,
      });
      if (!res.ok || !res.body) throw new Error(`events: HTTP ${res.status}`);
      onOpen();
      const reader = res.body.getReader();
      const decoder = new TextDecoder();
      let buf = '';
      for (;;) {
        const { done, value } = await reader.read();
        if (done) break;
        buf += decoder.decode(value, { stream: true });
        // SSE frames end with a blank line.
        for (;;) {
          const sep = buf.indexOf('\n\n');
          if (sep < 0) break;
          const frame = buf.slice(0, sep);
          buf = buf.slice(sep + 2);
          const data = frame
            .split('\n')
            .filter((l) => l.startsWith('data:'))
            .map((l) => l.slice(5).trimStart())
            .join('\n');
          if (!data) continue; // comment / keep-alive frame
          try {
            onEvent(JSON.parse(data) as BridgeEvent);
          } catch {
            /* ignore non-JSON frames */
          }
        }
      }
      scheduleRetry(); // server ended the stream
    } catch {
      if (!closed) scheduleRetry();
    }
  }
  void run();

  return {
    close: () => {
      closed = true;
      if (retryTimer != null) clearTimeout(retryTimer);
      abort?.abort();
    },
  };
}
