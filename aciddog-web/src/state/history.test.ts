import { describe, expect, it } from 'vitest';

import { createBrowserHistory } from './history';

describe('createBrowserHistory', () => {
  it('starts on the initial entry, or empty without one', () => {
    const h = createBrowserHistory('http://a');
    expect(h.entries()).toEqual(['http://a']);
    expect(h.index()).toBe(0);
    expect(h.current()).toBe('http://a');
    expect(h.canBack()).toBe(false);
    expect(h.canForward()).toBe(false);

    const empty = createBrowserHistory();
    expect(empty.entries()).toEqual([]);
    expect(empty.index()).toBe(-1);
    expect(empty.canBack()).toBe(false);
    expect(empty.canForward()).toBe(false);
  });

  it('push appends and moves the cursor to the new entry', () => {
    const h = createBrowserHistory('http://a');
    h.push('http://b');
    h.push('http://c');
    expect(h.entries()).toEqual(['http://a', 'http://b', 'http://c']);
    expect(h.current()).toBe('http://c');
    expect(h.canBack()).toBe(true);
    expect(h.canForward()).toBe(false);
  });

  it('back and forward move the cursor without recording, null at the edges', () => {
    const h = createBrowserHistory('http://a');
    h.push('http://b');
    h.push('http://c');

    expect(h.back()).toBe('http://b');
    expect(h.back()).toBe('http://a');
    expect(h.back()).toBeNull(); // at the oldest entry
    expect(h.current()).toBe('http://a');
    expect(h.canForward()).toBe(true);

    expect(h.forward()).toBe('http://b');
    expect(h.forward()).toBe('http://c');
    expect(h.forward()).toBeNull(); // at the newest entry
    // Nothing was added or removed by moving around.
    expect(h.entries()).toEqual(['http://a', 'http://b', 'http://c']);
  });

  it('a push after going back truncates the forward entries', () => {
    const h = createBrowserHistory('http://a');
    h.push('http://b');
    h.push('http://c');
    h.back();
    h.back(); // now on a, with b/c ahead
    h.push('http://d');
    expect(h.entries()).toEqual(['http://a', 'http://d']);
    expect(h.current()).toBe('http://d');
    expect(h.canForward()).toBe(false);
  });

  it('the very first load is suppressed (initial iframe src is programmatic)', () => {
    const h = createBrowserHistory('http://a');
    expect(h.recordLoad('http://a')).toBe(false);
    expect(h.entries()).toEqual(['http://a']);
  });

  it('recordLoad pushes an in-page navigation once the suppress flag is spent', () => {
    const h = createBrowserHistory('http://a');
    h.recordLoad('http://a'); // initial load, suppressed
    expect(h.recordLoad('http://a/next')).toBe(true);
    expect(h.entries()).toEqual(['http://a', 'http://a/next']);
    expect(h.current()).toBe('http://a/next');
  });

  it('suppressNext swallows exactly one load — navigating via back/forward never pushes', () => {
    const h = createBrowserHistory('http://a');
    h.recordLoad('http://a');
    h.recordLoad('http://b'); // link click → pushed

    // Browser.tsx back(): move the cursor, arm suppress, reload the target.
    expect(h.back()).toBe('http://a');
    h.suppressNext();
    expect(h.recordLoad('http://a')).toBe(false);
    expect(h.entries()).toEqual(['http://a', 'http://b']);
    expect(h.index()).toBe(0);

    // …and forward() likewise.
    expect(h.forward()).toBe('http://b');
    h.suppressNext();
    expect(h.recordLoad('http://b')).toBe(false);
    expect(h.entries()).toEqual(['http://a', 'http://b']);
    expect(h.index()).toBe(1);
  });

  it('recordLoad dedups a reload of the current entry', () => {
    const h = createBrowserHistory('http://a');
    h.recordLoad('http://a'); // spend the initial suppress
    expect(h.recordLoad('http://a')).toBe(false); // same URL again — no push
    expect(h.entries()).toEqual(['http://a']);
  });

  it('an unreadable load (cross-origin) disarms the suppress flag without pushing', () => {
    const h = createBrowserHistory('http://a');
    h.suppressNext();
    expect(h.recordLoad(null)).toBe(false);
    expect(h.entries()).toEqual(['http://a']);
    // The flag was consumed: the next readable load records normally.
    expect(h.recordLoad('http://b')).toBe(true);
    expect(h.entries()).toEqual(['http://a', 'http://b']);
  });
});
