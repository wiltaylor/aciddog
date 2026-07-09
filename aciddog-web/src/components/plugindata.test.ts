import { describe, expect, it } from 'vitest';

import { normalizeCatalog, normalizeInstalled, normalizeMarketplaces, rawText } from './plugindata';

describe('normalizeMarketplaces', () => {
  it('maps arrays of rows', () => {
    const rows = normalizeMarketplaces([
      { name: 'acme', source: { source: 'github', repo: 'acme/plugins' } },
      { name: 'local', source: '/home/x/mkt' },
      { bogus: true },
    ]);
    expect(rows).toEqual([
      { name: 'acme', source: 'acme/plugins' },
      { name: 'local', source: '/home/x/mkt' },
    ]);
  });

  it('unwraps omp marketplaces.json wrapper objects', () => {
    const rows = normalizeMarketplaces({
      marketplaces: [{ name: 'claude-code-plugins', sourceUri: 'anthropics/claude-code' }],
      version: 1,
    });
    expect(rows).toEqual([{ name: 'claude-code-plugins', source: 'anthropics/claude-code' }]);
  });

  it('maps name-keyed objects (known_marketplaces.json shape)', () => {
    const rows = normalizeMarketplaces({
      'my-tools': { source: { source: 'github', repo: 'org/tools' } },
    });
    expect(rows).toEqual([{ name: 'my-tools', source: 'org/tools' }]);
  });

  it('returns null for raw/unparseable output', () => {
    expect(normalizeMarketplaces({ raw: 'plain text' })).toBeNull();
    expect(normalizeMarketplaces('nope')).toBeNull();
  });
});

describe('normalizeCatalog', () => {
  it('reads marketplace.json plugin arrays', () => {
    const entries = normalizeCatalog({
      name: 'acme',
      plugins: [
        { name: 'formatter', description: 'Formats', version: '1.0' },
        { displayName: 'Named Only' },
      ],
    });
    expect(entries).toEqual([
      { name: 'formatter', description: 'Formats', version: '1.0' },
      { name: 'Named Only', description: '', version: '' },
    ]);
  });

  it('reads plain arrays (npm search shape)', () => {
    const entries = normalizeCatalog([{ name: 'pkg', description: 'd', version: '2.0.0' }]);
    expect(entries).toEqual([{ name: 'pkg', description: 'd', version: '2.0.0' }]);
  });

  it('returns null when there is no array to read', () => {
    expect(normalizeCatalog({ raw: 'text' })).toBeNull();
  });
});

describe('normalizeInstalled', () => {
  it('splits plugin@marketplace specs in arrays', () => {
    const rows = normalizeInstalled([
      { name: 'fmt@acme', enabled: true, scope: 'user' },
      { name: 'solo', marketplace: 'mkt' },
    ]);
    expect(rows).toEqual([
      { name: 'fmt', marketplace: 'acme', enabled: true, scope: 'user' },
      { name: 'solo', marketplace: 'mkt', enabled: null, scope: '' },
    ]);
  });

  it('reads enabledPlugins-style maps', () => {
    const rows = normalizeInstalled({ 'fmt@acme': true, 'off@acme': false });
    expect(rows).toEqual([
      { name: 'fmt', marketplace: 'acme', enabled: true, scope: '' },
      { name: 'off', marketplace: 'acme', enabled: false, scope: '' },
    ]);
  });
});

describe('rawText', () => {
  it('unwraps the bridge raw fallback and nothing else', () => {
    expect(rawText({ raw: 'cli output' })).toBe('cli output');
    expect(rawText({ plugins: [] })).toBeNull();
    expect(rawText('str')).toBeNull();
  });
});
