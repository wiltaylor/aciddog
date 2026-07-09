import { createEffect, createSignal } from 'solid-js';
import { ArrowLeft, ArrowRight, RotateCw, ArrowUpRight } from 'lucide-solid';

// In-app browser that previews container-side web apps through the /preview
// reverse proxy. The proxy serves the target under our own origin, so the
// iframe is same-origin and we can read its location to sync the URL bar.
export default function Browser(props: { url?: string; onUrlChange?: (u: string) => void }) {
  // May start blank (no target) — the user types a URL to navigate.
  const start = props.url?.trim() ? normalize(props.url) : '';

  let iframe: HTMLIFrameElement | undefined;
  // Suppress the history push triggered by our own programmatic navigations
  // (back/forward/go); only user-initiated link clicks inside the iframe push.
  let suppressPush = true;

  const [stack, setStack] = createSignal<string[]>(start ? [start] : []);
  const [idx, setIdx] = createSignal(start ? 0 : -1);
  const [urlInput, setUrlInput] = createSignal(start);
  const [src, setSrc] = createSignal(start ? toPreview(start) : '');

  const current = () => stack()[idx()];
  const canBack = () => idx() > 0;
  const canForward = () => idx() < stack().length - 1;

  const loadTarget = (target: string) => {
    suppressPush = true;
    setUrlInput(target);
    setSrc(toPreview(target));
    props.onUrlChange?.(target);
  };

  const go = (raw: string) => {
    const target = normalize(raw);
    const next = stack().slice(0, idx() + 1);
    next.push(target);
    setStack(next);
    setIdx(next.length - 1);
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
    if (!canBack()) return;
    setIdx(idx() - 1);
    loadTarget(current());
  };
  const forward = () => {
    if (!canForward()) return;
    setIdx(idx() + 1);
    loadTarget(current());
  };
  const refresh = () => {
    suppressPush = true;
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
      suppressPush = false;
      return;
    }
    setUrlInput(actual);
    props.onUrlChange?.(actual);
    if (suppressPush) {
      suppressPush = false;
      return;
    }
    // A navigation originating inside the page: record it in history.
    if (actual !== current()) {
      const next = stack().slice(0, idx() + 1);
      next.push(actual);
      setStack(next);
      setIdx(next.length - 1);
    }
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
