import { createEffect, createSignal } from 'solid-js';
import { ArrowLeft, ArrowRight, RotateCw, ArrowUpRight } from 'lucide-solid';

import { createBrowserHistory } from '../state/history';

// In-app browser that previews container-side web apps through the /preview
// reverse proxy. The proxy serves the target under our own origin, so the
// iframe is same-origin and we can read its location to sync the URL bar.
export default function Browser(props: { url?: string; onUrlChange?: (u: string) => void }) {
  // May start blank (no target) — the user types a URL to navigate.
  const start = props.url?.trim() ? normalize(props.url) : '';

  let iframe: HTMLIFrameElement | undefined;

  // Back/forward stack + the suppress-push flag (see state/history.ts): only
  // user-initiated link clicks inside the iframe push; our own programmatic
  // navigations (back/forward/go/refresh) do not.
  const history = createBrowserHistory(start || undefined);
  const { current, canBack, canForward } = history;

  const [urlInput, setUrlInput] = createSignal(start);
  const [src, setSrc] = createSignal(start ? toPreview(start) : '');

  const loadTarget = (target: string) => {
    history.suppressNext();
    setUrlInput(target);
    setSrc(toPreview(target));
    props.onUrlChange?.(target);
  };

  const go = (raw: string) => {
    const target = normalize(raw);
    history.push(target);
    loadTarget(target);
  };

  // Server-pushed navigations (an agent ran `webui open <url>` and the bridge
  // updated this pane's url): follow when it differs from where we are.
  createEffect(() => {
    const incoming = props.url?.trim() ? normalize(props.url) : '';
    if (incoming && incoming !== urlInput() && incoming !== current()) {
      go(incoming);
    }
  });

  const back = () => {
    const target = history.back();
    if (target != null) loadTarget(target);
  };
  const forward = () => {
    const target = history.forward();
    if (target != null) loadTarget(target);
  };
  const refresh = () => {
    history.suppressNext();
    try {
      iframe?.contentWindow?.location.reload();
    } catch {
      setSrc(toPreview(current()) + (current().includes('?') ? '&' : '?') + '_r=' + Date.now());
    }
  };

  const onLoad = () => {
    // Read where the iframe actually landed (link clicks inside the page).
    let actual: string | null = null;
    try {
      const href = iframe?.contentWindow?.location.href ?? '';
      const marker = location.origin + '/preview/';
      if (href.startsWith(marker)) actual = href.slice(marker.length);
    } catch {
      /* cross-origin (external redirect) — leave the bar as-is */
    }
    if (!actual) {
      history.recordLoad(null);
      return;
    }
    setUrlInput(actual);
    props.onUrlChange?.(actual);
    // A navigation originating inside the page: record it in history
    // (no-op when suppressed or already the current entry).
    history.recordLoad(actual);
  };

  return (
    <div class="browser-view">
      <div class="browser-bar">
        <button class="browser-btn" disabled={!canBack()} title="Back" onClick={back}>
          <ArrowLeft size={16} strokeWidth={1.5} />
        </button>
        <button class="browser-btn" disabled={!canForward()} title="Forward" onClick={forward}>
          <ArrowRight size={16} strokeWidth={1.5} />
        </button>
        <button class="browser-btn" title="Refresh" onClick={refresh}>
          <RotateCw size={16} strokeWidth={1.5} />
        </button>
        <form
          class="browser-url"
          onSubmit={(e) => {
            e.preventDefault();
            go(urlInput());
          }}
        >
          <input
            value={urlInput()}
            onInput={(e) => setUrlInput(e.currentTarget.value)}
            spellcheck={false}
            autocapitalize="off"
            placeholder="http://localhost:8090"
          />
        </form>
        <a
          class="browser-btn"
          href={src()}
          target="_blank"
          rel="noreferrer"
          title="Open in new tab"
        >
          <ArrowUpRight size={16} strokeWidth={1.5} />
        </a>
      </div>
      <iframe class="browser-frame" ref={iframe} src={src()} onLoad={onLoad} />
    </div>
  );
}

function normalize(raw: string): string {
  const t = raw.trim();
  if (/^https?:\/\//i.test(t)) return t;
  return 'http://' + t;
}

function toPreview(target: string): string {
  return '/preview/' + normalize(target);
}
