// @vitest-environment jsdom
// DOMPurify needs a spec-complete DOM to sanitize (attribute removal is a
// no-op under happy-dom), so this file runs under jsdom.
import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

vi.mock('../../api/client', () => ({
  taskAttachmentGet: vi.fn(),
}));

import type { TaskAttachment } from '../../api/types';
import type { AttachmentCache } from './attachments';
import MarkdownView, { matchAttachment, renderMarkdown } from './MarkdownView';

const att = (name: string, id = `f-${name}`): TaskAttachment => ({
  id,
  name,
  mime: 'application/octet-stream',
  size: 1,
  author: 'user',
  created_at: '2026-01-01T00:00:00Z',
  updated_at: '2026-01-01T00:00:00Z',
});

const fakeCache = (url: string): AttachmentCache => ({
  blobFor: () => Promise.reject(new Error('unused')),
  urlFor: () => Promise.resolve(url),
  textFor: () => Promise.reject(new Error('unused')),
  invalidate: () => {},
  dispose: () => {},
});

let dispose: (() => void) | undefined;
afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
});

const flush = () => new Promise((resolve) => setTimeout(resolve, 20));

describe('matchAttachment', () => {
  it('matches relative refs case-insensitively, leaves absolute ones alone', () => {
    const atts = [att('Diagram.png'), att('notes.md')];
    expect(matchAttachment('diagram.png', atts)?.name).toBe('Diagram.png');
    expect(matchAttachment('./notes.md', atts)?.name).toBe('notes.md');
    expect(matchAttachment('with%20space.md', [att('with space.md')])).toBeDefined();
    expect(matchAttachment('https://example.com/diagram.png', atts)).toBeUndefined();
    expect(matchAttachment('/diagram.png', atts)).toBeUndefined();
    expect(matchAttachment('#anchor', atts)).toBeUndefined();
    expect(matchAttachment('missing.png', atts)).toBeUndefined();
  });
});

describe('renderMarkdown', () => {
  it('rewrites attachment image refs to src-less placeholders', async () => {
    const html = await renderMarkdown('![alt text](diagram.png)', [att('diagram.png')]);
    expect(html).toContain('data-attachment="diagram.png"');
    expect(html).toContain('alt="alt text"');
    expect(html).not.toContain('src=');
  });

  it('rewrites attachment links and keeps external ones', async () => {
    const html = await renderMarkdown('[sibling](notes.md) and [out](https://example.com)', [
      att('notes.md'),
    ]);
    expect(html).toContain('data-attachment-link="notes.md"');
    expect(html).toContain('href="https://example.com"');
  });

  it('strips script payloads', async () => {
    const html = await renderMarkdown(
      '<script>alert(1)</script><img src=x onerror=alert(1)>\n\nhello',
      [],
    );
    expect(html).not.toContain('<script');
    expect(html).not.toContain('onerror');
    expect(html).toContain('hello');
  });
});

describe('MarkdownView', () => {
  it('resolves placeholders to blob URLs and wires attachment links', async () => {
    const attachments = [att('diagram.png'), att('notes.md')];
    const opened: string[] = [];
    const host = document.createElement('div');
    document.body.append(host);
    dispose = render(
      () => (
        <MarkdownView
          markdown={'![d](diagram.png)\n\n[open notes](notes.md)'}
          taskId="t-1"
          attachments={attachments}
          cache={fakeCache('blob:fake-url')}
          onOpenAttachment={(a) => opened.push(a.name)}
        />
      ),
      host,
    );
    await flush();
    const img = host.querySelector<HTMLImageElement>('img[data-attachment]');
    expect(img?.src).toContain('blob:fake-url');
    const link = host.querySelector<HTMLAnchorElement>('a[data-attachment-link]');
    expect(link).not.toBeNull();
    link!.click();
    expect(opened).toEqual(['notes.md']);
  });
});
