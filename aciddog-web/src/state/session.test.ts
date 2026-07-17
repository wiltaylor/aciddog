import { beforeEach, describe, expect, it, vi } from 'vitest';

import {
  createSessionStore,
  displayPaneId,
  paneTitle,
  tabPanes,
  type SessionState,
} from './session';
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
  features: { desktop: false, preview: false },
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
        benchmarks: [],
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
        benchmarks: [],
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
        benchmarks: [],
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
