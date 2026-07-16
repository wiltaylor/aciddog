// Back/forward history for the in-app browser (components/Browser.tsx),
// extracted so the stack semantics are unit-testable: push truncates any
// forward entries, back/forward only move the cursor, and the suppress flag
// keeps programmatic navigations (initial load, back/forward, refresh, URL-bar
// go) from being re-recorded when the iframe's load event fires — only
// user-initiated link clicks inside the iframe push.

import { createSignal } from 'solid-js';

export interface BrowserHistory {
  current: () => string;
  canBack: () => boolean;
  canForward: () => boolean;
  entries: () => string[];
  index: () => number;
  /** Record a new navigation: drops any forward entries, then appends. */
  push: (url: string) => void;
  /** Move back one entry; returns the new current URL, or null at the edge. */
  back: () => string | null;
  /** Move forward one entry; returns the new current URL, or null at the edge. */
  forward: () => string | null;
  /** Arm the suppress flag before a programmatic src change so the load it
   * triggers doesn't push. */
  suppressNext: () => void;
  /** Feed the URL the iframe actually landed on (null = unreadable, e.g. a
   * cross-origin redirect). Pushes only when unsuppressed and different from
   * the current entry; always disarms the suppress flag. Returns whether it
   * pushed. */
  recordLoad: (url: string | null) => boolean;
}

export function createBrowserHistory(initial?: string): BrowserHistory {
  const [stack, setStack] = createSignal<string[]>(initial ? [initial] : []);
  const [idx, setIdx] = createSignal(initial ? 0 : -1);
  // The first iframe load is always programmatic (initial src or first go).
  let suppress = true;

  const current = () => stack()[idx()];

  const push = (url: string) => {
    const next = stack().slice(0, idx() + 1);
    next.push(url);
    setStack(next);
    setIdx(next.length - 1);
  };

  return {
    current,
    canBack: () => idx() > 0,
    canForward: () => idx() < stack().length - 1,
    entries: stack,
    index: idx,
    push,
    back: () => {
      if (idx() <= 0) return null;
      setIdx(idx() - 1);
      return current();
    },
    forward: () => {
      if (idx() >= stack().length - 1) return null;
      setIdx(idx() + 1);
      return current();
    },
    suppressNext: () => {
      suppress = true;
    },
    recordLoad: (url) => {
      if (!url) {
        suppress = false;
        return false;
      }
      if (suppress) {
        suppress = false;
        return false;
      }
      if (url === current()) return false;
      push(url);
      return true;
    },
  };
}
