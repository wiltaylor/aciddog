import { onCleanup, onMount } from 'solid-js';
import { Terminal as XTerm, type ITheme } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { WebLinksAddon } from '@xterm/addon-web-links';

import { forceUnauthorized, termSocketUrl, tokenExpired } from '../api/client';

// WS application close codes from the bridge (see bridge/src/term.rs): both
// mean "stop reconnecting" — re-auth for 4401, pane gone for 4404.
const CLOSE_UNAUTHORIZED = 4401;
const CLOSE_NO_PANE = 4404;
const BACKOFF_MIN_MS = 500;
const BACKOFF_MAX_MS = 8000;

// A live terminal attached to one pane's PTY byte stream: binary frames are
// written straight into xterm, keystrokes go back as binary, and resize rides
// a JSON text frame. On (re)connect the bridge replays its scrollback ring, so
// the terminal is reset first to keep the replay idempotent.
export default function Terminal(props: { paneId: string; onOpenUrl?: (uri: string) => void }) {
  let host: HTMLDivElement | undefined;

  onMount(() => {
    if (!host) return;

    const term = new XTerm({
      convertEol: false,
      cursorBlink: true,
      fontFamily: "'JetBrains Mono', 'Fira Code', ui-monospace, SFMono-Regular, Menlo, monospace",
      fontSize: 12,
      scrollback: 5000,
      theme: buildTheme(),
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    // Clickable URLs — open them in an in-app web pane when the host provides
    // a handler, otherwise fall back to a real new browser tab.
    term.loadAddon(
      new WebLinksAddon((event, uri) => {
        event.preventDefault();
        if (props.onOpenUrl) props.onOpenUrl(uri);
        else window.open(uri, '_blank', 'noreferrer');
      }),
    );
    term.open(host);
    safeFit(fit);

    let ws: WebSocket | null = null;
    let disposed = false;
    let backoff = BACKOFF_MIN_MS;
    let retryTimer: number | undefined;
    const encoder = new TextEncoder();

    const sendResize = () => {
      if (ws?.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ type: 'resize', cols: term.cols, rows: term.rows }));
      }
    };

    const scheduleReconnect = () => {
      if (disposed || retryTimer != null) return;
      if (tokenExpired()) {
        forceUnauthorized();
        return;
      }
      retryTimer = window.setTimeout(() => {
        retryTimer = undefined;
        connect();
      }, backoff);
      backoff = Math.min(backoff * 2, BACKOFF_MAX_MS);
    };

    const connect = () => {
      if (disposed) return;
      // Rebuild the URL each attempt so a refreshed token is picked up.
      const socket = new WebSocket(termSocketUrl(props.paneId));
      socket.binaryType = 'arraybuffer';
      ws = socket;

      socket.onopen = () => {
        backoff = BACKOFF_MIN_MS;
        // Clear before the bridge's scrollback replay lands (idempotent
        // across reconnects — no doubled history).
        term.reset();
        safeFit(fit);
        sendResize();
      };
      socket.onmessage = (ev) => {
        if (typeof ev.data === 'string') {
          // Control frame; the only one today is the exit notice, and the
          // close frame that follows carries the stop signal. Ignore here.
          return;
        }
        term.write(new Uint8Array(ev.data as ArrayBuffer));
      };
      socket.onclose = (ev) => {
        if (ws === socket) ws = null;
        if (disposed) return;
        if (ev.code === CLOSE_UNAUTHORIZED) {
          forceUnauthorized();
          return;
        }
        if (ev.code === CLOSE_NO_PANE || ev.code === 1000) {
          // Pane is gone / shell exited: the state refresh removes this pane.
          return;
        }
        scheduleReconnect();
      };
      socket.onerror = () => socket.close();
    };
    connect();

    // Keystrokes (and bracketed pastes) → PTY, verbatim bytes.
    term.onData((data) => {
      if (ws?.readyState === WebSocket.OPEN) ws.send(encoder.encode(data));
    });
    // Mouse reports etc. arrive as binary-in-a-string (latin1).
    term.onBinary((data) => {
      if (ws?.readyState !== WebSocket.OPEN) return;
      const bytes = new Uint8Array(data.length);
      for (let i = 0; i < data.length; i++) bytes[i] = data.charCodeAt(i) & 0xff;
      ws.send(bytes);
    });
    term.onResize(() => sendResize());

    // Keep the theme in sync with the app's light/dark toggle.
    const themeObserver = new MutationObserver(() => (term.options.theme = buildTheme()));
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme'],
    });

    // Refit when the grid cell resizes (fit() fires onResize → sendResize).
    let fitTimer: number | undefined;
    const resizeObserver = new ResizeObserver(() => {
      if (fitTimer) clearTimeout(fitTimer);
      fitTimer = window.setTimeout(() => safeFit(fit), 100);
    });
    resizeObserver.observe(host);

    onCleanup(() => {
      disposed = true;
      if (retryTimer != null) clearTimeout(retryTimer);
      if (fitTimer != null) clearTimeout(fitTimer);
      ws?.close();
      resizeObserver.disconnect();
      themeObserver.disconnect();
      term.dispose();
    });
  });

  return <div class="terminal-host" ref={host} />;
}

function safeFit(fit: FitAddon) {
  try {
    fit.fit();
  } catch {
    /* container not laid out yet */
  }
}

function cssVar(name: string, fallback: string): string {
  const v = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
  return v.startsWith('#') ? v : fallback;
}

function buildTheme(): ITheme {
  const light = document.documentElement.getAttribute('data-theme') === 'light';
  const background = cssVar('--bg-0', light ? '#FAFAFA' : '#0B0D10');
  const foreground = cssVar('--fg-1', light ? '#3D4654' : '#B7BDC8');
  const cursor = cssVar('--fg-0', light ? '#0C0F14' : '#ECEEF2');
  return {
    background,
    foreground,
    cursor,
    cursorAccent: background,
    selectionBackground: light ? '#c9d4e6' : '#2b3444',
    black: '#2A2E37',
    red: '#E5484D',
    green: '#4EBA65',
    yellow: '#E2A03F',
    blue: '#4A9EFF',
    magenta: '#B37FE0',
    cyan: '#47B4C6',
    white: '#B7BDC8',
    brightBlack: '#5A6472',
    brightRed: '#FF5C60',
    brightGreen: '#6FD486',
    brightYellow: '#F0BE6A',
    brightBlue: '#6FB4FF',
    brightMagenta: '#C99BEE',
    brightCyan: '#67C9D9',
    brightWhite: '#ECEEF2',
  };
}
