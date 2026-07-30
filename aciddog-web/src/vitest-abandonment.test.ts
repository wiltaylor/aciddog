/**
 * Guards the two things that keep an abandoned test from corrupting the next
 * one (t-ea12003ef322).
 *
 * The failure mode is not local: when a test exceeds `testTimeout`, vitest
 * fails it and moves on but does NOT stop it — the body is a promise and keeps
 * running, so its later statements execute *while the next test runs* and
 * anything it does to a global lands on that test's stubs. One slow test on a
 * loaded machine therefore surfaces as a false failure somewhere else, with a
 * stack frame pointing at innocent code. That is what made `subman.test.ts`
 * report `expected "vi.fn()" to be called 2 times, but got 3 times` on CI-shaped
 * hardware while passing every time on demand.
 *
 * Both fixes are one line each and both read like something removable, which is
 * exactly why they are asserted here rather than left to a comment:
 *
 *  - `subman.test.ts` warms its module graph at file scope, where no
 *    `testTimeout` applies. Delete it and the cold transform goes back inside
 *    the first test's budget (measured 39ms vs 1ms for its siblings).
 *  - `vite.config.ts` sets a `testTimeout` far above vitest's 5s default, which
 *    is the guard for the other 37 files that have the same exposure.
 *
 * Deliberately assertions over *source text*, not over the running config: the
 * invariant is that the checked-in files declare this, and a debugger passing
 * `--testTimeout=20` by hand (the regression recipe for this ticket) must not
 * trip a gate for doing so.
 */
import { describe, expect, it } from 'vitest';

// `?raw` reads the files verbatim. vite.config.ts sits outside src/, so it is
// also why this test needs that file in the Dockerfile `web` stage allowlist —
// it is already there (tsc's root set is src/, and it follows imports out).
import submanTestSource from './state/subman.test.ts?raw';
import viteConfigSource from '../vite.config.ts?raw';

describe('subman.test.ts', () => {
  it('pays its module-graph transform at file scope, not inside a test body', () => {
    // Must be top-level: indented would mean it moved into a test or a helper,
    // where testTimeout applies again and the fix is undone.
    expect(submanTestSource).toMatch(/^await import\('\.\/subman'\);$/m);
  });

  it('still re-imports per test, so the singleton reset is not what got removed', () => {
    // The warm-up must not have been "simplified" into replacing freshSubman():
    // two tests depend on a genuinely fresh module, not just a fresh signal.
    expect(submanTestSource).toContain('vi.resetModules()');
  });
});

describe('vite.config.ts', () => {
  it('sets a testTimeout well above the 5s default', () => {
    const declared = /testTimeout:\s*([0-9_]+)/.exec(viteConfigSource);
    expect(declared, 'no testTimeout in vite.config.ts — see this file’s header').not.toBeNull();
    const ms = Number(declared![1].replace(/_/g, ''));
    // 15s is the floor the spec settled on; the default 5s is what failed.
    expect(ms).toBeGreaterThanOrEqual(15_000);
  });
});
