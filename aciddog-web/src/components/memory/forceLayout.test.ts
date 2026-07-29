import { describe, expect, it } from 'vitest';

import {
  boundingBox,
  DEFAULT_FORCES,
  distance,
  FORCE_NODE_LIMIT,
  gridNodes,
  layoutGraph,
  SETTLE_EPSILON,
  seedNodes,
  settle,
  stepSimulation,
  type SimNode,
} from './forceLayout';

const byName = (nodes: SimNode[], name: string) => nodes.find((n) => n.name === name)!;

describe('seedNodes', () => {
  it('is deterministic and never places two nodes on top of each other', () => {
    const names = ['a', 'b', 'c', 'd', 'e', 'f'];
    const first = seedNodes(names);
    const second = seedNodes(names);
    expect(first).toEqual(second);
    for (let i = 0; i < first.length; i++) {
      for (let j = i + 1; j < first.length; j++) {
        expect(distance(first[i], first[j])).toBeGreaterThan(1);
      }
    }
  });
});

describe('stepSimulation', () => {
  it('separates nodes that start exactly coincident', () => {
    const nodes: SimNode[] = ['a', 'b'].map((name) => ({
      name,
      x: 0,
      y: 0,
      vx: 0,
      vy: 0,
      pinned: false,
    }));
    stepSimulation(nodes, []);
    expect(distance(nodes[0], nodes[1])).toBeGreaterThan(0);
    expect(Number.isFinite(nodes[0].x)).toBe(true);
  });

  it('pulls linked nodes closer together than unlinked ones', () => {
    // Four nodes, one link. After settling, the linked pair should sit at
    // roughly the spring length and the unlinked pair further out.
    const names = ['a', 'b', 'c', 'd'];
    const nodes = seedNodes(names);
    settle(nodes, [{ source: 'a', target: 'b' }]);
    const linked = distance(byName(nodes, 'a'), byName(nodes, 'b'));
    const unlinked = distance(byName(nodes, 'c'), byName(nodes, 'd'));
    expect(linked).toBeLessThan(unlinked);
    expect(linked).toBeLessThan(DEFAULT_FORCES.springLength * 1.5);
  });

  it('leaves a pinned node exactly where it was put', () => {
    const nodes = seedNodes(['a', 'b', 'c']);
    const pinned = byName(nodes, 'a');
    pinned.pinned = true;
    pinned.x = 12;
    pinned.y = -34;
    settle(nodes, [{ source: 'a', target: 'b' }]);
    expect(pinned.x).toBe(12);
    expect(pinned.y).toBe(-34);
    // …and the others still moved around it.
    expect(byName(nodes, 'b').x).not.toBe(seedNodes(['a', 'b', 'c'])[1].x);
  });

  it('ignores links naming a node that is not in the graph', () => {
    // An agent can delete a node between two fetches; a dangling link must not
    // throw or produce NaN coordinates.
    const nodes = seedNodes(['a', 'b']);
    stepSimulation(nodes, [
      { source: 'a', target: 'ghost' },
      { source: 'ghost', target: 'phantom' },
      { source: 'a', target: 'a' },
    ]);
    for (const node of nodes) {
      expect(Number.isFinite(node.x)).toBe(true);
      expect(Number.isFinite(node.y)).toBe(true);
    }
  });

  it('settles rather than ringing forever', () => {
    const names = Array.from({ length: 20 }, (_, i) => `n${i}`);
    const links = names.slice(1).map((name, i) => ({ source: names[i], target: name }));
    const nodes = seedNodes(names);
    const steps = settle(nodes, links, 2000);
    expect(steps).toBeLessThan(2000);
    // One more step past rest moves almost nothing.
    expect(stepSimulation(nodes, links)).toBeLessThan(SETTLE_EPSILON * 3);
  });

  it('keeps isolated nodes in the layout instead of flinging them away', () => {
    const nodes = seedNodes(['a', 'b', 'lonely']);
    settle(nodes, [{ source: 'a', target: 'b' }]);
    const lonely = byName(nodes, 'lonely');
    // Gravity holds it in the same neighbourhood as the connected pair.
    expect(Math.hypot(lonely.x, lonely.y)).toBeLessThan(1000);
    expect(nodes).toHaveLength(3);
  });
});

describe('gridNodes', () => {
  it('places every node once, with none overlapping', () => {
    const names = Array.from({ length: 17 }, (_, i) => `n${i}`);
    const nodes = gridNodes(names);
    expect(nodes.map((n) => n.name)).toEqual(names);
    const seen = new Set(nodes.map((n) => `${n.x},${n.y}`));
    expect(seen.size).toBe(names.length);
  });
});

describe('layoutGraph', () => {
  it('runs the force simulation for a small vault', () => {
    const result = layoutGraph(['a', 'b'], [{ source: 'a', target: 'b' }]);
    expect(result.degraded).toBe(false);
    expect(result.nodes).toHaveLength(2);
  });

  it('falls back to a grid past the node limit — and still renders them all', () => {
    const names = Array.from({ length: FORCE_NODE_LIMIT + 1 }, (_, i) => `n${i}`);
    const result = layoutGraph(names, []);
    expect(result.degraded).toBe(true);
    expect(result.nodes).toHaveLength(names.length);
  });
});

describe('boundingBox', () => {
  it('pads the extent of the laid-out nodes', () => {
    const nodes = gridNodes(['a', 'b', 'c', 'd'], 100);
    const box = boundingBox(nodes, 10);
    expect(box.minX).toBeLessThan(Math.min(...nodes.map((n) => n.x)));
    expect(box.maxY).toBeGreaterThan(Math.max(...nodes.map((n) => n.y)));
  });

  it('has a sane extent for an empty vault', () => {
    const box = boundingBox([], 50);
    expect(box.maxX - box.minX).toBe(100);
  });
});
