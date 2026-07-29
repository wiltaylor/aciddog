import { createEffect, createMemo, createRoot } from 'solid-js';
import { beforeEach, describe, expect, it, vi } from 'vitest';

import {
  createSessionStore,
  displayPaneId,
  paneTitle,
  tabPanes,
  type SessionState,
} from './session';
import { createValueEffect } from './props';
import type { BridgeState, LayoutNode, Pane } from '../api/types';

const pane = (id: string, over: Partial<Pane> = {}): Pane => ({
  id,
  workspace_id: 'ws1',
  tab_id: 't1',
  kind: 'terminal',
  title: 'bash',
  ...over,
});

const row = (a: string, b: string, id = 1): LayoutNode => ({
  type: 'split',
  id,
  dir: 'row',
  ratio: 0.5,
  a: { type: 'leaf', pane_id: a },
  b: { type: 'leaf', pane_id: b },
});

const baseState = (over: Partial<SessionState> = {}): SessionState => ({
  connected: true,
  loading: false,
  error: null,
  workspaces: [],
  tabs: [],
  panes: [],
  layouts: {},
  activeWorkspaceId: null,
  activeTabId: null,
  activePaneId: null,
  highlightPaneId: null,
  externalUrl: null,
  agentStates: {},
  agentViews: {},
  features: { desktop: false, preview: false },
  apiGrantsEnforced: true,
  previewDefaultUrl: '',
  tunnelUrl: '',
  ...over,
});

const twoPaneState = (over: Partial<SessionState> = {}): SessionState =>
  baseState({
    workspaces: [
      {
        id: 'ws1',
        number: 1,
        name: 'main',
        root: '/home/user',
        repos: [],
        packages: [],
        tests: [],
        crons: [],
        leaders: [],
      },
    ],
    tabs: [{ id: 't1', workspace_id: 'ws1', name: 'shell', focused_pane_id: 'p1' }],
    panes: [pane('p1'), pane('p2', { kind: 'web', title: 'docs', url: 'http://d' })],
    layouts: { t1: row('p1', 'p2') },
    activeWorkspaceId: 'ws1',
    activeTabId: 't1',
    ...over,
  });

describe('displayPaneId', () => {
  it('prefers the selected pane when it is still in the active tab', () => {
    expect(displayPaneId(twoPaneState({ activePaneId: 'p2' }))).toBe('p2');
  });

  it('falls back to the server focus hint when the selection left the tab', () => {
    expect(displayPaneId(twoPaneState({ activePaneId: 'p9' }))).toBe('p1');
  });

  it('falls back to the first leaf, then null', () => {
    const noHint = twoPaneState();
    noHint.tabs = [{ id: 't1', workspace_id: 'ws1', name: 'shell' }];
    expect(displayPaneId(noHint)).toBe('p1');
    expect(displayPaneId(baseState())).toBeNull();
  });
});

describe('pane selectors', () => {
  it('paneTitle prefers the title, else the id', () => {
    const state = twoPaneState();
    state.panes = [pane('p1', { title: 'build' }), pane('p2', { title: '' })];
    expect(paneTitle(state, 'p1')).toBe('build');
    expect(paneTitle(state, 'p2')).toBe('p2');
    expect(paneTitle(state, 'unknown')).toBe('unknown');
  });

  it('tabPanes returns the active tab leaves in layout order', () => {
    const state = twoPaneState();
    expect(tabPanes(state, 't1').map((p) => p.id)).toEqual(['p1', 'p2']);
    expect(tabPanes(state, 'nope')).toEqual([]);
  });
});

