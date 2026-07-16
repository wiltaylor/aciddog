import { describe, expect, it } from 'vitest';

import { createResourceList } from './resourceList';

// A fetcher whose promises resolve/reject on demand, in any order.
function manualFetcher<T>() {
  const pending: Array<{ resolve: (rows: T[]) => void; reject: (e: unknown) => void }> = [];
  const fetcher = () =>
    new Promise<T[]>((resolve, reject) => {
      pending.push({ resolve, reject });
    });
  return { fetcher, pending };
}

describe('createResourceList', () => {
  it('starts empty, idle and without an error', () => {
    const list = createResourceList<string>(() => Promise.resolve([]));
    expect(list.items()).toEqual([]);
    expect(list.error()).toBeNull();
    expect(list.loading()).toBe(false);
  });

  it('reload toggles loading and lands the fetched rows', async () => {
    const { fetcher, pending } = manualFetcher<string>();
    const list = createResourceList(fetcher);

    const done = list.reload();
    expect(list.loading()).toBe(true); // synchronously, before the fetch settles

    pending[0].resolve(['a', 'b']);
    await done;
    expect(list.items()).toEqual(['a', 'b']);
    expect(list.error()).toBeNull();
    expect(list.loading()).toBe(false);
  });

  it('a failure keeps the message instead of collapsing into a silent empty list', async () => {
    const list = createResourceList<string>(() => Promise.reject(new Error('bridge down')));
    await list.reload();
    expect(list.items()).toEqual([]);
    expect(list.error()).toBe('bridge down');
    expect(list.loading()).toBe(false);
  });

  it('stringifies non-Error rejections', async () => {
    const list = createResourceList<string>(() => Promise.reject('nope'));
    await list.reload();
    expect(list.error()).toBe('nope');
  });

  it('the next successful reload clears a previous error', async () => {
    let fail = true;
    const list = createResourceList<string>(() =>
      fail ? Promise.reject(new Error('boom')) : Promise.resolve(['x']),
    );
    await list.reload();
    expect(list.error()).toBe('boom');

    fail = false;
    await list.reload();
    expect(list.items()).toEqual(['x']);
    expect(list.error()).toBeNull();
  });

  it('an overlapping reload wins over the earlier one, whichever settles last', async () => {
    const { fetcher, pending } = manualFetcher<string>();
    const list = createResourceList(fetcher);

    const first = list.reload();
    const second = list.reload();

    // The newer request lands first; the stale response must not overwrite it.
    pending[1].resolve(['new']);
    await second;
    expect(list.items()).toEqual(['new']);

    pending[0].resolve(['old']);
    await first;
    expect(list.items()).toEqual(['new']);
    expect(list.loading()).toBe(false);
  });

  it('a stale failure cannot clobber the newer result either', async () => {
    const { fetcher, pending } = manualFetcher<string>();
    const list = createResourceList(fetcher);

    const first = list.reload();
    const second = list.reload();

    pending[1].resolve(['fresh']);
    await second;
    pending[0].reject(new Error('stale failure'));
    await first;

    expect(list.items()).toEqual(['fresh']);
    expect(list.error()).toBeNull();
  });

  it('set replaces the rows, clears the error and outranks an in-flight reload', async () => {
    const { fetcher, pending } = manualFetcher<string>();
    const list = createResourceList(fetcher);

    const inflight = list.reload();
    list.set(['from-mutation']);
    expect(list.items()).toEqual(['from-mutation']);
    expect(list.loading()).toBe(false);

    pending[0].resolve(['stale fetch']);
    await inflight;
    expect(list.items()).toEqual(['from-mutation']);
  });
});
