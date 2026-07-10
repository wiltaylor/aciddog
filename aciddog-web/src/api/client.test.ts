import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  fetchState,
  getAuthToken,
  openPane,
  setAuthToken,
  setUnauthorizedHandler,
  termSocketUrl,
  tokenExpired,
} from './client';

afterEach(() => {
  setAuthToken(null);
  vi.unstubAllGlobals();
});

describe('token storage', () => {
  it('round-trips the token through localStorage', () => {
    setAuthToken('tok123', 9999999999);
    expect(getAuthToken()).toBe('tok123');
    expect(localStorage.getItem('forge.token')).toBe('tok123');

    setAuthToken(null);
    expect(getAuthToken()).toBeNull();
    expect(localStorage.getItem('forge.token')).toBeNull();
    expect(localStorage.getItem('forge.token.expires')).toBeNull();
  });

  it('tokenExpired reflects the stored expiry', () => {
    setAuthToken('tok', Math.floor(Date.now() / 1000) + 3600);
    expect(tokenExpired()).toBe(false);

    setAuthToken('tok', Math.floor(Date.now() / 1000) - 10);
    expect(tokenExpired()).toBe(true);

    // no stored expiry → treated as valid (the bridge 401s if it isn't)
    setAuthToken(null);
    expect(tokenExpired()).toBe(false);
  });
});

describe('session API', () => {
  it('fetchState sends the bearer token', async () => {
    setAuthToken('tok123');
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL, _init?: RequestInit) =>
        new Response(JSON.stringify({ workspaces: [], tabs: [], panes: [], layouts: {} }), {
          status: 200,
        }),
    );
    vi.stubGlobal('fetch', fetchMock);

    const out = await fetchState();
    expect(out.workspaces).toEqual([]);

    expect(String(fetchMock.mock.calls[0][0])).toBe('/api/state');
    const init = fetchMock.mock.calls[0][1] as RequestInit;
    expect(new Headers(init.headers).get('authorization')).toBe('Bearer tok123');
  });

  it('openPane posts the pane spec and returns the pane', async () => {
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL, _init?: RequestInit) =>
        new Response(
          JSON.stringify({ id: 'p9', workspace_id: 'ws1', tab_id: 't1', kind: 'web', title: 'w' }),
          { status: 200 },
        ),
    );
    vi.stubGlobal('fetch', fetchMock);

    const pane = await openPane({
      tab_id: 't1',
      kind: 'web',
      url: 'http://x',
      target: { pane_id: 'p1', dir: 'row' },
    });
    expect(pane.id).toBe('p9');

    expect(String(fetchMock.mock.calls[0][0])).toBe('/api/pane/open');
    const init = fetchMock.mock.calls[0][1] as RequestInit;
    expect(JSON.parse(String(init.body))).toEqual({
      tab_id: 't1',
      kind: 'web',
      url: 'http://x',
      target: { pane_id: 'p1', dir: 'row' },
    });
  });

  it('funnels a 401 into the unauthorized handler', async () => {
    const onUnauthorized = vi.fn();
    setUnauthorizedHandler(onUnauthorized);
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response('{}', { status: 401 })),
    );

    await expect(fetchState()).rejects.toThrow();
    expect(onUnauthorized).toHaveBeenCalledOnce();
    setUnauthorizedHandler(() => {});
  });

  it('surfaces the bridge error message on failure', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async () =>
          new Response(JSON.stringify({ ok: false, error: 'not_found: nope' }), { status: 404 }),
      ),
    );
    await expect(fetchState()).rejects.toThrow('nope');
  });
});

describe('termSocketUrl', () => {
  it('builds a ws URL with the pane id and token in the query', () => {
    setAuthToken('se+cret');
    const url = termSocketUrl('p1');
    expect(url).toMatch(/^ws(s)?:\/\//);
    expect(url).toContain('/api/term/p1?token=se%2Bcret');
  });
});
