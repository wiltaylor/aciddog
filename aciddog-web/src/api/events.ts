// SSE connection to the bridge. EventSource can't set headers, so the token
// rides as a query param (the bridge accepts it there for this endpoint only).
//
// Two message shapes arrive on the default `message` channel:
//   { type: 'bridge_connected' | 'bridge_disconnected' }         — bridge status
//   { data: { type: 'workspace_created', ... }, event: '...' }    — herdr event

export interface BridgeEvent {
  type?: string;
  event?: string;
  data?: { type?: string; [k: string]: unknown };
  [k: string]: unknown;
}

export interface EventConnection {
  close: () => void;
}

export function connectEvents(
  token: string,
  onEvent: (ev: BridgeEvent) => void,
  onOpen: () => void,
): EventConnection {
  const es = new EventSource(`/api/events?token=${encodeURIComponent(token)}`);

  es.onopen = () => onOpen();
  es.onmessage = (e) => {
    try {
      onEvent(JSON.parse(e.data) as BridgeEvent);
    } catch {
      /* ignore keep-alive / non-JSON frames */
    }
  };
  // EventSource reconnects automatically on error; nothing to do here beyond
  // letting the store mark itself disconnected when a bridge_disconnected frame
  // or an onerror gap occurs.

  return { close: () => es.close() };
}
