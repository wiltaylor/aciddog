// Pure helpers for multi-harness subscription references. A stored agent-def
// subscription is either a legacy bare account name or the qualified
// `provider/name` form — pi/omp can run several providers' subscriptions, so
// new saves always use the qualified form.

import type { SubmanAccount } from '../api/types';
import { PROVIDERS_FOR_HARNESS, accountHarnesses } from '../api/types';

// Accounts a harness can run under: the provider supports the harness AND
// the account has it enabled.
export function accountsUsableBy(harness: string, accounts: SubmanAccount[]): SubmanAccount[] {
  const providers = PROVIDERS_FOR_HARNESS[harness] ?? [];
  return accounts.filter(
    (a) => (providers as string[]).includes(a.provider) && accountHarnesses(a).includes(harness),
  );
}

export const subscriptionKey = (a: SubmanAccount) => `${a.provider}/${a.name}`;

// Accounts whose provider supports the harness but which don't have it
// enabled yet — shown disabled in pickers so the "toggle it in Settings →
// Subscriptions" step is discoverable instead of the account just missing.
export function accountsNeedingEnable(harness: string, accounts: SubmanAccount[]): SubmanAccount[] {
  const providers = PROVIDERS_FOR_HARNESS[harness] ?? [];
  return accounts.filter(
    (a) => (providers as string[]).includes(a.provider) && !accountHarnesses(a).includes(harness),
  );
}

// The account a (bare or qualified) ref points at for a harness.
export function findAccount(
  ref: string,
  harness: string,
  accounts: SubmanAccount[],
): SubmanAccount | undefined {
  if (!ref) return undefined;
  const usable = accountsUsableBy(harness, accounts);
  return usable.find((a) => subscriptionKey(a) === ref) ?? usable.find((a) => a.name === ref);
}

// Normalize a stored ref to the qualified form when exactly one usable
// account matches; otherwise return it unchanged (pickers keep unknown
// values selectable instead of silently dropping them).
export function qualifySubscription(
  ref: string,
  harness: string,
  accounts: SubmanAccount[],
): string {
  if (!ref || ref.includes('/')) return ref;
  const matches = accountsUsableBy(harness, accounts).filter((a) => a.name === ref);
  return matches.length === 1 ? subscriptionKey(matches[0]) : ref;
}
