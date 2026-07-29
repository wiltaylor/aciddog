import { createMemo, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { ArrowLeft, Brain, Crosshair, Plus, RefreshCw, Search, X } from 'lucide-solid';

import { Badge, Button, Empty } from '@forge/ui';
import { memoryGraph, searchMemory, type VaultTarget } from '../../api/client';
import type { MemoryGraph, MemoryNode } from '../../api/types';
import { createToast, ToastHost } from '../taskman/notify';
import NodeInspector from './NodeInspector';
import {
  boundingBox,
  FORCE_NODE_LIMIT,
  layoutGraph,
  SETTLE_EPSILON,
  seedNodes,
  stepSimulation,
  type SimNode,
} from './forceLayout';

/** The vault the viewer is open on, raised by whichever list opened it. */
export interface VaultViewerTarget extends VaultTarget {
  /** Display name (the vault's own name, without the scope prefix). */
  name: string;
  scope: 'global' | 'workspace';
}

const NODE_RADIUS = 22;
const MIN_ZOOM = 0.15;
const MAX_ZOOM = 3;

/**
 * Full-screen graph view of one memory vault: every node, every link, with
 * search, pan/zoom/drag, and an inspector for editing.
 *
 * Mounted by App.tsx as a `.view-layer` **above** `<Settings>`, because the two
 * entry points sit at different layers — Settings → Global vaults is itself an
 * overlay, while Workspace Settings → Vaults lives inside `.app-workspace`.
 * Closing therefore just clears the signal that opened it, leaving whichever
 * layer the user came from exactly as it was.
 */
export default function VaultGraphView(props: { target: VaultViewerTarget; onClose: () => void }) {
  const { notify, toast } = createToast();
  const [graph, setGraph] = createSignal<MemoryGraph | null>(null);
  const [loading, setLoading] = createSignal(true);
  const [error, setError] = createSignal<string | null>(null);
  const [degraded, setDegraded] = createSignal(false);
  const [selected, setSelected] = createSignal<string | null>(null);
  const [creating, setCreating] = createSignal(false);
  const [query, setQuery] = createSignal('');
  const [matches, setMatches] = createSignal<string[]>([]);
  const [searching, setSearching] = createSignal(false);
  const [view, setView] = createSignal({ x: 0, y: 0, k: 1 });

  // Simulation state is plain data, stepped in place; `frame` is what makes the
  // SVG re-render. Putting 300 nodes in a store and mutating them per frame
  // would cost far more than one signal bump.
  let sim: SimNode[] = [];
  // Name → node, rebuilt whenever `sim` is replaced. Edge rendering is
  // per-link per-frame, so a linear scan here would be O(links × nodes) every
  // animation frame.
  let index = new Map<string, SimNode>();
  const [frame, setFrame] = createSignal(0);
  let raf = 0;
  let host: HTMLDivElement | undefined;
  const reindex = () => {
    index = new Map(sim.map((node) => [node.name, node]));
  };

  const nodeNames = createMemo(() => graph()?.nodes.map((node) => node.name) ?? []);
  const links = createMemo(() => graph()?.links ?? []);
  const selectedNode = createMemo<MemoryNode | null>(
    () => graph()?.nodes.find((node) => node.name === selected()) ?? null,
  );
  const matchSet = createMemo(() => new Set(matches()));

  const stopAnimation = () => {
    if (raf) cancelAnimationFrame(raf);
    raf = 0;
  };
  onCleanup(stopAnimation);

  /** Re-energise the simulation — after a drag, or when nodes appear. */
  const animate = (steps = 240) => {
    if (degraded() || typeof requestAnimationFrame !== 'function') return;
    stopAnimation();
    let left = steps;
    const tick = () => {
      const moved = stepSimulation(sim, links());
      setFrame((n) => n + 1);
      raf = moved > SETTLE_EPSILON && --left > 0 ? requestAnimationFrame(tick) : 0;
    };
    raf = requestAnimationFrame(tick);
  };

  /**
   * Fold a fresh fetch into the layout, keeping the positions of nodes that
   * were already on screen so a save doesn't reshuffle the whole picture.
   */
  const applyGraph = (next: MemoryGraph) => {
    const previous = new Map(sim.map((node) => [node.name, node]));
    const names = next.nodes.map((node) => node.name);
    if (previous.size === 0) {
      const laid = layoutGraph(names, next.links);
      sim = laid.nodes;
      reindex();
      setDegraded(laid.degraded);
      setGraph(next);
      setFrame((n) => n + 1);
      fit();
      return;
    }
    const seeded = seedNodes(names);
    let added = false;
    sim = names.map((name, i) => {
      const kept = previous.get(name);
      if (kept) return kept;
      added = true;
      return seeded[i];
    });
    reindex();
    setDegraded(names.length > FORCE_NODE_LIMIT);
    setGraph(next);
    setFrame((n) => n + 1);
    if (added) animate();
  };

  const load = async (announce = false) => {
    setLoading(true);
    try {
      const next = await memoryGraph(props.target);
      applyGraph(next);
      setError(null);
      if (announce) notify('success', 'Reloaded');
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  };
  onMount(() => void load());

  // Selecting a node opens the inspector, which narrows the canvas by ~330px.
  // Without this the transform stays put and the right-hand side of the graph
  // slides out of view — and simply re-fitting on every resize would throw
  // away a pan or zoom the user just made. Shifting by half the delta keeps
  // whatever was centred centred, whoever caused the resize.
  onMount(() => {
    if (!host || typeof ResizeObserver !== 'function') return;
    let last = { width: host.clientWidth, height: host.clientHeight };
    const observer = new ResizeObserver(() => {
      if (!host) return;
      const next = { width: host.clientWidth, height: host.clientHeight };
      const dx = (next.width - last.width) / 2;
      const dy = (next.height - last.height) / 2;
      last = next;
      if (dx === 0 && dy === 0) return;
      setView((current) => ({ k: current.k, x: current.x + dx, y: current.y + dy }));
    });
    observer.observe(host);
    onCleanup(() => observer.disconnect());
  });

  /** Frame the whole graph in the viewport. */
  const fit = () => {
    if (!host) return;
    const box = boundingBox(sim);
    const width = host.clientWidth || 800;
    const height = host.clientHeight || 600;
    const k = Math.min(
      MAX_ZOOM,
      Math.max(MIN_ZOOM, Math.min(width / (box.maxX - box.minX), height / (box.maxY - box.minY))),
    );
    setView({
      k,
      x: width / 2 - ((box.minX + box.maxX) / 2) * k,
      y: height / 2 - ((box.minY + box.maxY) / 2) * k,
    });
  };

  /** Centre the viewport on one node without changing the zoom. */
  const centreOn = (name: string) => {
    const node = index.get(name);
    if (!node || !host) return;
    const current = view();
    setView({
      k: current.k,
      x: host.clientWidth / 2 - node.x * current.k,
      y: host.clientHeight / 2 - node.y * current.k,
    });
  };

  const runSearch = async () => {
    const q = query().trim();
    if (!q) {
      setMatches([]);
      return;
    }
    setSearching(true);
    try {
      // The daemon's hybrid search, not a substring filter — lexical FTS5 plus
      // the local vectors is the whole point of a vault. Hits are highlighted
      // and the best one centred; nothing is hidden, so the graph keeps its
      // context.
      const hits = await searchMemory(props.target, q, 25);
      const names = hits.map((hit) => hit.node.name);
      setMatches(names);
      if (names.length === 0) notify('danger', `Nothing matched "${q}"`);
      else centreOn(names[0]);
    } catch (e) {
      notify('danger', `Search: ${e instanceof Error ? e.message : String(e)}`);
    } finally {
      setSearching(false);
    }
  };

  const startNewNode = () => {
    setSelected(null);
    setCreating(true);
  };

  const afterWrite = (name: string) => {
    setCreating(false);
    setSelected(name);
    void load();
  };

  /* --- pan / zoom / drag ------------------------------------------------- */

  // Screen → graph coordinates, so a wheel zoom keeps the point under the
  // cursor fixed and a drag follows the pointer at any zoom level.
  const toGraph = (clientX: number, clientY: number) => {
    const rect = host!.getBoundingClientRect();
    const current = view();
    return {
      x: (clientX - rect.left - current.x) / current.k,
      y: (clientY - rect.top - current.y) / current.k,
    };
  };

  const onWheel = (event: WheelEvent) => {
    event.preventDefault();
    const current = view();
    const k = Math.min(
      MAX_ZOOM,
      Math.max(MIN_ZOOM, current.k * (event.deltaY < 0 ? 1.12 : 1 / 1.12)),
    );
    const rect = host!.getBoundingClientRect();
    const px = event.clientX - rect.left;
    const py = event.clientY - rect.top;
    setView({
      k,
      x: px - ((px - current.x) / current.k) * k,
      y: py - ((py - current.y) / current.k) * k,
    });
  };

  let dragging: {
    node: SimNode | null;
    startX: number;
    startY: number;
    viewX: number;
    viewY: number;
  } | null = null;

  const onPointerDown = (event: PointerEvent, node: SimNode | null) => {
    if (event.button !== 0) return;
    event.stopPropagation();
    (event.currentTarget as Element).setPointerCapture?.(event.pointerId);
    const current = view();
    dragging = {
      node,
      startX: event.clientX,
      startY: event.clientY,
      viewX: current.x,
      viewY: current.y,
    };
    if (node) node.pinned = true;
  };

  const onPointerMove = (event: PointerEvent) => {
    if (!dragging) return;
    if (dragging.node) {
      const point = toGraph(event.clientX, event.clientY);
      dragging.node.x = point.x;
      dragging.node.y = point.y;
      dragging.node.vx = 0;
      dragging.node.vy = 0;
      setFrame((n) => n + 1);
    } else {
      setView({
        k: view().k,
        x: dragging.viewX + (event.clientX - dragging.startX),
        y: dragging.viewY + (event.clientY - dragging.startY),
      });
    }
  };

  const onPointerUp = () => {
    // Dragged nodes stay pinned: the user just told us where they belong.
    if (dragging?.node) animate();
    dragging = null;
  };

  const unpinAll = () => {
    for (const node of sim) node.pinned = false;
    animate();
  };

  /* --- rendering --------------------------------------------------------- */

  // `frame()` is read inside every position-derived expression: the simulation
  // mutates plain objects, so the signal bump is what tells Solid to update
  // the attributes (and only the attributes — no element is recreated).
  const positioned = () => {
    frame();
    return sim;
  };
  const nodeTransform = (node: SimNode) => {
    frame();
    return `translate(${node.x},${node.y})`;
  };
  /** Endpoints for one edge, stopped short of the target circle so the
   *  arrowhead sits outside it. `null` while either end is missing — a
   *  concurrent agent write can delete a node between two fetches. */
  const edgeGeometry = (source: string, target: string) => {
    frame();
    const a = index.get(source);
    const b = index.get(target);
    if (!a || !b || a === b) return null;
    const dx = b.x - a.x;
    const dy = b.y - a.y;
    const d = Math.hypot(dx, dy) || 1;
    return {
      x1: a.x,
      y1: a.y,
      x2: b.x - (dx / d) * (NODE_RADIUS + 6),
      y2: b.y - (dy / d) * (NODE_RADIUS + 6),
    };
  };

  return (
    <div class="vault-graph-view">
      <div class="settings-topbar">
        <button
          class="ftopbar-icon-btn"
          title="Back"
          aria-label="Close vault viewer"
          onClick={() => props.onClose()}
        >
          <ArrowLeft size={16} strokeWidth={1.5} />
        </button>
        <h1>
          <Brain size={18} strokeWidth={1.5} /> {props.target.name}
        </h1>
        <Badge tone="neutral">{props.target.scope}</Badge>
        <Show when={graph()}>
          {(g) => (
            <span class="vault-graph-counts">
              {g().nodes.length} node{g().nodes.length === 1 ? '' : 's'} · {g().links.length} link
              {g().links.length === 1 ? '' : 's'}
            </span>
          )}
        </Show>
        <form
          class="vault-graph-search"
          onSubmit={(event) => {
            event.preventDefault();
            void runSearch();
          }}
        >
          <Search size={14} strokeWidth={1.5} />
          <input
            class="ws-add-input"
            placeholder="Search this vault…"
            value={query()}
            onInput={(event) => setQuery(event.currentTarget.value)}
          />
          <Button type="submit" size="sm" variant="ghost" disabled={searching() || !query().trim()}>
            Search
          </Button>
          <Show when={matches().length > 0}>
            <Badge tone="info">{matches().length} matched</Badge>
            <button
              class="ftopbar-icon-btn"
              title="Clear search"
              aria-label="Clear search"
              onClick={() => {
                setQuery('');
                setMatches([]);
              }}
            >
              <X size={14} strokeWidth={1.5} />
            </button>
          </Show>
        </form>
        <div class="vault-graph-tools">
          <Button size="sm" variant="secondary" onClick={startNewNode}>
            <Plus size={13} /> New node
          </Button>
          <Button size="sm" variant="ghost" onClick={fit} title="Fit the graph to the viewport">
            <Crosshair size={13} /> Fit
          </Button>
          <Button size="sm" variant="ghost" onClick={unpinAll} title="Release dragged nodes">
            Unpin
          </Button>
          <Button size="sm" variant="ghost" disabled={loading()} onClick={() => void load(true)}>
            <RefreshCw size={13} /> Reload
          </Button>
        </div>
      </div>

      <Show when={error()}>
        <div class="main-error">
          <span>{error()}</span>
        </div>
      </Show>
      <Show when={degraded()}>
        <div class="vault-graph-notice">
          This vault has more than {FORCE_NODE_LIMIT} nodes, so it is laid out on a grid instead of
          being force-directed. Every node and link is still shown.
        </div>
      </Show>

      <div class="vault-graph-body">
        <div
          class="vault-graph-canvas"
          ref={host}
          onWheel={onWheel}
          onPointerDown={(event) => onPointerDown(event, null)}
          onPointerMove={onPointerMove}
          onPointerUp={onPointerUp}
          onPointerLeave={onPointerUp}
        >
          <Show
            when={!loading() || graph()}
            fallback={<div class="vault-graph-placeholder">Loading the vault…</div>}
          >
            <Show
              when={nodeNames().length > 0}
              fallback={
                <div class="vault-graph-placeholder">
                  <Empty
                    title="This vault is empty"
                    action={
                      <Button size="sm" variant="secondary" onClick={startNewNode}>
                        <Plus size={13} /> Create the first node
                      </Button>
                    }
                  >
                    Nothing has been remembered here yet.
                  </Empty>
                </div>
              }
            >
              <svg class="vault-graph-svg" width="100%" height="100%">
                <defs>
                  <marker
                    id="vault-arrow"
                    viewBox="0 0 10 10"
                    refX="9"
                    refY="5"
                    markerWidth="7"
                    markerHeight="7"
                    orient="auto-start-reverse"
                  >
                    <path d="M 0 0 L 10 5 L 0 10 z" class="vault-arrow-head" />
                  </marker>
                </defs>
                <g transform={`translate(${view().x},${view().y}) scale(${view().k})`}>
                  <For each={links()}>
                    {(link) => (
                      <Show when={edgeGeometry(link.source, link.target)}>
                        {(geometry) => (
                          <g
                            class="vault-edge"
                            classList={{
                              'is-active': selected() === link.source || selected() === link.target,
                            }}
                          >
                            <line
                              x1={geometry().x1}
                              y1={geometry().y1}
                              x2={geometry().x2}
                              y2={geometry().y2}
                              marker-end="url(#vault-arrow)"
                            />
                            <Show when={view().k > 0.55}>
                              <text
                                class="vault-edge-label"
                                x={(geometry().x1 + geometry().x2) / 2}
                                y={(geometry().y1 + geometry().y2) / 2 - 4}
                                text-anchor="middle"
                              >
                                {link.relation}
                              </text>
                            </Show>
                          </g>
                        )}
                      </Show>
                    )}
                  </For>
                  <For each={positioned()}>
                    {(node) => (
                      <g
                        class="vault-node"
                        classList={{
                          'is-selected': selected() === node.name,
                          'is-match': matchSet().has(node.name),
                          'is-pinned': node.pinned,
                        }}
                        transform={nodeTransform(node)}
                        onPointerDown={(event) => onPointerDown(event, node)}
                        onClick={(event) => {
                          event.stopPropagation();
                          setCreating(false);
                          setSelected(node.name);
                        }}
                      >
                        <circle r={NODE_RADIUS} />
                        <text class="vault-node-label" y={NODE_RADIUS + 15} text-anchor="middle">
                          {node.name.length > 26 ? `${node.name.slice(0, 25)}…` : node.name}
                        </text>
                      </g>
                    )}
                  </For>
                </g>
              </svg>
            </Show>
          </Show>
        </div>

        <Show when={creating() || selectedNode()}>
          <NodeInspector
            target={props.target}
            node={creating() ? null : selectedNode()}
            links={links()}
            nodeNames={nodeNames()}
            onSaved={afterWrite}
            onDeleted={() => {
              setSelected(null);
              setCreating(false);
              void load();
            }}
            onClose={() => {
              setSelected(null);
              setCreating(false);
            }}
            notify={notify}
          />
        </Show>
      </div>
      <ToastHost toast={toast} />
    </div>
  );
}
