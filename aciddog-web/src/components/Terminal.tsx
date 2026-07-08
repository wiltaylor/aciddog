import { onCleanup, onMount } from 'solid-js';
import { Terminal as XTerm, type ITheme } from '@xterm/xterm';
import { FitAddon } from '@xterm/addon-fit';
import { WebLinksAddon } from '@xterm/addon-web-links';

import { readPane, sendPaneKeys, sendPaneText } from '../api/client';

const POLL_MS = 400;

// A live, interactive view of one herdr pane. herdr exposes the pane as a
// full-screen ANSI *snapshot* (not a byte stream), so we poll `pane.read`
// (visible/ansi) and repaint xterm only when the pane's revision changes, and
// translate xterm keystrokes back into pane.send_text / pane.send_keys.
export default function Terminal(props: { paneId: string; onOpenUrl?: (uri: string) => void }) {
  let host: HTMLDivElement | undefined;

  onMount(() => {
    if (!host) return;

    const term = new XTerm({
      convertEol: false,
      cursorBlink: true,
      fontFamily:
        "'JetBrains Mono', 'Fira Code', ui-monospace, SFMono-Regular, Menlo, monospace",
      fontSize: 12,
      scrollback: 1000,
      theme: buildTheme(),
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    // Clickable URLs — open them in an in-app web tab when the host provides a
    // handler, otherwise fall back to a real new browser tab.
    term.loadAddon(
      new WebLinksAddon((event, uri) => {
        event.preventDefault();
        if (props.onOpenUrl) props.onOpenUrl(uri);
        else window.open(uri, '_blank', 'noreferrer');
      }),
    );
    term.open(host);
    // Fit to the pane box and publish the resulting cell dimensions on the host
    // so PaneCanvas can size herdr to what actually fits (see reportSize).
    const stampSize = () => {
      safeFit(fit);
      if (host) {
        host.dataset.cols = String(term.cols);
        host.dataset.rows = String(term.rows);
      }
    };
    stampSize();

    // Keep the theme in sync with the app's light/dark toggle.
    const themeObserver = new MutationObserver(() => (term.options.theme = buildTheme()));
    themeObserver.observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['data-theme'],
    });

    // Refit on container resize (display only — herdr owns the real pane size).
    const resizeObserver = new ResizeObserver(() => stampSize());
    resizeObserver.observe(host);

    // Forward keystrokes to the pane.
    term.onData((data) => void forwardInput(props.paneId, data).then(() => void pull()));

    // Poll the pane's visible screen; repaint only when the snapshot text
    // actually changes. (herdr's `revision` field tracks agent/layout state, not
    // terminal output, so it can't be used to gate repaints.) The in-flight
    // guard stops slow round trips from stacking overlapping requests — a
    // keystroke or tick during a pull coalesces into one trailing pull.
    let lastText: string | null = null;
    let inFlight = false;
    let pending = false;
    const pull = async () => {
      if (document.hidden) return;
      if (inFlight) {
        pending = true;
        return;
      }
      inFlight = true;
      try {
        const read = await readPane(props.paneId, 'visible', term.rows, 'ansi');
        if (read && read.text !== lastText) {
          lastText = read.text;
          term.write('\x1b[2J\x1b[3J\x1b[H\x1b[0m' + read.text);
        }
      } catch {
        /* transient read failure; next tick retries */
      } finally {
        inFlight = false;
        if (pending) {
          pending = false;
          void pull();
        }
      }
    };
    void pull();
    const timer = window.setInterval(() => void pull(), POLL_MS);

    onCleanup(() => {
      clearInterval(timer);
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

// Translate one chunk of xterm input into a herdr call.
async function forwardInput(paneId: string, data: string): Promise<void> {
  const keys = toKeys(data);
  if (keys) {
    await sendPaneKeys(paneId, keys);
  } else {
    await sendPaneText(paneId, data);
  }
}

// Map a control byte / escape sequence to herdr key names (verified vocabulary).
// Returns null for printable text / pastes, which go through send_text instead.
function toKeys(data: string): string[] | null {
  const single: Record<string, string> = {
    '\r': 'enter',
    '\n': 'enter',
    '\x7f': 'backspace',
    '\t': 'tab',
    '\x1b': 'escape',
  };
  if (data in single) return [single[data]];

  const esc: Record<string, string> = {
    '\x1b[A': 'up',
    '\x1b[B': 'down',
    '\x1b[C': 'right',
    '\x1b[D': 'left',
    '\x1bOA': 'up',
    '\x1bOB': 'down',
    '\x1bOC': 'right',
    '\x1bOD': 'left',
  };
  if (data in esc) return [esc[data]];

  if (data.length === 1) {
    const code = data.charCodeAt(0);
    // Ctrl+A..Ctrl+Z (0x01..0x1a), excluding those already handled above.
    if (code >= 1 && code <= 26) return [`ctrl+${String.fromCharCode(code + 96)}`];
  }

  // Unrecognized escape sequences (Delete, PageUp, …) aren't in herdr's key set;
  // fall back to sending the raw bytes as text (best effort).
  return null;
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
