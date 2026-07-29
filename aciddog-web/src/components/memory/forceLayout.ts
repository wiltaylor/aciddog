// A small force-directed layout for the memory-vault graph view.
//
// Hand-rolled rather than pulling in d3-force or cytoscape: the project keeps
// its dependency list tight and this needs exactly three forces. Pure and
// deterministic — no Math.random, no DOM — so the maths is unit-tested on its
// own and two people looking at the same vault see the same picture.
//
// The model is the usual one: every pair of nodes repels (inverse-square),
// every link is a spring toward `springLength`, and a weak pull toward the
// origin keeps disconnected components from drifting apart forever. Velocities
// are damped each step, so the system settles instead of ringing.

export interface SimNode {
  name: string;
  x: number;
  y: number;
  vx: number;
  vy: number;
  /** Dragged nodes are pinned: forces still apply to others, not to them. */
  pinned: boolean;
}

export interface SimLink {
  source: string;
  target: string;
}

export interface ForceOptions {
  repulsion: number;
  springStrength: number;
  springLength: number;
  gravity: number;
  damping: number;
  /** Per-axis velocity ceiling; stops a dense cluster exploding on step 1. */
  maxSpeed: number;
}

export const DEFAULT_FORCES: ForceOptions = {
  repulsion: 9000,
  springStrength: 0.05,
  springLength: 140,
  gravity: 0.015,
  damping: 0.82,
  maxSpeed: 40,
};

/**
 * Above this many nodes the O(n²) repulsion pass costs more per frame than the
 * result is worth, so the view lays the graph out on a grid instead and says
 * so. Everything is still rendered — nothing is truncated.
 */
export const FORCE_NODE_LIMIT = 300;

/** Total movement below which the simulation is considered settled. */
export const SETTLE_EPSILON = 0.4;

const GOLDEN_ANGLE = Math.PI * (3 - Math.sqrt(5));

/**
 * Deterministic starting positions: a phyllotaxis spiral, which spreads points
 * evenly with no two coincident and no random seed to remember.
 */
export function seedNodes(names: readonly string[], spread = 55): SimNode[] {
  return names.map((name, i) => {
    const radius = spread * Math.sqrt(i + 0.5);
    return {
      name,
      x: radius * Math.cos(i * GOLDEN_ANGLE),
      y: radius * Math.sin(i * GOLDEN_ANGLE),
      vx: 0,
      vy: 0,
      pinned: false,
    };
  });
}

/**
 * The cheap layout used past {@link FORCE_NODE_LIMIT}: a stable alphabetical
 * grid. Not pretty, but it renders every node and costs one pass.
 */
export function gridNodes(names: readonly string[], spacing = 190): SimNode[] {
  const columns = Math.max(1, Math.ceil(Math.sqrt(names.length)));
  return names.map((name, i) => ({
    name,
    x: (i % columns) * spacing - ((columns - 1) * spacing) / 2,
    y: Math.floor(i / columns) * spacing,
    vx: 0,
    vy: 0,
    pinned: false,
  }));
}

/**
 * Advance the simulation one step, in place. Returns the total distance moved,
 * which the caller watches to decide when to stop animating.
 *
 * Links naming a node that isn't in `nodes` are ignored rather than throwing —
 * a concurrent agent write can delete a node between two fetches.
 */
