// Shared pane drag-and-drop state. PaneGrid (drag source + hit testing) and
// TabStrip (drop-target highlights) are sibling components, so the drag lives
// in module-scope signals (precedent: mobile.ts — there is one app instance).
// TabStrip handles no pointer events: PaneGrid's captured pointermove does all
// hit testing via elementFromPoint and these signals only drive rendering.

import { createSignal } from 'solid-js';

import type { PaneKind, SplitDir, SplitPosition } from '../api/types';
import type { Rect } from './layout';

export interface PaneDrag {
  paneId: string;
  fromTabId: string;
  title: string;
  kind: PaneKind;
}

export type DropTarget =
  // Split an existing pane in the drag's own tab (quadrant drop).
  | {
      type: 'pane';
      tabId: string;
      paneId: string;
      dir: SplitDir;
      position: SplitPosition;
      previewRect: Rect;
    }
  // Send to another tab in the strip.
  | { type: 'tab'; tabId: string }
  // Send to a fresh tab (the strip's + button).
  | { type: 'new-tab' };

export const [paneDrag, setPaneDrag] = createSignal<PaneDrag | null>(null);
export const [dropTarget, setDropTarget] = createSignal<DropTarget | null>(null);
// Cursor position for the drag ghost (viewport px).
export const [dragPos, setDragPos] = createSignal({ x: 0, y: 0 });
