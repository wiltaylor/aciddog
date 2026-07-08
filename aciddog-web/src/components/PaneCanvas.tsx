import { createEffect, createMemo, For, onCleanup, onMount, Show } from 'solid-js';
import { PanelRight, PanelBottom, X } from 'lucide-solid';

import type { LayoutPane, PaneLayout } from '../api/types';
import type { SessionStore } from '../state/session';
import { displayPaneId, paneLabel } from '../state/session';
import { useIsMobile } from '../state/mobile';
import { reportViewport } from '../api/client';
import Terminal from './Terminal';
import InlineEdit from './InlineEdit';

const viewportId = crypto.randomUUID();

// Renders the active tab's panes in their real TUI split arrangement, by
// positioning each pane as a percentage of the tab's layout area.
export default function PaneCanvas(props: { session: SessionStore }) {
  const state = props.session.state;
  const layout = () => state.layout;
  const isMobile = useIsMobile();

  // Iterate over stable pane-id strings so a layout refetch (new object every
  // ~0.5s) doesn't remount the xterm terminals; each row derives its rect
  // reactively from the current layout. On mobile we render only the selected
  // pane (single-pane view); rendering just that one also makes reportSize size
  // herdr so it fills the screen.
  const paneIds = createMemo(() =>
    isMobile()
      ? ([displayPaneId(state)].filter(Boolean) as string[])
      : (layout()?.panes ?? []).map((p) => p.pane_id),
  );

  const boxStyle = (lay: PaneLayout, p: LayoutPane) => {
    const a = lay.area;
    const pct = (n: number, d: number) => `${d > 0 ? (n / d) * 100 : 0}%`;
    return {
      position: 'absolute' as const,
      left: pct(p.rect.x - a.x, a.width),
      top: pct(p.rect.y - a.y, a.height),
      width: pct(p.rect.width, a.width),
      height: pct(p.rect.height, a.height),
    };
  };

  // Mobile: the single visible pane fills the canvas (no TUI split geometry).
  const fillStyle = {
    position: 'absolute' as const,
    left: '0',
    top: '0',
    width: '100%',
    height: '100%',
  };

  // Web-side active pane (in the store, so the image-paste handler can target
  // it): clicking/focusing a pane rings it. Selection is web-only (we don't move
  // herdr's TUI focus). Reset when the tab changes so a fresh tab falls back to
  // herdr's focus / the jumped-to agent pane.
  createEffect(() => {
    void state.activeTabId; // tracked: reset the selection when the tab changes
    props.session.setActivePane(null);
  });

  const isActive = (paneId: string) => {
    const explicit = state.activePaneId;
    if (explicit) return explicit === paneId;
    return state.highlightPaneId === paneId || layout()?.focused_pane_id === paneId;
  };

  // Tell the bridge what size to render herdr at, so it sizes to the smallest
  // connected viewer (and reflows when this browser resizes). herdr sizes each
  // pane to a fraction of its "area"; each browser pane's xterm reports the
  // exact cols/rows that fit it (Terminal stamps data-cols/rows). The area that
  // keeps a pane within its xterm is cols / paneFraction, so the area that keeps
  // *every* pane within its xterm is the min of that over panes. Report that;
  // the bridge adds herdr's own chrome to derive the client terminal size.
  let canvasEl: HTMLDivElement | undefined;
  const reportSize = () => {
    const lay = layout();
    if (!lay || !canvasEl) return;
    if (canvasEl.clientWidth < 40 || canvasEl.clientHeight < 40) return; // hidden tab
    const a = lay.area;
    let minCols = Infinity;
    let minRows = Infinity;
    for (const p of lay.panes) {
      const host = canvasEl.querySelector(
        `[data-pane="${p.pane_id}"] .terminal-host`,
      ) as HTMLElement | null;
      const cols = host ? Number(host.dataset.cols) : NaN;
      const rows = host ? Number(host.dataset.rows) : NaN;
      if (!cols || !rows) continue; // not fitted yet — next tick
      const fracW = a.width > 0 ? p.rect.width / a.width : 1;
      const fracH = a.height > 0 ? p.rect.height / a.height : 1;
      if (fracW > 0) minCols = Math.min(minCols, cols / fracW);
      if (fracH > 0) minRows = Math.min(minRows, rows / fracH);
    }
    if (!isFinite(minCols) || !isFinite(minRows)) return;
    reportViewport(viewportId, Math.max(20, Math.floor(minCols)), Math.max(5, Math.floor(minRows)));
  };
  onMount(() => {
    // React promptly to browser/layout resizes (debounced so terminals have
    // refitted first), with a slow heartbeat as keepalive + catch-all.
    let deb: number | undefined;
    const schedule = () => {
      if (deb) clearTimeout(deb);
      deb = window.setTimeout(reportSize, 200);
    };
    const ro = new ResizeObserver(schedule);
    if (canvasEl) ro.observe(canvasEl);
    const beat = window.setInterval(reportSize, 2000);
    reportSize();
    onCleanup(() => {
      ro.disconnect();
      clearInterval(beat);
      if (deb) clearTimeout(deb);
    });
  });

  return (
    <Show
      when={paneIds().length > 0}
      fallback={<div class="canvas-empty">No panes in this tab.</div>}
    >
      <div class="pane-canvas" ref={canvasEl}>
        <For each={paneIds()}>
          {(paneId) => {
            const lp = () => layout()?.panes.find((p) => p.pane_id === paneId);
            return (
              <Show when={lp()}>
                {(p) => (
                  <div
                    class="pane-box"
                    data-pane={paneId}
                    style={isMobile() ? fillStyle : boxStyle(layout()!, p())}
                  >
                    <div
                      class="pane-frame"
                      classList={{ 'is-focused': isActive(paneId) }}
                      onMouseDown={() => props.session.setActivePane(paneId)}
                      onFocusIn={() => props.session.setActivePane(paneId)}
                    >
                      <div class="pane-frame-head">
                        <InlineEdit
                          class="pane-frame-label"
                          value={paneLabel(state, paneId)}
                          onRename={(label) => void props.session.renamePane(paneId, label)}
                        />
                        <span class="pane-frame-actions">
                          <button
                            title="Split right"
                            aria-label="Split right"
                            onClick={() => void props.session.split(paneId, 'right')}
                          >
                            <PanelRight size={13} strokeWidth={1.5} />
                          </button>
                          <button
                            title="Split down"
                            aria-label="Split down"
                            onClick={() => void props.session.split(paneId, 'down')}
                          >
                            <PanelBottom size={13} strokeWidth={1.5} />
                          </button>
                          <button
                            title="Close pane"
                            aria-label="Close pane"
                            onClick={() => void props.session.removePane(paneId)}
                          >
                            <X size={13} strokeWidth={1.5} />
                          </button>
                        </span>
                      </div>
                      <Terminal
                        paneId={paneId}
                        onOpenUrl={
                          state.features.preview
                            ? (uri) => props.session.openExtraTab('web', uri)
                            : undefined
                        }
                      />
                    </div>
                  </div>
                )}
              </Show>
            );
          }}
        </For>
      </div>
    </Show>
  );
}
