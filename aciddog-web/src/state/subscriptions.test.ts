import { describe, expect, it } from 'vitest';

import type { SubmanAccount } from '../api/types';
import {
  HARNESSES_FOR_PROVIDER,
  HOME_HARNESS,
  PROVIDERS_FOR_HARNESS,
  SUBMAN_PROVIDERS,
  accountHarnesses,
} from '../api/types';
import {
  accountsNeedingEnable,
  accountsUsableBy,
  findAccount,
  qualifySubscription,
} from './subscriptions';

const account = (over: Partial<SubmanAccount>): SubmanAccount => ({
  provider: 'claude',
  name: 'work',
  active: false,
  label: null,
  plan: null,
  models: [],
  created_at: '',
  last_used_at: '',
  ...over,
});

describe('capability maps', () => {
  it('derives the reverse map and home harnesses consistently', () => {
    for (const provider of SUBMAN_PROVIDERS) {
      const home = HOME_HARNESS[provider];
      // A home harness (when the provider has one) is always supported;
      // zai has none — pi/omp consume its API key from the snapshot.
      if (home) expect(HARNESSES_FOR_PROVIDER[provider]).toContain(home);
      for (const harness of HARNESSES_FOR_PROVIDER[provider]) {
        expect(PROVIDERS_FOR_HARNESS[harness]).toContain(provider);
      }
    }
    expect(HOME_HARNESS.zai).toBeUndefined();
    expect(PROVIDERS_FOR_HARNESS.pi).toEqual(expect.arrayContaining(['claude', 'openai', 'zai']));
    expect(PROVIDERS_FOR_HARNESS.opencode).toBeUndefined();
  });

  it('defaults account harnesses to the provider home harness', () => {
    expect(accountHarnesses(account({}))).toEqual(['claude']);
    expect(accountHarnesses(account({ harnesses: ['claude', 'pi'] }))).toEqual(['claude', 'pi']);
    expect(accountHarnesses(account({ provider: 'zai' }))).toEqual([]);
  });
});

describe('accountsUsableBy', () => {
  const accounts = [
    account({ provider: 'claude', name: 'work', harnesses: ['claude', 'pi'] }),
    account({ provider: 'claude', name: 'personal' }), // home only
    account({ provider: 'openai', name: 'work', harnesses: ['codex', 'pi'] }),
  ];

  it('filters by provider support and per-account enablement', () => {
    expect(accountsUsableBy('claude', accounts).map((a) => a.name)).toEqual(['work', 'personal']);
    expect(accountsUsableBy('pi', accounts).map((a) => `${a.provider}/${a.name}`)).toEqual([
      'claude/work',
      'openai/work',
    ]);
    expect(accountsUsableBy('copilot', accounts)).toEqual([]);
    expect(accountsUsableBy('unknown', accounts)).toEqual([]);
  });

  it('lists supported-but-unenabled accounts for the picker hint', () => {
    const zai = account({ provider: 'zai', name: 'glm' }); // no harnesses enabled
    expect(
      accountsNeedingEnable('omp', [...accounts, zai]).map((a) => `${a.provider}/${a.name}`),
    ).toEqual(['claude/work', 'claude/personal', 'openai/work', 'zai/glm']);
    expect(accountsNeedingEnable('claude', accounts)).toEqual([]);
    expect(accountsUsableBy('omp', [zai])).toEqual([]);
  });

  it('finds accounts by bare or qualified ref', () => {
    expect(findAccount('claude/work', 'pi', accounts)?.provider).toBe('claude');
    expect(findAccount('personal', 'claude', accounts)?.name).toBe('personal');
    expect(findAccount('work', 'copilot', accounts)).toBeUndefined();
    expect(findAccount('', 'claude', accounts)).toBeUndefined();
  });

  it('qualifies bare refs only when unambiguous', () => {
    expect(qualifySubscription('personal', 'claude', accounts)).toBe('claude/personal');
    // 'work' matches two providers on pi: left alone.
    expect(qualifySubscription('work', 'pi', accounts)).toBe('work');
    // Already qualified or unknown: unchanged.
    expect(qualifySubscription('claude/work', 'pi', accounts)).toBe('claude/work');
    expect(qualifySubscription('ghost', 'claude', accounts)).toBe('ghost');
    expect(qualifySubscription('', 'claude', accounts)).toBe('');
  });
});
