// The one mapping from a live aciddog-run agent state to a badge label +
// @forge/ui tone. It lives in its own module on purpose: session.ts, taskman.ts
// and overview.ts all need it, and session.ts imports taskman.ts — a helper
// hosted in either of those would put the other in a module cycle.

import type { AgentState } from '../api/types';

export type BadgeTone = 'neutral' | 'success' | 'warning' | 'danger' | 'info' | 'accent';

export interface AgentBadge {
  label: string;
  tone: BadgeTone;
}

// A reported state's badge. `null` for anything else — an unreported state
// means "up but hasn't said anything yet", and each caller labels that
// differently (a pane header shows nothing, an agent row says "online").
export function agentStateBadge(state: string | null | undefined): AgentBadge | null {
  switch (state) {
    case 'idle':
      return { label: 'idle', tone: 'success' };
    case 'working':
      return { label: 'working', tone: 'info' };
    case 'blocked':
      return { label: 'blocked', tone: 'warning' };
    case 'waiting_subagents':
      return { label: 'subagents', tone: 'neutral' };
    case 'error':
      return { label: 'error', tone: 'danger' };
    case 'auth':
      return { label: 'login required', tone: 'danger' };
    default:
      return null;
  }
}

// Badge for a known agent state (every `AgentState` has one).
export function agentBadge(state: AgentState): AgentBadge {
  return agentStateBadge(state) ?? { label: state, tone: 'neutral' };
}
