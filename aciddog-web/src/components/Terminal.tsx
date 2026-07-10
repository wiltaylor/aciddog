import { onCleanup } from 'solid-js';
import { Terminal as ForgeTerminal, type TerminalApi, type TerminalStatus } from '@forge/term';

import { forceUnauthorized, termSocketUrl, tokenExpired } from '../api/client';

const BACKOFF_MIN_MS = 500;
const BACKOFF_MAX_MS = 8000;

// A live terminal attached to one pane's persistent PTY via the forge widget
// protocol (@forge/term speaks it natively; the bridge replays its scrollback
// ring behind an ANSI reset on every attach, so reconnects are idempotent).
// @forge/term has no auto-reconnect, so this wrapper adds the backoff loop:
// transient drops reconnect 500ms→8s; a shell exit stays closed (the
// state refresh removes the pane); an expired token forces re-login.
export default function Terminal(props: { paneId: string }) {
  let term: TerminalApi | undefined;
  let disposed = false;
  let exited = false;
  let backoff = BACKOFF_MIN_MS;
  let retryTimer: number | undefined;

  const scheduleReconnect = () => {
    if (disposed || exited || retryTimer != null) return;
    if (tokenExpired()) {
      forceUnauthorized();
      return;
    }
    retryTimer = window.setTimeout(() => {
      retryTimer = undefined;
      term?.connect();
    }, backoff);
    backoff = Math.min(backoff * 2, BACKOFF_MAX_MS);
  };

  const onStatus = (s: TerminalStatus) => {
    if (s === 'ready') backoff = BACKOFF_MIN_MS;
    if (s === 'closed' || s === 'error') scheduleReconnect();
  };

  onCleanup(() => {
    disposed = true;
    if (retryTimer != null) clearTimeout(retryTimer);
  });

  return (
    <div class="terminal-host">
      <ForgeTerminal
        // Evaluated per connect attempt, so a refreshed token is picked up.
        url={termSocketUrl(props.paneId)}
        mode="local"
        toolbar={false}
        height="100%"
        ref={(t) => {
          term = t;
        }}
        onStatus={onStatus}
        onExit={() => {
          // Shell ended: the pane_exited refresh removes this pane. Don't
          // reconnect (the bridge pane — and its PTY — are gone).
          exited = true;
        }}
      />
    </div>
  );
}
