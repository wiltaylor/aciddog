import { createMemo, For, Show, type JSX } from 'solid-js';
import {
  Bot,
  FolderTree,
  Globe,
  Monitor,
  PanelBottom,
  PanelRight,
  SquareTerminal,
  X,
} from 'lucide-solid';

import { Badge } from '@forge/ui';
import type { Pane, PaneKind } from '../api/types';
import type { SessionStore } from '../state/session';
import { agentBadge, displayPaneId, paneTitle } from '../state/session';
import { dividerRects, layoutLeaves, paneRects, type Rect } from '../state/layout';
import { useIsMobile } from '../state/mobile';
import Terminal from './Terminal';
import Desktop from './Desktop';
import Browser from './Browser';
import FileBrowser from './FileBrowser';
import InlineEdit from './InlineEdit';

// One tab's grid of typed panes, rendered flat: leaves are iterated by stable
// pane id (a layout refetch replaces the tree object, not the pane DOM — the
// xterm/VNC/iframe instances survive) and positioned by fractional rects
// derived from the server's split tree. Dividers drag to adjust split ratios.
export default function PaneGrid(props: { session: SessionStore; tabId: string }) {
  const state = props.session.state;
  const isMobile = useIsMobile();

  const layout = () => state.layouts[props.tabId];
  const leafIds = createMemo(() => layoutLeaves(layout()));
  const rects = createMemo(() => paneRects(layout()));
  const dividers = createMemo(() => (isMobile() ? [] : dividerRects(layout())));

  const pct = (f: number) => `${f * 100}%`;
  const boxStyle = (r: Rect): JSX.CSSProperties => ({
    position: 'absolute',
    left: pct(r.x),
    top: pct(r.y),
    width: pct(r.w),
    height: pct(r.h),
  });
  // Mobile: the displayed pane fills the canvas; the rest stay mounted but
  // hidden (keeps terminal WebSockets attached — no replay on every switch).
  const fillStyle: JSX.CSSProperties = {
    position: 'absolute',
    left: '0',
    top: '0',
    width: '100%',
    height: '100%',
  };

  const isActive = (paneId: string) => {
    if (state.activeTabId !== props.tabId) return false;
    const shown = state.activePaneId ?? state.highlightPaneId;
    if (shown) return shown === paneId;
    return displayPaneId(state) === paneId;
  };

  let canvasEl: HTMLDivElement | undefined;

  const startDrag = (e: PointerEvent, splitId: number, dir: 'row' | 'col', splitRect: Rect) => {
    if (!canvasEl) return;
    const el = e.currentTarget as HTMLElement;
    el.setPointerCapture(e.pointerId);
    el.classList.add('is-dragging');
    const canvas = canvasEl.getBoundingClientRect();
    let ratio = 0.5;

    const move = (ev: PointerEvent) => {
      ratio =
        dir === 'row'
          ? (ev.clientX - canvas.left - splitRect.x * canvas.width) / (splitRect.w * canvas.width)
          : (ev.clientY - canvas.top - splitRect.y * canvas.height) / (splitRect.h * canvas.height);
      ratio = Math.min(0.9, Math.max(0.1, ratio));
      props.session.previewRatio(props.tabId, splitId, ratio);
    };
    const up = () => {
      el.classList.remove('is-dragging');
      el.removeEventListener('pointermove', move);
      el.removeEventListener('pointerup', up);
      el.removeEventListener('pointercancel', up);
      void props.session.commitRatio(props.tabId, splitId, ratio);
    };
    el.addEventListener('pointermove', move);
    el.addEventListener('pointerup', up);
    el.addEventListener('pointercancel', up);
  };

  return (
    <Show when={leafIds().length > 0} fallback={<EmptyTab session={props.session} />}>
      <div class="pane-canvas" ref={canvasEl}>
        <For each={leafIds()}>
          {(paneId) => {
            const pane = () => state.panes.find((p) => p.id === paneId);
            const rect = () => rects().get(paneId);
            const mobileShown = () => displayPaneId(state) === paneId;
            return (
              <Show when={pane() && rect()}>
                <div
                  class="pane-box"
                  data-pane={paneId}
                  style={
                    isMobile()
                      ? { ...fillStyle, display: mobileShown() ? undefined : 'none' }
                      : boxStyle(rect()!)
                  }
                >
                  <div
                    class="pane-frame"
                    classList={{ 'is-focused': isActive(paneId) }}
                    onMouseDown={() => props.session.setActivePane(paneId)}
                    onFocusIn={() => props.session.setActivePane(paneId)}
                  >
                    <div class="pane-frame-head">
                      <span class="pane-frame-kind">
                        <Show when={pane()!.agent} fallback={<KindIcon kind={pane()!.kind} />}>
                          <Bot size={13} strokeWidth={1.5} />
                        </Show>
                      </span>
                      <InlineEdit
                        class="pane-frame-label"
                        value={paneTitle(state, paneId)}
                        onRename={(title) => void props.session.renamePane(paneId, title)}
                      />
                      <Show when={pane()!.agent && state.agentStates[paneId]}>
                        <span class="pane-frame-agent-state">
                          <Badge tone={agentBadge(state.agentStates[paneId]).tone} dot>
                            {agentBadge(state.agentStates[paneId]).label}
                          </Badge>
                        </span>
                      </Show>
                      <span class="pane-frame-actions">
                        <button
                          title="Split right"
                          aria-label="Split right"
                          onClick={() => void props.session.split(paneId, 'row')}
                        >
                          <PanelRight size={13} strokeWidth={1.5} />
                        </button>
                        <button
                          title="Split down"
                          aria-label="Split down"
                          onClick={() => void props.session.split(paneId, 'col')}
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
                    <PaneBody session={props.session} pane={pane()!} />
                  </div>
                </div>
              </Show>
            );
          }}
        </For>

        <For each={dividers()}>
          {(d) => (
            <div
              class="grid-divider"
              classList={{ 'is-col': d.dir === 'col' }}
              style={{
                left: pct(d.rect.x),
                top: pct(d.rect.y),
                width: d.dir === 'row' ? undefined : pct(d.rect.w),
                height: d.dir === 'row' ? pct(d.rect.h) : undefined,
              }}
              onPointerDown={(e) => startDrag(e, d.splitId, d.dir, d.splitRect)}
            />
          )}
        </For>
      </div>
    </Show>
  );
}

