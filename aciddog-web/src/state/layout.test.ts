import { describe, expect, it } from 'vitest';

import type { LayoutNode } from '../api/types';
import { dividerRects, dropZoneAt, layoutLeaves, paneRects, withRatio } from './layout';

const leaf = (id: string): LayoutNode => ({ type: 'leaf', pane_id: id });

// [p1 | [p2 / p3]] — p1 left half; p2 over p3 on the right.
const tree: LayoutNode = {
  type: 'split',
  id: 1,
  dir: 'row',
  ratio: 0.5,
  a: leaf('p1'),
  b: { type: 'split', id: 2, dir: 'col', ratio: 0.25, a: leaf('p2'), b: leaf('p3') },
};

describe('layoutLeaves', () => {
  it('returns leaves depth-first', () => {
    expect(layoutLeaves(tree)).toEqual(['p1', 'p2', 'p3']);
    expect(layoutLeaves(leaf('x'))).toEqual(['x']);
    expect(layoutLeaves(undefined)).toEqual([]);
  });
});

describe('paneRects', () => {
  it('splits fractional space by direction and ratio', () => {
    const rects = paneRects(tree);
    expect(rects.get('p1')).toEqual({ x: 0, y: 0, w: 0.5, h: 1 });
    expect(rects.get('p2')).toEqual({ x: 0.5, y: 0, w: 0.5, h: 0.25 });
    expect(rects.get('p3')).toEqual({ x: 0.5, y: 0.25, w: 0.5, h: 0.75 });
  });

  it('handles a single leaf and an empty tree', () => {
    expect(paneRects(leaf('x')).get('x')).toEqual({ x: 0, y: 0, w: 1, h: 1 });
    expect(paneRects(null).size).toBe(0);
  });
});

describe('dividerRects', () => {
  it('emits one divider per split at the boundary', () => {
    const divs = dividerRects(tree);
    expect(divs).toHaveLength(2);
    const outer = divs.find((d) => d.splitId === 1)!;
    expect(outer.dir).toBe('row');
    expect(outer.rect).toEqual({ x: 0.5, y: 0, w: 0, h: 1 });
    expect(outer.splitRect).toEqual({ x: 0, y: 0, w: 1, h: 1 });
    const inner = divs.find((d) => d.splitId === 2)!;
    expect(inner.dir).toBe('col');
    expect(inner.rect).toEqual({ x: 0.5, y: 0.25, w: 0.5, h: 0 });
    expect(inner.splitRect).toEqual({ x: 0.5, y: 0, w: 0.5, h: 1 });
  });
});

describe('dropZoneAt', () => {
  // p1 occupies {x:0, y:0, w:0.5, h:1}; its center is (0.25, 0.5).
  it('maps each quadrant of a leaf to a split zone with a preview rect', () => {
    expect(dropZoneAt(tree, 0.05, 0.5)).toEqual({
      paneId: 'p1',
      dir: 'row',
      position: 'before',
      previewRect: { x: 0, y: 0, w: 0.25, h: 1 },
    });
    expect(dropZoneAt(tree, 0.45, 0.5)).toEqual({
      paneId: 'p1',
      dir: 'row',
      position: 'after',
      previewRect: { x: 0.25, y: 0, w: 0.25, h: 1 },
    });
    expect(dropZoneAt(tree, 0.25, 0.05)).toEqual({
      paneId: 'p1',
      dir: 'col',
      position: 'before',
      previewRect: { x: 0, y: 0, w: 0.5, h: 0.5 },
    });
    expect(dropZoneAt(tree, 0.25, 0.95)).toEqual({
      paneId: 'p1',
      dir: 'col',
      position: 'after',
      previewRect: { x: 0, y: 0.5, w: 0.5, h: 0.5 },
    });
  });

  it('normalizes to the leaf rect, not the canvas', () => {
    // p2 is {x:0.5, y:0, w:0.5, h:0.25}: a point near its top edge is col/
    // before even though it sits in the canvas's right half.
    expect(dropZoneAt(tree, 0.75, 0.02)).toMatchObject({
      paneId: 'p2',
      dir: 'col',
      position: 'before',
    });
  });

  it('returns null over the excluded pane, outside, or with no tree', () => {
    expect(dropZoneAt(tree, 0.25, 0.5, 'p1')).toBeNull();
    expect(dropZoneAt(tree, 1.5, 0.5)).toBeNull();
    expect(dropZoneAt(null, 0.5, 0.5)).toBeNull();
  });
});

describe('withRatio', () => {
  it('updates only the addressed split, immutably, with clamping', () => {
    const out = withRatio(tree, 2, 0.95);
    expect(out).not.toBe(tree);
    expect((tree as { b: { ratio: number } }).b.ratio).toBe(0.25); // original untouched
    const b = (out as { b: { ratio: number } }).b;
    expect(b.ratio).toBe(0.9);
    expect((out as { ratio: number }).ratio).toBe(0.5);
  });

  it('is a no-op for unknown split ids', () => {
    expect(withRatio(tree, 99, 0.7)).toEqual(tree);
  });
});
