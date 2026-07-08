import { afterEach, describe, expect, it, vi } from 'vitest';

import { getAuthToken, setAuthToken, setUnauthorizedHandler, tokenExpired, rpc } from './client';

afterEach(() => {
  setAuthToken(null);
  vi.unstubAllGlobals();
});

describe('token storage', () => {
  it('round-trips the token through localStorage', () => {
    setAuthToken('tok123', 9999999999);
    expect(getAuthToken()).toBe('tok123');
    expect(localStorage.getItem('herdr_jwt')).toBe('tok123');

    setAuthToken(null);
    expect(getAuthToken()).toBeNull();
    expect(localStorage.getItem('herdr_jwt')).toBeNull();
    expect(localStorage.getItem('herdr_jwt_expires')).toBeNull();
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

describe('rpc', () => {
  it('sends the bearer token and unwraps the result', async () => {
    setAuthToken('tok123');
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL, _init?: RequestInit) =>
        new Response(JSON.stringify({ workspaces: [] }), { status: 200 }),
    );
    vi.stubGlobal('fetch', fetchMock);

    const out = await rpc<{ workspaces: unknown[] }>('workspace.list');
    expect(out.workspaces).toEqual([]);

    const init = fetchMock.mock.calls[0][1] as RequestInit;
    expect(new Headers(init.headers).get('authorization')).toBe('Bearer tok123');
    expect(JSON.parse(String(init.body))).toEqual({ method: 'workspace.list', params: {} });
  });

  it('funnels a 401 into the unauthorized handler', async () => {
    const onUnauthorized = vi.fn();
    setUnauthorizedHandler(onUnauthorized);
    vi.stubGlobal(
      'fetch',
      vi.fn(async () => new Response('{}', { status: 401 })),
    );

    await expect(rpc('workspace.list')).rejects.toThrow('Session expired');
    expect(onUnauthorized).toHaveBeenCalledOnce();
    setUnauthorizedHandler(() => {});
  });

  it('surfaces the bridge error message on failure', async () => {
    vi.stubGlobal(
      'fetch',
      vi.fn(
        async () => new Response(JSON.stringify({ error: { message: 'nope' } }), { status: 403 }),
      ),
    );
    await expect(rpc('server.shutdown')).rejects.toThrow('nope');
  });
});
