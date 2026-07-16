import { afterEach, describe, expect, it, vi } from 'vitest';

import {
  fetchState,
  getAuthToken,
  openPane,
  pkgDraftItemRead,
  pkgDraftItemSave,
  pkgDraftRepoConnect,
  pkgDraftSkillFileRead,
  pkgDraftSkillFileSave,
  pkgDraftSkillFolderCreate,
  pkgDraftSkillPathDelete,
  pkgDraftSkillTree,
  pkgInstall,
  saveAgentDef,
  saveRunnerHarnessDefault,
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
  it('serializes agent and harness system prompts separately from the initial prompt', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(new Response(JSON.stringify({ defs: [] }), { status: 200 }))
      .mockResolvedValueOnce(new Response(JSON.stringify({ defaults: [] }), { status: 200 }));
    vi.stubGlobal('fetch', fetchMock);

    await saveAgentDef('ws1', {
      name: 'reviewer',
      harness: 'codex',
      prompt: 'Review this ticket.',
      system_prompt: 'You are a careful reviewer.',
      system_prompt_mode: 'replace',
      task_worktree: false,
      vaults: [],
      pinned: false,
    });
    await saveRunnerHarnessDefault('codex', 'Prefer concise answers.', 'append');

    expect(JSON.parse(String((fetchMock.mock.calls[0][1] as RequestInit).body))).toMatchObject({
      workspace_id: 'ws1',
      prompt: 'Review this ticket.',
      system_prompt: 'You are a careful reviewer.',
      system_prompt_mode: 'replace',
      task_worktree: false,
    });
    expect(JSON.parse(String((fetchMock.mock.calls[1][1] as RequestInit).body))).toEqual({
      harness: 'codex',
      prompt: 'Prefer concise answers.',
      mode: 'append',
    });
  });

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

describe('package workshop API', () => {
  it('serializes harness and subscription install targets distinctly', async () => {
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL, _init?: RequestInit) =>
        new Response(JSON.stringify({ output: 'ok' }), { status: 200 }),
    );
    vi.stubGlobal('fetch', fetchMock);

    await pkgInstall('core/toolkit', { scope: 'user' }, { harnesses: ['codex'] });
    await pkgInstall('core/toolkit', {
      scope: 'sub',
      harness: 'claude',
      account: 'work',
    });

    expect(JSON.parse(String((fetchMock.mock.calls[0][1] as RequestInit).body))).toMatchObject({
      scope: 'user',
      harnesses: ['codex'],
    });
    expect(JSON.parse(String((fetchMock.mock.calls[1][1] as RequestInit).body))).toMatchObject({
      scope: 'sub',
      harness: 'claude',
      account: 'work',
      harnesses: [],
    });
  });

  it('reads and saves a typed settings item without a manifest path', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(
        new Response(
          JSON.stringify({
            content: 'model = "gpt-5"',
            filename: 'codex-settings.wcl',
            scope: 'user',
          }),
          { status: 200 },
        ),
      )
      .mockResolvedValueOnce(new Response(JSON.stringify({ saved: true }), { status: 200 }));
    vi.stubGlobal('fetch', fetchMock);

    const item = await pkgDraftItemRead('core', 'base-settings-codex', 'settings', 'codex', 'user');
    expect(item.content).toBe('model = "gpt-5"');
    expect(String(fetchMock.mock.calls[0][0])).toContain('/api/pkg/draft/item?');
    expect(String(fetchMock.mock.calls[0][0])).not.toContain('package.wcl');

    await pkgDraftItemSave(
      'core',
      'base-settings-codex',
      'settings',
      'codex',
      'model = "gpt-5.1"',
      'user',
    );
    const init = fetchMock.mock.calls[1][1] as RequestInit;
    expect(JSON.parse(String(init.body))).toEqual({
      repo: 'core',
      package: 'base-settings-codex',
      kind: 'settings',
      name: 'codex',
      content: 'model = "gpt-5.1"',
      scope: 'user',
    });
  });

  it('manages supporting skill files relative to the declared skill', async () => {
    const fetchMock = vi
      .fn()
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ entries: [{ path: 'SKILL.md', kind: 'file', size: 10 }] }), {
          status: 200,
        }),
      )
      .mockResolvedValueOnce(
        new Response(JSON.stringify({ content: '# Guide', filename: 'references/guide.md' }), {
          status: 200,
        }),
      )
      .mockImplementation(
        async () => new Response(JSON.stringify({ saved: true }), { status: 200 }),
      );
    vi.stubGlobal('fetch', fetchMock);

    expect(await pkgDraftSkillTree('core', 'toolkit', 'review')).toHaveLength(1);
    await pkgDraftSkillFileRead('core', 'toolkit', 'review', 'references/guide.md');
    await pkgDraftSkillFolderCreate('core', 'toolkit', 'review', 'scripts');
    await pkgDraftSkillFileSave('core', 'toolkit', 'review', 'scripts/check.sh', '#!/bin/sh\n');
    await pkgDraftSkillPathDelete('core', 'toolkit', 'review', 'scripts/check.sh');

    expect(String(fetchMock.mock.calls[0][0])).toContain('/api/pkg/draft/skill/tree?');
    expect(String(fetchMock.mock.calls[1][0])).toContain('path=references%2Fguide.md');
    expect(JSON.parse(String((fetchMock.mock.calls[3][1] as RequestInit).body))).toEqual({
      repo: 'core',
      package: 'toolkit',
      name: 'review',
      path: 'scripts/check.sh',
      content: '#!/bin/sh\n',
    });
    for (const call of fetchMock.mock.calls) {
      expect(String(call[0])).not.toContain('package.wcl');
    }
  });

  it('sends GitHub repository creation as a structured operation', async () => {
    const fetchMock = vi.fn(
      async (_input: RequestInfo | URL, _init?: RequestInit) =>
        new Response(
          JSON.stringify({
            name: 'agent-toolkit',
            url: 'https://github.com/wil/agent-toolkit.git',
            initialized: true,
          }),
          { status: 200 },
        ),
    );
    vi.stubGlobal('fetch', fetchMock);

    await pkgDraftRepoConnect({
      mode: 'github',
      owner: 'wil',
      name: 'agent-toolkit',
      private: true,
      credential: 'github-main',
    });
    const init = fetchMock.mock.calls[0][1] as RequestInit;
    expect(JSON.parse(String(init.body))).toMatchObject({
      mode: 'github',
      owner: 'wil',
      name: 'agent-toolkit',
      private: true,
      credential: 'github-main',
    });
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
