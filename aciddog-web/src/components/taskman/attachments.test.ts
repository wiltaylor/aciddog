import { describe, expect, it } from 'vitest';

import { attachmentKind, formatSize } from './attachments';

describe('attachmentKind', () => {
  it('classifies by mime and extension', () => {
    const cases: Array<[string, string, string]> = [
      ['shot.png', 'image/png', 'image'],
      ['diagram.svg', 'image/svg+xml', 'image'],
      ['notes.md', 'text/markdown', 'markdown'],
      ['notes.MD', 'application/octet-stream', 'markdown'],
      ['readme.markdown', 'text/plain', 'markdown'],
      ['build.log', 'text/plain', 'text'],
      ['data.json', 'application/json', 'text'],
      // Known code extension rescues a generic mime.
      ['main.rs', 'application/octet-stream', 'text'],
      ['archive.tar.gz', 'application/gzip', 'binary'],
      ['blob.bin', 'application/octet-stream', 'binary'],
    ];
    for (const [name, mime, want] of cases) {
      expect(attachmentKind(name, mime), `${name} (${mime})`).toBe(want);
    }
  });
});

describe('formatSize', () => {
  it('scales units', () => {
    expect(formatSize(42)).toBe('42 B');
    expect(formatSize(12_700)).toBe('12.4 KB');
    expect(formatSize(3 * 1024 * 1024)).toBe('3.0 MB');
  });
});
