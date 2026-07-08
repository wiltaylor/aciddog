import { createEffect, createMemo, createSignal, For, Show } from 'solid-js';
import { PanelRight, PanelBottom, X } from 'lucide-solid';

import type { LayoutPane, PaneLayout } from '../api/types';
import type { SessionStore } from '../state/session';
import Terminal from './Terminal';
import InlineEdit from './InlineEdit';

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

  // Web-side active pane: clicking/focusing a pane rings it. Selection is
  // web-only (we don't move herdr's TUI focus), so we can't rely on the
  // layout's focused_pane_id here. Reset when the tab changes so a fresh tab
  // falls back to herdr's focus / the jumped-to agent pane.
  const [activePane, setActivePane] = createSignal<string | null>(null);
  createEffect(() => {
    state.activeTabId;
    setActivePane(null);
  });

  const isActive = (paneId: string) => {
    const explicit = activePane();
    if (explicit) return explicit === paneId;
    return state.highlightPaneId === paneId || layout()?.focused_pane_id === paneId;
  };

  return (
    <Show when={paneIds().length > 0} fallback={<div class="canvas-empty">No panes in this tab.</div>}>
      <div class="pane-canvas">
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
                      onMouseDown={() => setActivePane(paneId)}
                      onFocusIn={() => setActivePane(paneId)}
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
