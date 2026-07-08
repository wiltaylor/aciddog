// Normalizers for the loosely-shaped JSON the agent CLIs emit. The bridge
// passes CLI output through verbatim (JSON when parseable, else `{raw}`);
// these shape it for rendering without trusting any particular schema.

export interface MarketplaceRow {
  name: string;
  source: string;
}

export interface CatalogEntry {
  name: string;
  description: string;
  version: string;
}

export interface InstalledRow {
  name: string;
  marketplace: string;
  enabled: boolean | null; // null = the CLI doesn't report it
  scope: string;
}

function asRecord(v: unknown): Record<string, unknown> | null {
  return v !== null && typeof v === 'object' && !Array.isArray(v)
    ? (v as Record<string, unknown>)
    : null;
}

function str(v: unknown): string {
  return typeof v === 'string' ? v : '';
}

function sourceLabel(v: unknown): string {
  if (typeof v === 'string') return v;
  const o = asRecord(v);
  if (!o) return '';
  // claude known_marketplaces.json: {source: {source: "github", repo: "a/b"}};
  // omp marketplaces.json rows carry sourceUri.
  return str(o.repo) || str(o.url) || str(o.path) || str(o.sourceUri) || str(o.source);
}

function rowSource(e: Record<string, unknown>): string {
  return str(e.repo) || str(e.url) || str(e.path) || str(e.sourceUri) || sourceLabel(e.source);
}

/** Marketplace lists: an array of rows (claude `marketplace list --json`), a
 *  wrapper object with a `marketplaces` array (omp's marketplaces.json), or an
 *  object keyed by name (claude's known_marketplaces.json). */
export function normalizeMarketplaces(v: unknown): MarketplaceRow[] | null {
  if (Array.isArray(v)) {
    return v
      .map((e) => asRecord(e))
      .filter((e): e is Record<string, unknown> => !!e)
      .map((e) => ({ name: str(e.name) || str(e.id), source: rowSource(e) }))
      .filter((e) => e.name);
  }
  const o = asRecord(v);
  if (o && Array.isArray(o.marketplaces)) {
    return normalizeMarketplaces(o.marketplaces);
  }
  if (o && !('raw' in o)) {
    const rows = Object.entries(o).map(([name, entry]) => ({
      name,
      source: sourceLabel(asRecord(entry)?.source ?? entry),
    }));
    return rows;
  }
  return null;
}

/** Catalogs: claude/omp marketplace.json (`{plugins: [...]}`), a plain array,
 *  or npm-search output (array of packages). */
export function normalizeCatalog(v: unknown): CatalogEntry[] | null {
  const o = asRecord(v);
  const arr = Array.isArray(v) ? v : Array.isArray(o?.plugins) ? o.plugins : null;
  if (!arr) return null;
  return arr
    .map((e) => asRecord(e))
    .filter((e): e is Record<string, unknown> => !!e)
    .map((e) => ({
      name: str(e.name) || str(e.displayName),
      description: str(e.description),
      version: str(e.version),
    }))
    .filter((e) => e.name);
}

/** Installed plugins: claude `plugin list --json` (array), or object keyed by
 *  `plugin@marketplace` (settings-style maps). */
export function normalizeInstalled(v: unknown): InstalledRow[] | null {
  if (Array.isArray(v)) {
    return v
      .map((e) => asRecord(e))
      .filter((e): e is Record<string, unknown> => !!e)
      .map((e) => {
        const full = str(e.name) || str(e.id) || str(e.plugin);
        const [name, marketplace] = splitSpec(full, str(e.marketplace));
        return {
          name,
          marketplace,
          enabled: typeof e.enabled === 'boolean' ? e.enabled : null,
          scope: str(e.scope),
        };
      })
      .filter((e) => e.name);
  }
  const o = asRecord(v);
  if (o && !('raw' in o)) {
    return Object.entries(o).map(([spec, val]) => {
      const [name, marketplace] = splitSpec(spec, '');
      return {
        name,
        marketplace,
        enabled: typeof val === 'boolean' ? val : null,
        scope: '',
      };
    });
  }
  return null;
}

function splitSpec(spec: string, fallbackMarketplace: string): [string, string] {
  const at = spec.indexOf('@');
  if (at > 0) return [spec.slice(0, at), spec.slice(at + 1)];
  return [spec, fallbackMarketplace];
}

/** The bridge wraps unparseable CLI output as {raw}; surface it as-is. */
export function rawText(v: unknown): string | null {
  const o = asRecord(v);
  return o && typeof o.raw === 'string' ? o.raw : null;
}
