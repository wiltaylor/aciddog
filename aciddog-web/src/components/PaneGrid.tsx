import { createMemo, For, Show, type JSX } from 'solid-js';
import { Portal } from 'solid-js/web';
import {
  Bot,
  FolderTree,
  Globe,
  Maximize2,
  Monitor,
  PanelBottom,
  PanelRight,
  SquareTerminal,
  X,
} from 'lucide-solid';

import { Badge } from '@forge/ui';
import { clearWorkspaceAgentAuth } from '../api/client';
import type { Pane, PaneKind } from '../api/types';
import type { SessionStore } from '../state/session';
import { agentBadge, displayPaneId, paneTitle } from '../state/session';
import { dividerRects, dropZoneAt, layoutLeaves, paneRects, type Rect } from '../state/layout';
import { useIsMobile } from '../state/mobile';
import {
  dragPos,
  dropTarget,
  paneDrag,
  setDragPos,
  setDropTarget,
  setPaneDrag,
} from '../state/paneDrag';
import Terminal, { fitTerminal } from './Terminal';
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

  // Drag a pane by its header: same pointer-capture pattern as the dividers,
  // which keeps pointermove flowing even over iframe/VNC/xterm bodies (they
  // never see the events); drop targets are hit-tested by coordinates.
  const startPaneDrag = (e: PointerEvent, paneId: string) => {
    if (e.button !== 0 || isMobile()) return;
    // Leave the action buttons and InlineEdit alone; label clicks still work
    // because the drag only starts past the movement threshold.
    if ((e.target as HTMLElement).closest('button, input')) return;
    const el = e.currentTarget as HTMLElement;
    const pointerId = e.pointerId;
    const startX = e.clientX;
    const startY = e.clientY;
    let dragging = false;

    const cleanup = () => {
      window.removeEventListener('pointermove', move);
      window.removeEventListener('pointerup', up);
      window.removeEventListener('pointercancel', cancel);
      document.removeEventListener('keydown', onKey);
      if (dragging) {
        document.body.classList.remove('pane-dragging');
        setPaneDrag(null);
        setDropTarget(null);
      }
    };
    const onKey = (ev: KeyboardEvent) => {
      if (ev.key === 'Escape') cleanup();
    };

    const move = (ev: PointerEvent) => {
      if (!dragging) {
        if (Math.hypot(ev.clientX - startX, ev.clientY - startY) <= 5) return;
        dragging = true;
        // Capture only once the drag is real: capturing at pointerdown would
        // retarget the compatibility mouse events too, breaking InlineEdit's
        // double-click rename on the header label.
        el.setPointerCapture(pointerId);
        const p = state.panes.find((pp) => pp.id === paneId);
        setPaneDrag({
          paneId,
          fromTabId: props.tabId,
          title: paneTitle(state, paneId),
          kind: p?.kind ?? 'terminal',
        });
        document.body.classList.add('pane-dragging');
      }
      setDragPos({ x: ev.clientX, y: ev.clientY });

      // Pointer capture pins ev.target to the header — hit-test by point.
      // The ghost and preview overlays are pointer-events:none, so they never
      // shadow the element under the cursor.
      const hit = document.elementFromPoint(ev.clientX, ev.clientY);
      const tabEl = hit?.closest('[data-drop-tab]');
      if (tabEl) {
        const tabId = tabEl.getAttribute('data-drop-tab')!;
        // Dropping on the pane's own tab is a no-op — show no target.
        setDropTarget(tabId === props.tabId ? null : { type: 'tab', tabId });
        return;
      }
      if (hit?.closest('[data-drop-new-tab]')) {
        setDropTarget({ type: 'new-tab' });
        return;
      }
      if (canvasEl) {
        const c = canvasEl.getBoundingClientRect();
        if (
          ev.clientX >= c.left &&
          ev.clientX < c.right &&
          ev.clientY >= c.top &&
          ev.clientY < c.bottom
        ) {
          const zone = dropZoneAt(
            layout(),
            (ev.clientX - c.left) / c.width,
            (ev.clientY - c.top) / c.height,
            paneId,
          );
          setDropTarget(zone ? { type: 'pane', tabId: props.tabId, ...zone } : null);
          return;
        }
      }
      setDropTarget(null);
    };

    const up = () => {
      const t = dropTarget();
      const dropped = dragging;
      cleanup();
      if (!dropped || !t) return; // plain click or cancelled drop
      if (t.type === 'pane') {
        void props.session.movePaneTo(paneId, {
          toTabId: t.tabId,
          target: { paneId: t.paneId, dir: t.dir, position: t.position },
        });
      } else if (t.type === 'tab') {
        void props.session.movePaneTo(paneId, { toTabId: t.tabId });
      } else {
        void props.session.movePaneTo(paneId, {});
      }
    };
    const cancel = () => cleanup();

    // Window-level listeners: before the threshold there is no capture, so a
    // fast pointer can leave the header without ending the armed state.
    window.addEventListener('pointermove', move);
    window.addEventListener('pointerup', up);
    window.addEventListener('pointercancel', cancel);
    document.addEventListener('keydown', onKey);
  };

  // This tab's quadrant drop preview (other mounted grids ignore the signal).
  const panePreview = () => {
    const t = dropTarget();
    return t && t.type === 'pane' && t.tabId === props.tabId ? t : null;
  };
  // The cursor ghost belongs to the grid the drag started in.
  const ghost = () => {
    const d = paneDrag();
    return d && d.fromTabId === props.tabId ? d : null;
  };

  return (
    <Show when={leafIds().length > 0} fallback={<EmptyTab session={props.session} />}>
      <div class="pane-canvas" ref={canvasEl}>
        <For each={leafIds()}>
          {(paneId) => {
            const pane = () => state.panes.find((p) => p.id === paneId);
            const rect = () => rects().get(paneId);
            const mobileShown = () => displayPaneId(state) === paneId;
            // Bind pane+rect through Show's callback form rather than
            // asserting them below. A pane can vanish under a mounted leaf
            // (its agent exited, or a chat closing reaped the instance), and
            // a child's own reactive read — Terminal's paneId — can run
            // before Show disposes the subtree.
            const shown = () => {
              const p = pane();
              const r = rect();
              return p && r ? { pane: p, rect: r } : undefined;
            };
            return (
              <Show when={shown()}>
                {(leaf) => (
                  <div
                    class="pane-box"
                    data-pane={paneId}
                    style={
                      isMobile()
                        ? { ...fillStyle, display: mobileShown() ? undefined : 'none' }
                        : boxStyle(leaf().rect)
                    }
                  >
                    <div
                      class="pane-frame"
                      classList={{ 'is-focused': isActive(paneId) }}
                      onMouseDown={() => props.session.setActivePane(paneId)}
                      onFocusIn={() => props.session.setActivePane(paneId)}
                    >
                      <div class="pane-frame-head" onPointerDown={(e) => startPaneDrag(e, paneId)}>
                        <span class="pane-frame-kind">
                          <Show
                            when={leaf().pane.agent}
                            fallback={<KindIcon kind={leaf().pane.kind} />}
                          >
                            <Bot size={13} strokeWidth={1.5} />
                          </Show>
                        </span>
                        <InlineEdit
                          class="pane-frame-label"
                          value={paneTitle(state, paneId)}
                          onRename={(title) => void props.session.renamePane(paneId, title)}
                        />
                        <Show when={leaf().pane.agent}>
                          <span class="pane-frame-agent-meta col-mono" title="harness">
                            {leaf().pane.agent}
                          </span>
                          <Show when={leaf().pane.agent_model}>
                            <span class="pane-frame-agent-meta col-mono" title="model">
                              {leaf().pane.agent_model}
                            </span>
                          </Show>
                          <Show when={leaf().pane.agent_subscription}>
                            <span
                              class="pane-frame-agent-meta col-mono"
                              title="subscription account"
                            >
                              {leaf().pane.agent_subscription}
                            </span>
                          </Show>
                        </Show>
                        <Show when={leaf().pane.agent && state.agentStates[paneId]}>
                          <span class="pane-frame-agent-state">
                            <Badge tone={agentBadge(state.agentStates[paneId]).tone} dot>
                              {agentBadge(state.agentStates[paneId]).label}
                            </Badge>
                            {/* Latched on a failed provider login. Typing in
                                an attached pane clears it too, but a headless
                                agent shown here has no keyboard of its own. */}
                            <Show
                              when={
                                state.agentStates[paneId] === 'auth' &&
                                leaf().pane.agent_session_pid
                              }
                            >
                              <button
                                class="pane-frame-auth-clear"
                                title="Clear the login warning once the harness can authenticate again"
                                onClick={() =>
                                  void clearWorkspaceAgentAuth(
                                    leaf().pane.workspace_id,
                                    leaf().pane.agent_session_pid!,
                                  )
                                }
                              >
                                Logged in
                              </button>
                            </Show>
                          </span>
                        </Show>
                        <span class="pane-frame-actions">
                          <Show when={leaf().pane.kind === 'terminal'}>
                            <button
                              title="Fit terminal to pane (force PTY resize)"
                              aria-label="Fit terminal to pane"
                              onClick={() => fitTerminal(paneId)}
                            >
                              <Maximize2 size={13} strokeWidth={1.5} />
                            </button>
                          </Show>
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
                      <PaneBody session={props.session} pane={leaf().pane} />
                    </div>
                  </div>
                )}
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

        <Show when={panePreview()}>
          <div class="drop-preview" style={boxStyle(panePreview()!.previewRect)} />
        </Show>
        <Show when={ghost()}>
          <Portal>
            <div class="drag-ghost" style={{ left: `${dragPos().x}px`, top: `${dragPos().y}px` }}>
              <KindIcon kind={ghost()!.kind} />
              <span>{ghost()!.title}</span>
            </div>
          </Portal>
        </Show>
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