describe('createSessionStore selection', () => {
  // Canned bridge snapshot so doRefresh() can run without a network.
  const snapshot: BridgeState = {
    workspaces: [
      {
        id: 'ws1',
        number: 1,
        name: 'one',
        root: '/home/user',
        repos: [],
        packages: [],
        tests: [],
        crons: [],
        leaders: [],
      },
      {
        id: 'ws2',
        number: 2,
        name: 'two',
        root: '/home/user',
        repos: [],
        packages: [],
        tests: [],
        crons: [],
        leaders: [],
      },
    ],
    tabs: [
      { id: 't1', workspace_id: 'ws1', name: 'shell', focused_pane_id: 'p1' },
      { id: 't2', workspace_id: 'ws2', name: 'shell', focused_pane_id: 'p2' },
    ],
    panes: [
      pane('p1'),
      pane('p2', { workspace_id: 'ws2', tab_id: 't2', agent: 'claude', agent_state: 'idle' }),
    ],
    layouts: {
      t1: { type: 'leaf', pane_id: 'p1' },
      t2: { type: 'leaf', pane_id: 'p2' },
    },
  };

  const fixture = (url: string): unknown => {
    if (url === '/api/state') return snapshot;
    if (url === '/api/bridge/info') return { status: 'ok' };
    return {};
  };

  beforeEach(() => {
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async (url: unknown) => new Response(JSON.stringify(fixture(String(url))), { status: 200 }),
      ),
    );
  });

  it('defaults the selection to the first workspace after a refresh', async () => {
    const store = createSessionStore();
    await store.refresh();
    expect(store.state.workspaces).toHaveLength(2);
    expect(store.state.activeWorkspaceId).toBe('ws1');
    expect(store.state.activeTabId).toBe('t1');
    expect(store.state.error).toBeNull();
  });

  it('repairs a stale tab selection and remembers per-workspace tabs', async () => {
    const store = createSessionStore();
    await store.refresh();
    store.selectWorkspace('ws2');
    expect(store.state.activeTabId).toBe('t2');
    store.selectTab('t2');
    store.selectWorkspace('ws1');
    expect(store.state.activeTabId).toBe('t1');
    // ws2's remembered tab comes back on return.
    store.selectWorkspace('ws2');
    expect(store.state.activeTabId).toBe('t2');
  });

  it('seeds agent states from the snapshot', async () => {
    const store = createSessionStore();
    await store.refresh();
    expect(store.state.agentStates).toEqual({ p2: 'idle' });
  });

  it('stores the tunnel URL from /api/bridge/info on refresh', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: unknown) => {
        if (String(url) === '/api/bridge/info') {
          return new Response(
            JSON.stringify({ status: 'ok', tunnelUrl: 'https://demo.trycloudflare.com' }),
            { status: 200 },
          );
        }
        return new Response(JSON.stringify(fixture(String(url))), { status: 200 });
      }),
    );
    const store = createSessionStore();
    await store.refresh();
    // loadHealth is fire-and-forget inside refresh; wait for it to land.
    await vi.waitFor(() => expect(store.state.tunnelUrl).toBe('https://demo.trycloudflare.com'));
  });

  it('movePaneTo selects the destination tab and keeps the pane active', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: unknown) => {
        if (String(url) === '/api/pane/move') {
          return new Response(JSON.stringify({ tab_id: 't2' }), { status: 200 });
        }
        return new Response(JSON.stringify(fixture(String(url))), { status: 200 });
      }),
    );
    const store = createSessionStore();
    await store.refresh();
    expect(store.state.activeTabId).toBe('t1');

    await store.movePaneTo('p1', {
      toTabId: 't2',
      target: { paneId: 'p2', dir: 'col', position: 'before' },
    });
    const calls = (fetch as ReturnType<typeof vi.fn>).mock.calls;
    const move = calls.find(([url]) => String(url) === '/api/pane/move')!;
    expect(JSON.parse((move[1] as RequestInit).body as string)).toEqual({
      pane_id: 'p1',
      to_tab_id: 't2',
      target: { pane_id: 'p2', dir: 'col', position: 'before' },
    });
    expect(store.state.activeTabId).toBe('t2');
    expect(store.state.activePaneId).toBe('p1');
  });

  // The bridge hands out fresh objects on every /api/state response, and the
  // socket refetches on every background state_changed event. Replacing the
  // snapshot wholesale churned proxy identities, which re-notified every memo
  // derived from it — and the settings sections' effects closed open editors.
  describe('snapshot reconciliation', () => {
    let payload: BridgeState;
    // Fresh objects each response, as the wire would.
    const respond = () => new Response(JSON.stringify(payload), { status: 200 });

    beforeEach(() => {
      payload = structuredClone(snapshot);
      vi.stubGlobal(
        'fetch',
        vi.fn(async (url: unknown) =>
          String(url) === '/api/state'
            ? respond()
            : new Response(JSON.stringify(fixture(String(url))), { status: 200 }),
        ),
      );
    });

    it('keeps unchanged entities identical across a no-op refetch', async () => {
      const store = createSessionStore();
      await store.refresh();
      const workspace = store.state.workspaces[0];
      const tab = store.state.tabs[0];
      const pane = store.state.panes[0];
      const layout = store.state.layouts.t1;

      await store.refresh();

      expect(store.state.workspaces[0]).toBe(workspace);
      expect(store.state.tabs[0]).toBe(tab);
      expect(store.state.panes[0]).toBe(pane);
      expect(store.state.layouts.t1).toBe(layout);
    });

    it('does not re-notify a memo over the snapshot until the selection really changes', async () => {
      const store = createSessionStore();
      await store.refresh();
      const { runs, dispose } = createRoot((dispose) => {
        const runs = { count: 0 };
        // Exactly WorkspaceSettings' memo, which feeds `workspaceId={w().id}`.
        const workspace = createMemo(() =>
          store.state.workspaces.find((w) => w.id === store.state.activeWorkspaceId),
        );
        createEffect(() => {
          workspace();
          runs.count++;
        });
        return { runs, dispose };
      });
      expect(runs.count).toBe(1);

      await store.refresh();
      expect(runs.count).toBe(1);

      // Switching workspace re-notifies exactly once — the sections must
      // still reload and reset their editors on a real change.
      store.selectWorkspace('ws2');
      expect(runs.count).toBe(2);

      // So does the workspace vanishing (list change, then the repaired
      // selection — two notifications, both from real changes).
      payload.workspaces = payload.workspaces.filter((w) => w.id !== 'ws2');
      await store.refresh();
      expect(store.state.activeWorkspaceId).toBe('ws1');
      expect(runs.count).toBeGreaterThan(2);

      dispose();
    });

    it('leaves the editor-reset guard idle across background refetches', async () => {
      const store = createSessionStore();
      await store.refresh();
      const { seen, dispose } = createRoot((dispose) => {
        const seen: (string | undefined)[] = [];
        const workspace = createMemo(() =>
          store.state.workspaces.find((w) => w.id === store.state.activeWorkspaceId),
        );
        createValueEffect(
          () => workspace()?.id,
          (id) => seen.push(id),
        );
        return { seen, dispose };
      });

      await store.refresh();
      await store.refresh();
      expect(seen).toEqual(['ws1']);

      store.selectWorkspace('ws2');
      expect(seen).toEqual(['ws1', 'ws2']);

      dispose();
    });

    it('patches real changes in place, keeping split ids and dropping closed panes', async () => {
      const store = createSessionStore();
      await store.refresh();
      // t1 starts as a leaf; give it a split so ratios have somewhere to land.
      payload.layouts.t1 = row('p1', 'p2', 3);
      await store.refresh();
      const workspace = store.state.workspaces[0];
      const split = () => store.state.layouts.t1 as Extract<LayoutNode, { type: 'split' }>;
      const before = split();

      payload.workspaces[0].name = 'renamed';
      (payload.layouts.t1 as Extract<LayoutNode, { type: 'split' }>).ratio = 0.25;
      payload.panes = payload.panes.filter((p) => p.id !== 'p2');
      await store.refresh();

      // Same proxies, new field values — nothing rendering them remounts.
      expect(store.state.workspaces[0]).toBe(workspace);
      expect(store.state.workspaces[0].name).toBe('renamed');
      expect(split()).toBe(before);
      expect(split().id).toBe(3);
      expect(split().ratio).toBe(0.25);
      expect(store.state.panes.map((p) => p.id)).toEqual(['p1']);
    });
  });

  it('surfaces refresh failures in state.error and clears them on demand', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async () => new Response(JSON.stringify({ ok: false, error: 'boom' }), { status: 500 }),
      ),
    );
    const store = createSessionStore();
    await store.refresh();
    expect(store.state.error).toBe('boom');
    store.clearError();
    expect(store.state.error).toBeNull();
  });
});
