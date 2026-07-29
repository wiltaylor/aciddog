// Dismissed notification-bell entries, persisted in localStorage.
//
// Bell entries are pure derived state — an agent is blocked, a card asks a
// question, mail is unread — so there is nothing server-side to "clear" for
// most of them. Dismissal is therefore a local hide, keyed by the entry's
// stable key (`agent-<id>`, `task-q-<id>`, `mail-<id>`, …).
//
// Two things keep that from becoming a permanent mute:
//
//   * a key is dropped again as soon as its condition stops holding, so the
//     *same* condition arising later notifies afresh (dismissing "task X is
//     blocked" must not silence task X forever); and
//   * the stored list is capped, because a key whose subject we can no longer
//     see — a card on a board we are not viewing, an agent record the daemon
//     dropped — has to be kept, and those would otherwise accumulate.

const STORAGE_KEY = 'aciddog.notif.dismissed';

// Newest last. Well past any plausible number of live notifications, small
// enough that the stored value stays trivial.
const MAX_KEYS = 200;

export function loadDismissed(): string[] {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return cap(parsed.filter((k): k is string => typeof k === 'string'));
  } catch {
    // Unparseable or unavailable storage is not worth an error path: the
    // bell simply shows everything.
    return [];
  }
}

export function saveDismissed(keys: string[]): void {
  try {
    localStorage.setItem(STORAGE_KEY, JSON.stringify(cap(keys)));
  } catch {
    // Private-mode / quota failures: the dismissal still holds for this page.
  }
}

// Add keys, newest last, without duplicating an existing one.
export function addDismissed(stored: string[], keys: string[]): string[] {
  const added = new Set(keys);
  return cap([...stored.filter((k) => !added.has(k)), ...keys]);
}

// Drop dismissals whose condition has passed, so it notifies again if it
// recurs. `live` is every key the bell would show *before* filtering, so a
// still-true condition stays dismissed. `observable` answers whether we can
// currently see the entry's subject at all — a key we cannot judge is kept,
// which is what makes a dismissal survive a page reload (the stores are still
// empty when the bell first renders) and a board switch (another board's
// cards are simply not loaded).
export function pruneDismissed(
  stored: string[],
  live: ReadonlySet<string>,
  observable: (key: string) => boolean,
): string[] {
  return stored.filter((key) => live.has(key) || !observable(key));
}

function cap(keys: string[]): string[] {
  return keys.length > MAX_KEYS ? keys.slice(keys.length - MAX_KEYS) : keys;
}
