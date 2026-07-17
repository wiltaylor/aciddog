// Unified-diff line annotation: classify every rendered line (the CSS class
// DiffView paints with) and track old/new file line numbers through hunks so
// review comments can anchor to real lines. Pure — unit-tested in
// diffLines.test.ts.

export type DiffLineKind = 'hunk' | 'meta' | 'add' | 'del' | 'ctx';

export interface AnnotatedDiffLine {
  text: string;
  kind: DiffLineKind;
  // Line number in the pre-change file (del/ctx lines inside hunks).
  oldLine: number | null;
  // Line number in the post-change file (add/ctx lines inside hunks).
  newLine: number | null;
}

const HUNK_RE = /^@@ -(\d+)(?:,(\d+))? \+(\d+)(?:,(\d+))? @@/;

export function annotateDiffLines(text: string): AnnotatedDiffLine[] {
  const out: AnnotatedDiffLine[] = [];
  if (!text) return out;
  // Position counters inside the current hunk, plus how many old/new lines
  // the hunk header still owes us — a line is "inside a hunk" while either
  // count is positive, so `---`-looking deletions never get mistaken for
  // file headers (and vice versa).
  let oldNo = 0;
  let newNo = 0;
  let oldLeft = 0;
  let newLeft = 0;
  for (const line of text.split('\n')) {
    const m = HUNK_RE.exec(line);
    if (m) {
      oldNo = parseInt(m[1], 10);
      newNo = parseInt(m[3], 10);
      // An omitted count (`@@ -3 +3 @@`) means 1 line.
      oldLeft = m[2] === undefined ? 1 : parseInt(m[2], 10);
      newLeft = m[4] === undefined ? 1 : parseInt(m[4], 10);
      out.push({ text: line, kind: 'hunk', oldLine: null, newLine: null });
      continue;
    }
    if (oldLeft > 0 || newLeft > 0) {
      if (line.startsWith('+')) {
        out.push({ text: line, kind: 'add', oldLine: null, newLine: newNo });
        newNo += 1;
        newLeft -= 1;
      } else if (line.startsWith('-')) {
        out.push({ text: line, kind: 'del', oldLine: oldNo, newLine: null });
        oldNo += 1;
        oldLeft -= 1;
      } else if (line.startsWith('\\')) {
        // "\ No newline at end of file" — an annotation, not file content.
        out.push({ text: line, kind: 'meta', oldLine: null, newLine: null });
      } else {
        out.push({ text: line, kind: 'ctx', oldLine: oldNo, newLine: newNo });
        oldNo += 1;
        newNo += 1;
        oldLeft -= 1;
        newLeft -= 1;
      }
      continue;
    }
    out.push({ text: line, kind: headerKind(line), oldLine: null, newLine: null });
  }
  return out;
}

// Classification for lines outside hunks: git metadata and the ---/+++ file
// headers are meta, anything else renders as plain context.
function headerKind(l: string): DiffLineKind {
  if (l.startsWith('+++') || l.startsWith('---')) return 'meta';
  if (
    l.startsWith('diff ') ||
    l.startsWith('index ') ||
    l.startsWith('new file') ||
    l.startsWith('deleted file') ||
    l.startsWith('rename ') ||
    l.startsWith('similarity ')
  ) {
    return 'meta';
  }
  return 'ctx';
}
