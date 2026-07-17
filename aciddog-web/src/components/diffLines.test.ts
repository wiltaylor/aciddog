import { describe, expect, it } from 'vitest';

import { annotateDiffLines } from './diffLines';

const diff = [
  'diff --git a/foo.ts b/foo.ts',
  'index 1111111..2222222 100644',
  '--- a/foo.ts',
  '+++ b/foo.ts',
  '@@ -1,3 +1,4 @@',
  ' line one',
  '+added',
  ' line two',
  '-removed',
  '+replacement',
  '@@ -10,2 +11,2 @@ fn main()',
  ' ctx a',
  ' ctx b',
  '',
].join('\n');

describe('annotateDiffLines', () => {
  it('returns nothing for empty input', () => {
    expect(annotateDiffLines('')).toEqual([]);
  });

  it('classifies git metadata and file headers as meta, hunk headers as hunk', () => {
    const kinds = annotateDiffLines(diff).map((l) => l.kind);
    expect(kinds.slice(0, 5)).toEqual(['meta', 'meta', 'meta', 'meta', 'hunk']);
    expect(kinds[10]).toBe('hunk');
  });

  it('tracks old/new line numbers through a mixed hunk', () => {
    const lines = annotateDiffLines(diff);
    // @@ -1,3 +1,4 @@ body: ctx, add, ctx, del, add
    expect(lines[5]).toMatchObject({ kind: 'ctx', oldLine: 1, newLine: 1 });
    expect(lines[6]).toMatchObject({ kind: 'add', oldLine: null, newLine: 2 });
    expect(lines[7]).toMatchObject({ kind: 'ctx', oldLine: 2, newLine: 3 });
    expect(lines[8]).toMatchObject({ kind: 'del', oldLine: 3, newLine: null });
    expect(lines[9]).toMatchObject({ kind: 'add', oldLine: null, newLine: 4 });
  });

  it('restarts numbering at each hunk header', () => {
    const lines = annotateDiffLines(diff);
    expect(lines[11]).toMatchObject({ kind: 'ctx', oldLine: 10, newLine: 11 });
    expect(lines[12]).toMatchObject({ kind: 'ctx', oldLine: 11, newLine: 12 });
  });

  it('treats the trailing blank line after the last hunk as plain context', () => {
    const lines = annotateDiffLines(diff);
    expect(lines[13]).toMatchObject({ kind: 'ctx', oldLine: null, newLine: null });
  });

  it('defaults an omitted hunk count to one line', () => {
    const lines = annotateDiffLines(['@@ -3 +3 @@', '-old', '+new'].join('\n'));
    expect(lines[1]).toMatchObject({ kind: 'del', oldLine: 3 });
    expect(lines[2]).toMatchObject({ kind: 'add', newLine: 3 });
  });

  it('handles add-only hunks starting at line 1 of a new file', () => {
    const lines = annotateDiffLines(
      ['--- /dev/null', '+++ b/new.ts', '@@ -0,0 +1,2 @@', '+first', '+second'].join('\n'),
    );
    expect(lines[0].kind).toBe('meta');
    expect(lines[3]).toMatchObject({ kind: 'add', newLine: 1 });
    expect(lines[4]).toMatchObject({ kind: 'add', newLine: 2 });
  });

  it('does not mistake a deleted line starting with -- for a file header', () => {
    const lines = annotateDiffLines(['@@ -5,1 +5,0 @@', '---- separator'].join('\n'));
    expect(lines[1]).toMatchObject({ kind: 'del', oldLine: 5, newLine: null });
  });

  it('marks the no-newline annotation as meta without consuming a line number', () => {
    const lines = annotateDiffLines(
      ['@@ -1,2 +1,2 @@', ' keep', '-old', '\\ No newline at end of file', '+new'].join('\n'),
    );
    expect(lines[3]).toMatchObject({ kind: 'meta', oldLine: null, newLine: null });
    expect(lines[4]).toMatchObject({ kind: 'add', newLine: 2 });
  });
});
