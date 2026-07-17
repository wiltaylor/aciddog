import { describe, expect, it, vi } from 'vitest';

import type { RepoCheckout } from '../api/types';
import type { Review } from './review';

// review.ts is a module singleton (the store lives at module scope), so each
// test imports a fresh copy — precedent: subman.test.ts.
type ReviewMod = typeof import('./review');
const fresh = async (): Promise<ReviewMod> => {
  vi.resetModules();
  return await import('./review');
};

const checkout: RepoCheckout = {
  kind: 'worktree',
  name: 'feat-login',
  path: '/ws/app/.tree/feat-login',
  branch: 'feat-login',
  head: 'abc1234def5678',
  dirty: false,
  ahead: 2,
  behind: 0,
  base: 'default',
};

describe('review store', () => {
  it('startReview captures the checkout snapshot and starts empty', async () => {
    const m = await fresh();
    m.startReview('ws1', 'app', checkout);
    const r = m.activeReview('ws1');
    expect(r).not.toBeNull();
    expect(r!.repo).toBe('app');
    expect(r!.checkout).toEqual({
      name: 'feat-login',
      kind: 'worktree',
      branch: 'feat-login',
      head: 'abc1234def5678',
    });
    expect(r!.comments).toEqual([]);
    expect(m.activeReview('ws2')).toBeNull();
  });

  it('addComment appends with a fresh id and truncates the snippet', async () => {
    const m = await fresh();
    m.startReview('ws1', 'app', checkout);
    const long = 'x'.repeat(m.SNIPPET_MAX + 50);
    const a = m.addComment('ws1', {
      path: 'src/a.ts',
      line: 3,
      side: 'file',
      snippet: 'const a = 1;',
      body: 'Rename this.',
    });
    const b = m.addComment('ws1', {
      path: 'src/a.ts',
      line: 9,
      side: 'add',
      snippet: long,
      body: 'Too long.',
    });
    expect(a!.id).not.toBe(b!.id);
    const r = m.activeReview('ws1')!;
    expect(r.comments.map((c) => c.id)).toEqual([a!.id, b!.id]);
    expect(r.comments[1].snippet.length).toBe(m.SNIPPET_MAX);
    expect(r.comments[1].snippet.endsWith('…')).toBe(true);
  });

  it('addComment without an active review is a no-op returning null', async () => {
    const m = await fresh();
    expect(
      m.addComment('nope', { path: 'a', line: 1, side: 'file', snippet: 's', body: 'b' }),
    ).toBeNull();
  });

  it('updateComment rewrites the body; unknown ids are ignored', async () => {
    const m = await fresh();
    m.startReview('ws1', 'app', checkout);
    const c = m.addComment('ws1', {
      path: 'src/a.ts',
      line: 3,
      side: 'file',
      snippet: 's',
      body: 'old',
    })!;
    m.updateComment('ws1', c.id, 'new body');
    m.updateComment('ws1', 'rc-missing', 'x');
    expect(m.activeReview('ws1')!.comments[0].body).toBe('new body');
  });

  it('removeComment drops only the matching comment', async () => {
    const m = await fresh();
    m.startReview('ws1', 'app', checkout);
    const a = m.addComment('ws1', { path: 'a', line: 1, side: 'file', snippet: 's', body: '1' })!;
    const b = m.addComment('ws1', { path: 'b', line: 2, side: 'del', snippet: 's', body: '2' })!;
    m.removeComment('ws1', a.id);
    expect(m.activeReview('ws1')!.comments.map((c) => c.id)).toEqual([b.id]);
  });

  it('cancelReview clears the workspace review only', async () => {
    const m = await fresh();
    m.startReview('ws1', 'app', checkout);
    m.startReview('ws2', 'other', checkout);
    m.cancelReview('ws1');
    expect(m.activeReview('ws1')).toBeNull();
    expect(m.activeReview('ws2')).not.toBeNull();
  });
});

describe('reviewToMarkdown', () => {
  const review: Review = {
    repo: 'app',
    checkout: { name: 'feat-login', kind: 'worktree', branch: 'feat-login', head: 'abc1234def' },
    startedAt: '2026-07-17T10:00:00.000Z',
    comments: [
      {
        id: 'rc-1',
        path: 'src/b.ts',
        line: 12,
        side: 'add',
        snippet: 'const x = 1;',
        body: 'Use a descriptive name.',
      },
      {
        id: 'rc-2',
        path: 'src/a.ts',
        line: 4,
        endLine: 6,
        side: 'file',
        snippet: 'if (ready) {',
        body: 'This block races the loader.',
      },
      {
        id: 'rc-3',
        path: 'src/b.ts',
        line: 3,
        side: 'del',
        snippet: 'let old = true;',
        body: 'Good riddance, but update the docs.',
      },
    ],
  };

  it('includes repo, checkout, branch, head and timestamp in the header', async () => {
    const m = await fresh();
    const md = m.reviewToMarkdown(review);
    expect(md).toContain('# Code review: app (feat-login)');
    expect(md).toContain('- Repository: app');
    expect(md).toContain('- Checkout: worktree feat-login');
    expect(md).toContain('- Branch: feat-login');
    expect(md).toContain('- Head at review start: abc1234def');
    expect(md).toContain('- Started: 2026-07-17T10:00:00.000Z');
    expect(md).toContain('- Comments: 3');
  });

  it('groups comments per file, sorted by line, with fenced snippets', async () => {
    const m = await fresh();
    const md = m.reviewToMarkdown(review);
    // Files in first-commented order; within src/b.ts line 3 before line 12.
    expect(md.indexOf('## src/b.ts')).toBeGreaterThan(-1);
    expect(md.indexOf('## src/b.ts')).toBeLessThan(md.indexOf('## src/a.ts'));
    expect(md.indexOf('### src/b.ts:3')).toBeLessThan(md.indexOf('### src/b.ts:12'));
    expect(md).toContain('### src/b.ts:12 (added line)');
    expect(md).toContain('### src/b.ts:3 (removed line — pre-change numbering)');
    expect(md).toContain('### src/a.ts:4-6\n');
    expect(md).toContain('```\nconst x = 1;\n```');
    expect(md).toContain('Use a descriptive name.');
  });

  it('labels main checkouts and detached heads', async () => {
    const m = await fresh();
    const md = m.reviewToMarkdown({
      ...review,
      comments: [],
      checkout: { name: 'main', kind: 'main', branch: null, head: 'deadbeef' },
    });
    expect(md).toContain('# Code review: app (main)');
    expect(md).toContain('- Checkout: main checkout');
    expect(md).toContain('- Branch: (detached)');
  });

  it('grows the fence past backtick runs inside the snippet', async () => {
    const m = await fresh();
    const md = m.reviewToMarkdown({
      ...review,
      comments: [
        {
          id: 'rc-1',
          path: 'doc.md',
          line: 1,
          side: 'file',
          snippet: 'use ``` to fence',
          body: 'Fix the fence.',
        },
      ],
    });
    expect(md).toContain('````\nuse ``` to fence\n````');
  });
});