function PaneBody(props: { session: SessionStore; pane: Pane }) {
  // Solid components don't re-mount when props change identity-compatibly;
  // switch on kind once — a pane never changes kind.
  switch (props.pane.kind) {
    case 'terminal':
      return <Terminal paneId={props.pane.id} />;
    case 'desktop':
      return <Desktop workspaceId={props.pane.workspace_id} />;
    case 'web':
      return (
        <Browser
          url={props.pane.url}
          onUrlChange={(u) => props.session.updatePaneUrl(props.pane.id, u)}
        />
      );
    case 'files':
      return <FileBrowser dir={props.pane.cwd ?? '~'} />;
  }
}

function KindIcon(props: { kind: PaneKind }) {
  switch (props.kind) {
    case 'terminal':
      return <SquareTerminal size={13} strokeWidth={1.5} />;
    case 'desktop':
      return <Monitor size={13} strokeWidth={1.5} />;
    case 'web':
      return <Globe size={13} strokeWidth={1.5} />;
    case 'files':
      return <FolderTree size={13} strokeWidth={1.5} />;
  }
}

// A tab with no panes: offer one of each kind (desktop/web gated on features).
function EmptyTab(props: { session: SessionStore }) {
  const state = props.session.state;
  return (
    <div class="canvas-empty">
      <span>Empty tab — add a pane:</span>
      <div class="canvas-empty-adds">
        <button class="tab-add" onClick={() => void props.session.addPane('terminal')}>
          <SquareTerminal size={14} strokeWidth={1.5} /> Terminal
        </button>
        <Show when={state.features.desktop}>
          <button class="tab-add" onClick={() => void props.session.addPane('desktop')}>
            <Monitor size={14} strokeWidth={1.5} /> Desktop
          </button>
        </Show>
        <Show when={state.features.preview}>
          <button class="tab-add" onClick={() => void props.session.addPane('web')}>
            <Globe size={14} strokeWidth={1.5} /> Web
          </button>
        </Show>
        <button class="tab-add" onClick={() => void props.session.addPane('files')}>
          <FolderTree size={14} strokeWidth={1.5} /> Files
        </button>
      </div>
    </div>
  );
}
