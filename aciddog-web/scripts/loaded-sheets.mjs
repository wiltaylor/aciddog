// The stylesheets aciddog-web actually loads, derived from `src/index.tsx`.
//
// WHY THIS IS A MODULE AND NOT A COPY IN EACH CONSUMER
// Two gates need the same list: scripts/css-orphan-check.mjs (is every emitted
// class defined by some loaded sheet?) and src/css-cascade.test.tsx (does the
// resolved cascade on the witnessed elements still look as recorded?). A second
// hardcoded copy would drift, and it would drift toward FALSE NEGATIVES — a
// sheet the app loads but a gate does not read is a rule the gate silently
// believes does not exist. So the list is derived once, here, from the file the
// bundler itself reads.
//
// Hand-maintaining it would rot the first time someone adds an import. Anything
// index.tsx imports that does not resolve is a hard error, never a quiet skip.

import { readFileSync, existsSync, realpathSync } from 'node:fs';
import { dirname, join, resolve, isAbsolute } from 'node:path';

/** @typedef {(message: string, ...detail: string[]) => never} Fail */

/** @type {Fail} */
const throwOnFailure = (message, ...detail) => {
  throw new Error([message, ...detail].join('\n'));
};

/**
 * Every `.css` specifier imported by `file`, in source order.
 * @param {string} file
 * @param {Fail} fail
 * @param {(p: string) => string} rel
 * @returns {string[]}
 */
function cssImportsOf(file, fail, rel) {
  let text;
  try {
    text = readFileSync(file, 'utf8');
  } catch {
    return fail(`cannot read the entry module at ${rel(file)}`);
  }
  const specs = [];
  for (const m of text.matchAll(/\bimport\s+(?:[^'";]*\bfrom\s*)?['"]([^'"]+\.css)['"]/g))
    specs.push(m[1]);
  return specs;
}

/**
 * Walk up from `fromDir` looking for node_modules/<name>.
 * @param {string} name
 * @param {string} fromDir
 * @returns {string | null}
 */
function packageDirOf(name, fromDir) {
  for (let dir = fromDir; ; dir = dirname(dir)) {
    const candidate = join(dir, 'node_modules', name);
    if (existsSync(join(candidate, 'package.json'))) return candidate;
    if (dir === dirname(dir)) return null;
  }
}

/**
 * Collapse an `exports` entry (string, condition object or array) to a path.
 * @param {unknown} entry
 * @returns {string | null}
 */
function exportTarget(entry) {
  if (typeof entry === 'string') return entry;
  if (Array.isArray(entry)) {
    for (const e of entry) {
      const t = exportTarget(e);
      if (t) return t;
    }
    return null;
  }
  if (entry && typeof entry === 'object') {
    // Vite loads these through the browser/import graph; `style` first because
    // that is what a CSS-only subpath would use if a package ever declared it.
    for (const condition of ['style', 'browser', 'import', 'default', 'node'])
      if (condition in entry) {
        const t = exportTarget(/** @type {Record<string, unknown>} */ (entry)[condition]);
        if (t) return t;
      }
  }
  return null;
}

/**
 * Resolve one import specifier the way the bundler would.
 * @param {string} spec
 * @param {string} fromFile
 * @param {Fail} fail
 * @param {(p: string) => string} rel
 * @returns {string}
 */
function resolveSpecifier(spec, fromFile, fail, rel) {
  if (spec.startsWith('.') || isAbsolute(spec)) return resolve(dirname(fromFile), spec);

  const parts = spec.split('/');
  const name = spec.startsWith('@') ? parts.slice(0, 2).join('/') : parts[0];
  const subpath = spec.slice(name.length + 1);
  const pkgDir = packageDirOf(name, dirname(fromFile));
  if (!pkgDir) fail(`"${spec}" is imported by ${rel(fromFile)} but ${name} is not installed`);

  const manifestFile = join(/** @type {string} */ (pkgDir), 'package.json');
  let manifest;
  try {
    manifest = JSON.parse(readFileSync(manifestFile, 'utf8'));
  } catch {
    return fail(`${rel(manifestFile)} is not valid JSON or cannot be read`);
  }

  const { exports } = manifest;
  if (exports && typeof exports === 'object' && !Array.isArray(exports)) {
    const key = subpath ? `./${subpath}` : '.';
    if (!(key in exports))
      fail(
        `"${spec}" is not exported by ${name}`,
        `  ${rel(manifestFile)} "exports" has no "${key}" — the app could not import this either.`,
      );
    const target = exportTarget(exports[key]);
    if (!target) fail(`"${spec}" maps to no usable target in ${name}'s "exports"`);
    return resolve(/** @type {string} */ (pkgDir), /** @type {string} */ (target));
  }
  // No exports map: legacy resolution, the subpath is just a file in the package.
  return join(/** @type {string} */ (pkgDir), subpath);
}

/** @typedef {{ spec: string, file: string }} LoadedSheet */

/**
 * The stylesheets `<webDir>/src/index.tsx` imports, in load order.
 *
 * Globbing forge's `styles/` instead would count six sheets this app never
 * loads (charts, blocks, code, grid, graph, kanban) — a class defined only
 * there would score "styled" and render unstyled.
 *
 * @param {string} webDir aciddog-web root
 * @param {{ fail?: Fail, rel?: (p: string) => string }} [options]
 *   `fail` is called on any resolution failure and must not return (it defaults
 *   to throwing); `rel` shortens paths in those messages.
 * @returns {LoadedSheet[]} `file` is the realpath — the @forge/* packages are
 *   pnpm `link:` deps, so the node_modules path would hide which sibling
 *   checkout the rules came from.
 */
export function loadedSheets(webDir, options = {}) {
  const fail = options.fail ?? throwOnFailure;
  const rel = options.rel ?? ((p) => p);
  const entryFile = join(webDir, 'src/index.tsx');

  const sheets = cssImportsOf(entryFile, fail, rel).map((spec) => {
    const file = resolveSpecifier(spec, entryFile, fail, rel);
    if (!existsSync(file))
      fail(
        `"${spec}" (imported by ${rel(entryFile)}) resolves to a file that does not exist`,
        `  ${rel(file)}`,
      );
    return { spec, file: realpathSync(file) };
  });
  if (sheets.length === 0)
    fail(`${rel(entryFile)} imports no stylesheets — every class would look unstyled`);
  return sheets;
}
