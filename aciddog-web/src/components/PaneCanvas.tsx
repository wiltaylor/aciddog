import { createEffect, createMemo, For, onCleanup, onMount, Show } from 'solid-js';
import { PanelRight, PanelBottom, X } from 'lucide-solid';

import type { LayoutPane, PaneLayout } from '../api/types';
import type { SessionStore } from '../state/session';
import { reportViewport } from '../api/client';
import Terminal from './Terminal';
import InlineEdit from './InlineEdit';

// Measure a monospace cell for the terminal font (once). Height is estimated
// from the width (typical mono aspect); erring slightly large keeps the reported
// size a touch small, so herdr never renders wider than the browser.
let cell: { w: number; h: number } | null = null;
function cellSize() {
  if (cell) return cell;
  const c = document.createElement('canvas');
  const ctx = c.getContext('2d');
  let w = 7.2;
  if (ctx) {
    ctx.font =
      "12px 'JetBrains Mono', 'Fira Code', ui-monospace, SFMono-Regular, Menlo, monospace";
    w = ctx.measureText('M').width || 7.2;
  }
  cell = { w, h: w * 2.15 };
  return cell;
}

const viewportId = crypto.randomUUID();

// Renders the active tab's panes in their real TUI split arrangement, by
// positioning each pane as a percentage of the tab's layout area.
export default function PaneCanvas(props: { session: SessionStore }) {
  const state = props.session.state;
  const layout = () => state.layout;

  // Iterate over stable pane-id strings so a layout refetch (new object every
  // ~0.5s) doesn't remount the xterm terminals; each row derives its rect
  // reactively from the current layout.
  const paneIds = createMemo(() => (layout()?.panes ?? []).map((p) => p.pane_id));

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

  const paneLabel = (paneId: string) => {
    const p = state.panes.find((pp) => pp.pane_id === paneId);
    return p?.label ?? p?.agent ?? paneId.split(':').pop() ?? paneId;
  };

  // Web-side active pane (in the store, so the image-paste handler can target
  // it): clicking/focusing a pane rings it. Selection is web-only (we don't move
  // herdr's TUI focus). Reset when the tab changes so a fresh tab falls back to
  // herdr's focus / the jumped-to agent pane.
  createEffect(() => {
    state.activeTabId;
    props.session.setActivePane(null);
  });

  const isActive = (paneId: string) => {
    const explicit = state.activePaneId;
    if (explicit) return explicit === paneId;
    return state.highlightPaneId === paneId || layout()?.focused_pane_id === paneId;
  };

  // Report the canvas size (in cells) to the bridge so herdr sizes to the
  // smallest connected viewer. Heartbeat doubles as the keepalive.
  let canvasEl: HTMLDivElement | undefined;
  const reportSize = () => {
    const w = canvasEl?.clientWidth ?? 0;
    const h = canvasEl?.clientHeight ?? 0;
    if (w < 40 || h < 40) return; // hidden (a desktop/web tab is showing)
    const { w: cw, h: ch } = cellSize();
    reportViewport(viewportId, Math.floor(w / cw), Math.floor(h / ch));
  };
  onMount(() => {
    const timer = window.setInterval(reportSize, 2000);
    onCleanup(() => clearInterval(timer));
  });

  return (
    <Show when={paneIds().length > 0} fallback={<div class="canvas-empty">No panes in this tab.</div>}>
      <div class="pane-canvas" ref={canvasEl}>
        <For each={paneIds()}>
          {(paneId) => {
            const lp = () => layout()?.panes.find((p) => p.pane_id === paneId);
            return (
              <Show when={lp()}>
                {(p) => (
                  <div class="pane-box" style={boxStyle(layout()!, p())}>
                    <div
                      class="pane-frame"
                      classList={{ 'is-focused': isActive(paneId) }}
                      onMouseDown={() => props.session.setActivePane(paneId)}
                      onFocusIn={() => props.session.setActivePane(paneId)}
                    >
                      <div class="pane-frame-head">
                        <InlineEdit
                          class="pane-frame-label"
                          value={paneLabel(paneId)}
                          onRename={(label) => void props.session.renamePane(paneId, label)}
                        />
                        <span class="pane-frame-actions">
                          <button
                            title="Split right"
                            onClick={() => void props.session.split(paneId, 'right')}
                          >
                            <PanelRight size={13} strokeWidth={1.5} />
                          </button>
                          <button
                            title="Split down"
                            onClick={() => void props.session.split(paneId, 'down')}
                          >
                            <PanelBottom size={13} strokeWidth={1.5} />
                          </button>
                          <button
                            title="Close pane"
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
