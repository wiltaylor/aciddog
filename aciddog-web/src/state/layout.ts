// Pure helpers over the server-owned split tree (see bridge/src/sessions/
// layout.rs). The grid renders panes flat — stable-keyed leaves positioned by
// fractional rects — so a tree refetch never remounts an xterm/VNC/iframe.

import type { LayoutNode, SplitDir } from '../api/types';

export interface Rect {
  x: number; // fractions of the canvas, 0..1
  y: number;
  w: number;
  h: number;
}

// Leaf pane ids, depth-first (a before b) — the render order.
export function layoutLeaves(node: LayoutNode | undefined | null): string[] {
  if (!node) return [];
  if (node.type === 'leaf') return [node.pane_id];
  return [...layoutLeaves(node.a), ...layoutLeaves(node.b)];
}

// Fractional rect per leaf pane.
export function paneRects(node: LayoutNode | undefined | null): Map<string, Rect> {
  const out = new Map<string, Rect>();
  if (node) walkRects(node, { x: 0, y: 0, w: 1, h: 1 }, out);
  return out;
}

function splitRect(rect: Rect, dir: SplitDir, ratio: number): [Rect, Rect] {
  if (dir === 'row') {
    const w = rect.w * ratio;
    return [
      { ...rect, w },
      { ...rect, x: rect.x + w, w: rect.w - w },
    ];
  }
  const h = rect.h * ratio;
  return [
    { ...rect, h },
    { ...rect, y: rect.y + h, h: rect.h - h },
  ];
}

function walkRects(node: LayoutNode, rect: Rect, out: Map<string, Rect>) {
  if (node.type === 'leaf') {
    out.set(node.pane_id, rect);
    return;
  }
  const [a, b] = splitRect(rect, node.dir, node.ratio);
  walkRects(node.a, a, out);
  walkRects(node.b, b, out);
}

// One draggable divider per split: the boundary line's rect plus the split's
// own rect (needed to convert a drag position back into a ratio).
export interface DividerSpec {
  splitId: number;
  dir: SplitDir;
  rect: Rect; // zero-thickness line at the boundary; CSS gives it a hit area
  splitRect: Rect;
}

export function dividerRects(node: LayoutNode | undefined | null): DividerSpec[] {
  const out: DividerSpec[] = [];
  if (node) walkDividers(node, { x: 0, y: 0, w: 1, h: 1 }, out);
  return out;
}

function walkDividers(node: LayoutNode, rect: Rect, out: DividerSpec[]) {
  if (node.type === 'leaf') return;
  const [a, b] = splitRect(rect, node.dir, node.ratio);
  out.push({
    splitId: node.id,
    dir: node.dir,
    rect:
      node.dir === 'row'
        ? { x: b.x, y: rect.y, w: 0, h: rect.h }
        : { x: rect.x, y: b.y, w: rect.w, h: 0 },
    splitRect: rect,
  });
  walkDividers(node.a, a, out);
  walkDividers(node.b, b, out);
}

// Immutable ratio update for the optimistic drag preview.
export function withRatio(node: LayoutNode, splitId: number, ratio: number): LayoutNode {
  if (node.type === 'leaf') return node;
  if (node.id === splitId) {
    return { ...node, ratio: Math.min(0.9, Math.max(0.1, ratio)) };
  }
  return { ...node, a: withRatio(node.a, splitId, ratio), b: withRatio(node.b, splitId, ratio) };
}
