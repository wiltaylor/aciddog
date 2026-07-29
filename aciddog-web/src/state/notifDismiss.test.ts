import { beforeEach, describe, expect, it } from 'vitest';

import { addDismissed, loadDismissed, pruneDismissed, saveDismissed } from './notifDismiss';

describe('notification dismissals', () => {
  beforeEach(() => localStorage.clear());

  it('round-trips through localStorage', () => {
    saveDismissed(['agent-a1', 'task-b-t1']);
    expect(loadDismissed()).toEqual(['agent-a1', 'task-b-t1']);
  });

  it('survives an empty, missing or corrupt store', () => {
    expect(loadDismissed()).toEqual([]);
    localStorage.setItem('aciddog.notif.dismissed', 'not json');
    expect(loadDismissed()).toEqual([]);
    localStorage.setItem('aciddog.notif.dismissed', '{"a":1}');
    expect(loadDismissed()).toEqual([]);
    localStorage.setItem('aciddog.notif.dismissed', '["agent-a1", 7, null]');
    expect(loadDismissed()).toEqual(['agent-a1']);
  });

  it('adds without duplicating, so dismissing twice is idempotent', () => {
    const once = addDismissed([], ['agent-a1']);
    expect(addDismissed(once, ['agent-a1'])).toEqual(['agent-a1']);
    expect(addDismissed(once, ['mail-m1', 'agent-a1'])).toEqual(['mail-m1', 'agent-a1']);
  });

  it('caps the stored set so it cannot grow without bound', () => {
    const many = Array.from({ length: 250 }, (_, i) => `agent-a${i}`);
    const capped = addDismissed([], many);
    expect(capped).toHaveLength(200);
    // The oldest go first — a just-dismissed entry must never be forgotten.
    expect(capped[0]).toBe('agent-a50');
    expect(capped.at(-1)).toBe('agent-a249');
    saveDismissed(many);
    expect(loadDismissed()).toHaveLength(200);
  });

  describe('pruning', () => {
    const seen = (keys: string[]) => (key: string) => keys.includes(key);

    it('keeps a dismissal while its condition still holds', () => {
      expect(pruneDismissed(['agent-a1'], new Set(['agent-a1']), seen(['agent-a1']))).toEqual([
        'agent-a1',
      ]);
    });

    it('drops it once the condition passes, so a recurrence notifies again', () => {
      // The agent is still known — it just isn't blocked any more.
      expect(pruneDismissed(['agent-a1'], new Set(), seen(['agent-a1']))).toEqual([]);
    });

    it('keeps a dismissal whose subject it cannot see', () => {
      // Nothing has loaded yet (a page reload) or the card is on another
      // board: absence from the live set proves nothing.
      expect(pruneDismissed(['task-b-t1'], new Set(), seen([]))).toEqual(['task-b-t1']);
    });
  });
});
