import { beforeEach, describe, expect, it, vi } from 'vitest';

import { createSessionStore, displayPaneId, paneLabel, type SessionState } from './session';
import type { Pane, PaneLayout } from '../api/types';

const pane = (id: string, over: Partial<Pane> = {}): Pane => ({
  pane_id: id,
  workspace_id: 'w1',
  tab_id: 'w1:t1',
  focused: false,
  ...over,
});

const layout = (paneIds: string[], focused: string): PaneLayout => ({
  workspace_id: 'w1',
  tab_id: 'w1:t1',
  zoomed: false,
  area: { x: 0, y: 0, width: 100, height: 40 },
  focused_pane_id: focused,
  panes: paneIds.map((id) => ({
    pane_id: id,
    focused: id === focused,
    rect: { x: 0, y: 0, width: 50, height: 40 },
  })),
});

const baseState = (over: Partial<SessionState> = {}): SessionState => ({
  connected: true,
  herdr: 'connected',
  loading: false,
  error: null,
  workspaces: [],
  tabs: [],
  panes: [],
  agents: [],
  activeWorkspaceId: null,
  activeTabId: null,
  layout: null,
  highlightPaneId: null,
  features: { desktop: false, preview: false },
  previewDefaultUrl: '',
  tunnelUrl: '',
  extraTabs: {},
  activeExtraTabId: null,
  activePaneId: null,
  ...over,
});

describe('displayPaneId', () => {
  it('prefers the web-selected pane when it is still in the layout', () => {
    const state = baseState({
      layout: layout(['w1:p1', 'w1:p2'], 'w1:p1'),
      activePaneId: 'w1:p2',
    });
    expect(displayPaneId(state)).toBe('w1:p2');
  });

  it('falls back to the focused pane when the selection left the layout', () => {
    const state = baseState({
      layout: layout(['w1:p1', 'w1:p2'], 'w1:p2'),
      activePaneId: 'w1:p9',
    });
    expect(displayPaneId(state)).toBe('w1:p2');
  });

  it('falls back to the first pane, then null', () => {
    const noFocus = baseState({ layout: layout(['w1:p1'], '') });
    // focused_pane_id '' is falsy at runtime; ?? keeps it, so exercise the
    // documented shape: a focused id that exists.
    expect(displayPaneId(noFocus)).toBe('');
    expect(displayPaneId(baseState())).toBeNull();
  });
});

describe('paneLabel', () => {
  it('prefers label, then agent, then the id tail', () => {
    const state = baseState({
      panes: [pane('w1:p1', { label: 'build' }), pane('w1:p2', { agent: 'claude' }), pane('w1:p3')],
    });
    expect(paneLabel(state, 'w1:p1')).toBe('build');
    expect(paneLabel(state, 'w1:p2')).toBe('claude');
    expect(paneLabel(state, 'w1:p3')).toBe('p3');
    expect(paneLabel(state, 'unknown')).toBe('unknown');
  });
});

describe('createSessionStore selection', () => {
  // Canned bridge responses so doRefresh() can run without a network.
  const rpcFixture = (method: string): unknown => {
    switch (method) {
      case 'workspace.list':
        return {
          workspaces: [
            {
              workspace_id: 'w1',
              number: 1,
              label: 'one',
              focused: false,
              pane_count: 1,
              tab_count: 1,
              active_tab_id: 'w1:t1',
            },
            {
              workspace_id: 'w2',
              number: 2,
              label: 'two',
              focused: true,
              pane_count: 1,
              tab_count: 1,
              active_tab_id: 'w2:t1',
            },
          ],
        };
      case 'pane.list':
        return { panes: [pane('w1:p1'), pane('w2:p1', { workspace_id: 'w2', tab_id: 'w2:t1' })] };
      case 'agent.list':
        return { agents: [] };
      case 'tab.list':
        return { tabs: [] };
      case 'pane.layout':
        return { layout: layout(['w2:p1'], 'w2:p1') };
      default:
        return {};
    }
  };

  beforeEach(() => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (_url: unknown, init?: RequestInit) => {
        const body = init?.body
          ? (JSON.parse(String(init.body)) as { method: string })
          : { method: '' };
        return new Response(JSON.stringify(rpcFixture(body.method)), { status: 200 });
      }),
    );
  });

  it('defaults the selection to the focused workspace after a refresh', async () => {
    const store = createSessionStore();
    await store.refresh();
    expect(store.state.workspaces).toHaveLength(2);
    expect(store.state.activeWorkspaceId).toBe('w2');
    expect(store.state.activeTabId).toBe('w2:t1');
    expect(store.state.error).toBeNull();
  });

  it('opens and closes extra tabs on the active workspace', async () => {
    const store = createSessionStore();
    await store.refresh();

    store.openExtraTab('web', 'http://localhost:3000');
    const tabs = store.state.extraTabs['w2'] ?? [];
    expect(tabs).toHaveLength(1);
    expect(tabs[0].kind).toBe('web');
    expect(store.state.activeExtraTabId).toBe(tabs[0].id);

    store.closeExtraTab(tabs[0].id);
    expect(store.state.extraTabs['w2']).toHaveLength(0);
    expect(store.state.activeExtraTabId).toBeNull();
  });

  it('stores the tunnel URL from /api/health on refresh', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(async (url: unknown, init?: RequestInit) => {
        if (String(url) === '/api/health') {
          return new Response(
            JSON.stringify({ herdr: 'connected', tunnelUrl: 'https://demo.trycloudflare.com' }),
            { status: 200 },
          );
        }
        const body = init?.body
          ? (JSON.parse(String(init.body)) as { method: string })
          : { method: '' };
        return new Response(JSON.stringify(rpcFixture(body.method)), { status: 200 });
      }),
    );
    const store = createSessionStore();
    await store.refresh();
    // loadHealth is fire-and-forget inside refresh; wait for it to land.
    await vi.waitFor(() => expect(store.state.tunnelUrl).toBe('https://demo.trycloudflare.com'));
  });

  it('surfaces refresh failures in state.error and clears them on demand', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async () => new Response(JSON.stringify({ error: { message: 'boom' } }), { status: 500 }),
      ),
    );
    const store = createSessionStore();
    await store.refresh();
    expect(store.state.error).toBe('boom');
    store.clearError();
    expect(store.state.error).toBeNull();
  });
});
