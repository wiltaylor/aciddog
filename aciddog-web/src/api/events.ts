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
  onError: () => void,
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
  // EventSource reconnects automatically; the callback lets the store show
  // "disconnected" during the gap — and break the retry loop once the token
  // has expired (EventSource would otherwise retry a dead token forever).
  es.onerror = () => onError();

  return { close: () => es.close() };
}
