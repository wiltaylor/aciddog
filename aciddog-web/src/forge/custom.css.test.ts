/**
 * Source-order invariants for custom.css.
 *
 * `scripts/css-orphan-check.mjs` proves a class is defined *somewhere*; it says
 * nothing about *where*. `.finput` (t-4f42e8dc20a5) is a base rule that two
 * existing single-class rules are meant to keep overriding — equal specificity,
 * so source order is the only thing deciding the winner. Move the block down
 * past them and the orphan check still passes while the Subscriptions add-row
 * silently jumps from 11px/140px to 13px/32px. That regression is invisible to
 * tsc, eslint and the orphan check alike, hence this test.
 */
import { describe, expect, it } from 'vitest';

// `?raw` gives the file verbatim, source order intact — a plain CSS import
// would be injected as a stylesheet, and reading it off `document` would lose
// the ordering this test exists to check. Typed by vite/client, so no
// @types/node dependency just to read one file.
import css from './custom.css?raw';

/** Offset of a rule's selector at the start of a line, i.e. its own block. */
function ruleOffset(selector: string): number {
  const at = css.search(new RegExp(`^\\${selector}\\s*\\{`, 'm'));
  expect(at, `no top-level rule for ${selector}`).toBeGreaterThanOrEqual(0);
  return at;
}

describe('.finput', () => {
  it('is defined, with the forge chrome a bare control has nothing to inherit', () => {
    const block = css.slice(ruleOffset('.finput'));
    const body = block.slice(block.indexOf('{'), block.indexOf('}'));
    // The symptom was a white browser-default box in a dark modal, so the
    // background/border/radius trio is the fix; height keeps it level with a
    // forge-wrapped .ffield-input beside it.
    expect(body).toContain('background: var(--bg-1)');
    expect(body).toContain('border: 1px solid var(--border)');
    expect(body).toContain('border-radius:');
    expect(body).toContain('height: var(--h-md)');
    expect(css).toMatch(/^\.finput:focus\s*\{/m);
  });

  // `.sub-models-input` (SubscriptionsPanel) and `.mail-compose-body`
  // (WorkspaceMail) are co-modifiers of the same specificity that must win.
  it.each(['.sub-models-input', '.mail-compose-body'])(
    'is declared above %s so that rule keeps overriding it',
    (selector) => {
      expect(ruleOffset('.finput')).toBeLessThan(ruleOffset(selector));
    },
  );
});
