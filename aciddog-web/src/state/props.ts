import { createEffect, createMemo, untrack } from 'solid-js';

// Solid compiles a JSX prop like `workspaceId={w().id}` into a getter, so
// reading `props.workspaceId` in a tracked scope subscribes to everything the
// getter touches — including the memo over the session store it was derived
// from. The session store refetches /api/state on every background
// `state_changed` event, so such a source can notify with an *unchanged*
// value and re-run the effect. `createEffect(on(() => props.x, …))` does not
// help: the tracked source is still the memo, and value-equality is applied at
// the signal/memo level, not to the derived expression.
//
// Routing the value through a memo restores value semantics — a memo only
// propagates when its result actually changes (default `===`) — so effects
// that tear down user-entered state (open editors, half-typed inputs) fire on
// a real change only. The callback runs untracked: what it reads (other
// props, signals) must not become a dependency of the guard.
export function createValueEffect<T>(value: () => T, run: (value: T) => void): void {
  const current = createMemo(value);
  createEffect(() => {
    const next = current();
    untrack(() => run(next));
  });
}