export function stepSimulation(
  nodes: SimNode[],
  links: readonly SimLink[],
  options: ForceOptions = DEFAULT_FORCES,
): number {
  const fx = new Float64Array(nodes.length);
  const fy = new Float64Array(nodes.length);

  for (let i = 0; i < nodes.length; i++) {
    for (let j = i + 1; j < nodes.length; j++) {
      let dx = nodes[i].x - nodes[j].x;
      let dy = nodes[i].y - nodes[j].y;
      let d2 = dx * dx + dy * dy;
      if (d2 < 1e-6) {
        // Exactly coincident: nudge along a deterministic axis so the pair
        // separates the same way on every run instead of dividing by zero.
        dx = (i - j) % 2 === 0 ? 0.5 : -0.5;
        dy = 0.35;
        d2 = dx * dx + dy * dy;
      }
      const d = Math.sqrt(d2);
      const force = options.repulsion / d2;
      const ux = (dx / d) * force;
      const uy = (dy / d) * force;
      fx[i] += ux;
      fy[i] += uy;
      fx[j] -= ux;
      fy[j] -= uy;
    }
    fx[i] -= nodes[i].x * options.gravity;
    fy[i] -= nodes[i].y * options.gravity;
  }

  const index = new Map(nodes.map((node, i) => [node.name, i]));
  for (const link of links) {
    const a = index.get(link.source);
    const b = index.get(link.target);
    if (a === undefined || b === undefined || a === b) continue;
    const dx = nodes[b].x - nodes[a].x;
    const dy = nodes[b].y - nodes[a].y;
    const d = Math.sqrt(dx * dx + dy * dy) || 1e-3;
    const force = options.springStrength * (d - options.springLength);
    const ux = (dx / d) * force;
    const uy = (dy / d) * force;
    fx[a] += ux;
    fy[a] += uy;
    fx[b] -= ux;
    fy[b] -= uy;
  }

  let moved = 0;
  for (let i = 0; i < nodes.length; i++) {
    const node = nodes[i];
    if (node.pinned) {
      node.vx = 0;
      node.vy = 0;
      continue;
    }
    node.vx = clamp((node.vx + fx[i]) * options.damping, options.maxSpeed);
    node.vy = clamp((node.vy + fy[i]) * options.damping, options.maxSpeed);
    node.x += node.vx;
    node.y += node.vy;
    moved += Math.abs(node.vx) + Math.abs(node.vy);
  }
  return moved;
}

function clamp(value: number, limit: number): number {
  return value > limit ? limit : value < -limit ? -limit : value;
}

/**
 * Run the simulation to rest (or to `maxSteps`) and report how many steps it
 * took. Used by the view for its initial layout and by the tests.
 */
export function settle(
  nodes: SimNode[],
  links: readonly SimLink[],
  maxSteps = 400,
  options: ForceOptions = DEFAULT_FORCES,
): number {
  for (let step = 1; step <= maxSteps; step++) {
    if (stepSimulation(nodes, links, options) < SETTLE_EPSILON) return step;
  }
  return maxSteps;
}

export interface Box {
  minX: number;
  minY: number;
  maxX: number;
  maxY: number;
}

/** The extent of a laid-out graph, padded, for fitting it into a viewport. */
export function boundingBox(nodes: readonly SimNode[], padding = 80): Box {
  if (nodes.length === 0) {
    return { minX: -padding, minY: -padding, maxX: padding, maxY: padding };
  }
  let minX = Infinity;
  let minY = Infinity;
  let maxX = -Infinity;
  let maxY = -Infinity;
  for (const node of nodes) {
    if (node.x < minX) minX = node.x;
    if (node.y < minY) minY = node.y;
    if (node.x > maxX) maxX = node.x;
    if (node.y > maxY) maxY = node.y;
  }
  return {
    minX: minX - padding,
    minY: minY - padding,
    maxX: maxX + padding,
    maxY: maxY + padding,
  };
}

export function distance(a: SimNode, b: SimNode): number {
  return Math.hypot(a.x - b.x, a.y - b.y);
}

/**
 * Lay a vault out from scratch: force-directed while the graph is small enough,
 * a plain grid past {@link FORCE_NODE_LIMIT}. `degraded` is what the view
 * surfaces as a notice — the alternative would be silently dropping nodes.
 */
export function layoutGraph(
  names: readonly string[],
  links: readonly SimLink[],
): { nodes: SimNode[]; degraded: boolean } {
  if (names.length > FORCE_NODE_LIMIT) {
    return { nodes: gridNodes(names), degraded: true };
  }
  const nodes = seedNodes(names);
  settle(nodes, links);
  return { nodes, degraded: false };
}
