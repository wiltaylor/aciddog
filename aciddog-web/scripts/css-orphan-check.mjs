#!/usr/bin/env node
// Fail the build when a CSS class is emitted by aciddog-web's markup but no
// loaded stylesheet defines it (t-7a83f33878f4).
//
// WHY THIS EXISTS
// `tsc` and `vitest` cannot see this class of regression: the class is still
// emitted correctly, it is just unstyled. ecc6575 deleted three unrelated CSS
// blocks in one hunk and shipped green; one of them (.notification-bell) sat
// undetected for eight days. For every class token emitted from
// aciddog-web/src, this asserts that at least one rule in the LOADED cascade
// mentions it. `emitters > 0 && definitions == 0` fails, unless the token is
// listed in css-orphan-baseline.txt.
//
// LIMITATIONS — read these before trusting a green run:
//
//   1. LOST OVERRIDES ARE INVISIBLE. This is the headline limitation. Run
//      against the tree ecc6575 broke, the check flags `.ws-chatlogs-embed`
//      and says NOTHING about `.remote-machine-row .fbadge`, because `.fbadge`
//      still has its base definition in forge console.css:143. A deleted
//      *override* of a still-defined class scores clean. "This check passes"
//      does NOT mean "CSS regressions are caught"; catching those needs a
//      cascade-aware tool, which is a different and much larger thing.
//   2. DYNAMICALLY SUFFIXED CLASSES ARE UNCHECKED. `class={`fbadge
//      fbadge-${tone}`}` yields the fragment `fbadge-`, which is dropped as a
//      template prefix, so `.fbadge-success` is never checked. Class names
//      built in a ternary (`class={x ? 'a' : 'b'}`) or assembled in a helper
//      are not seen either.
//   3. TOKEN PRESENCE, NOT SELECTOR REACHABILITY. A class mentioned anywhere
//      in any loaded sheet counts as defined, including inside a selector that
//      can never match the emitted markup.
//
// SCOPE
// Emitters: aciddog-web/src only, NOT the linked @forge/* sources. Scanning
// forge finds three real orphans (.fcheck-label, .fradio-label, .ftoggle-label
// in forge/packages/ui/src/forms.tsx), but none is fixable from this repo — a
// `just forge-bump` could turn aciddog red for a defect that needs a fix,
// review and merge in another repo first. forge's own gate owns forge's markup.
//
// Definitions: exactly the stylesheets `src/index.tsx` imports, derived from
// that file rather than hardcoded. Globbing forge's styles/ instead would
// count six sheets this app never loads (charts, blocks, code, grid, graph,
// kanban) — a class defined only there would score "styled" and render
// unstyled, i.e. a false negative in the exact failure mode this check exists
// to catch.
//
// USAGE
//   node scripts/css-orphan-check.mjs [--verbose]
// Exit: 0 clean, 1 findings, 2 the check itself could not run (an import in
// index.tsx that does not resolve, a missing sheet, a missing baseline).
//
// Test hooks, unset in normal use: ACIDDOG_CSS_CHECK_WEB_DIR overrides the
// aciddog-web root, ACIDDOG_CSS_CHECK_BASELINE overrides the baseline path.

import { readFileSync, readdirSync, existsSync, realpathSync } from 'node:fs';
import { dirname, join, relative, resolve, isAbsolute } from 'node:path';
import { fileURLToPath } from 'node:url';

const scriptDir = dirname(fileURLToPath(import.meta.url));
const webDir = resolve(process.env.ACIDDOG_CSS_CHECK_WEB_DIR ?? dirname(scriptDir));
const baselineFile = resolve(
  process.env.ACIDDOG_CSS_CHECK_BASELINE ?? join(scriptDir, 'css-orphan-baseline.txt'),
);
const entryFile = join(webDir, 'src/index.tsx');
const srcDir = join(webDir, 'src');
// Paths are reported relative to the repo root so forge sheets read as
// ../forge/packages/… instead of an absolute path nobody can paste anywhere.
const repoRoot = dirname(webDir);

const verbose = process.argv.includes('--verbose');
if (process.argv.includes('--help') || process.argv.includes('-h')) {
  console.log('usage: css-orphan-check.mjs [--verbose]');
  process.exit(0);
}

const rel = (p) => relative(repoRoot, p) || p;
const say = (...m) => console.log('css-orphan-check:', ...m);

/** Abort with exit 2: the check could not run, which is not the same as a finding. */
function die(message, ...detail) {
  console.error(`css-orphan-check: ${message}`);
  for (const d of detail) console.error(d);
  process.exit(2);
}

function read(file, what) {
  try {
    return readFileSync(file, 'utf8');
  } catch {
    return die(`cannot read ${what} at ${rel(file)}`);
  }
}

// --- the loaded cascade, derived from index.tsx ----------------------------
// Hand-maintaining this list would rot the first time someone adds an import,
// and it would rot silently toward false positives. Anything index.tsx imports
// that does not resolve is a hard error, never a quiet skip.

/** Every `.css` specifier imported by `file`, in source order. */
function cssImportsOf(file) {
  const text = read(file, 'the entry module');
  const specs = [];
  for (const m of text.matchAll(/\bimport\s+(?:[^'";]*\bfrom\s*)?['"]([^'"]+\.css)['"]/g))
    specs.push(m[1]);
  return specs;
}

/** Walk up from `fromDir` looking for node_modules/<name>. */
function packageDirOf(name, fromDir) {
  for (let dir = fromDir; ; dir = dirname(dir)) {
    const candidate = join(dir, 'node_modules', name);
    if (existsSync(join(candidate, 'package.json'))) return candidate;
    if (dir === dirname(dir)) return null;
  }
}

/** Collapse an `exports` entry (string, condition object or array) to a path. */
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
        const t = exportTarget(entry[condition]);
        if (t) return t;
      }
  }
  return null;
}

/** Resolve one import specifier the way the bundler would. */
function resolveSpecifier(spec, fromFile) {
  if (spec.startsWith('.') || isAbsolute(spec)) return resolve(dirname(fromFile), spec);

  const parts = spec.split('/');
  const name = spec.startsWith('@') ? parts.slice(0, 2).join('/') : parts[0];
  const subpath = spec.slice(name.length + 1);
  const pkgDir = packageDirOf(name, dirname(fromFile));
  if (!pkgDir) die(`"${spec}" is imported by ${rel(fromFile)} but ${name} is not installed`);

  const manifestFile = join(pkgDir, 'package.json');
  let manifest;
  try {
    manifest = JSON.parse(read(manifestFile, `${name}'s manifest`));
  } catch {
    return die(`${rel(manifestFile)} is not valid JSON`);
  }

  const { exports } = manifest;
  if (exports && typeof exports === 'object' && !Array.isArray(exports)) {
    const key = subpath ? `./${subpath}` : '.';
    if (!(key in exports))
      die(
        `"${spec}" is not exported by ${name}`,
        `  ${rel(manifestFile)} "exports" has no "${key}" — the app could not import this either.`,
      );
    const target = exportTarget(exports[key]);
    if (!target) die(`"${spec}" maps to no usable target in ${name}'s "exports"`);
    return resolve(pkgDir, target);
  }
  // No exports map: legacy resolution, the subpath is just a file in the package.
  return join(pkgDir, subpath);
}

const sheets = cssImportsOf(entryFile).map((spec) => {
  const file = resolveSpecifier(spec, entryFile);
  if (!existsSync(file))
    die(
      `"${spec}" (imported by ${rel(entryFile)}) resolves to a file that does not exist`,
      `  ${rel(file)}`,
    );
  // Through the symlink: @forge/* are pnpm `link:` deps, so reporting the
  // node_modules path would hide which sibling checkout the rules came from.
  return { spec, file: realpathSync(file) };
});
if (sheets.length === 0)
  die(`${rel(entryFile)} imports no stylesheets — every class would look unstyled`);

// --- emitters: every class token aciddog-web's own markup can produce ------

/** Source files that emit markup. Test fixtures emit throwaway class names. */
function sourceFiles(dir, out = []) {
  let entries;
  try {
    entries = readdirSync(dir, { withFileTypes: true });
  } catch {
    return die(`cannot read the source tree at ${rel(dir)}`);
  }
  for (const e of entries.sort((a, b) => a.name.localeCompare(b.name))) {
    const path = join(dir, e.name);
    if (e.isDirectory()) {
      if (e.name === 'node_modules' || e.name === 'dist' || /^tests?$/.test(e.name)) continue;
      sourceFiles(path, out);
    } else if (/\.tsx?$/.test(e.name) && !/\.test\.tsx?$/.test(e.name)) {
      out.push(path);
    }
  }
  return out;
}

/** token -> Set of "file:line" that emit it */
const emitters = new Map();
/** template-literal prefixes we deliberately dropped, reported under --verbose */
const droppedPrefixes = new Set();

function record(token, where) {
  // A class name, not a fragment: leading letter or underscore, no interpolation.
  if (!/^[a-zA-Z_][a-zA-Z0-9_-]*$/.test(token)) return;
  // Trailing dash: what is left of `` `fbadge fbadge-${tone}` `` once the
  // interpolation is stripped. A prefix, not a class — see limitation 2.
  if (token.endsWith('-')) {
    droppedPrefixes.add(token);
    return;
  }
  if (!emitters.has(token)) emitters.set(token, new Set());
  emitters.get(token).add(where);
}

/** Line number (1-based) of a character offset. */
function lineCounter(text) {
  const starts = [0];
  for (let i = text.indexOf('\n'); i !== -1; i = text.indexOf('\n', i + 1)) starts.push(i + 1);
  return (offset) => {
    let lo = 0;
    let hi = starts.length - 1;
    while (lo < hi) {
      const mid = (lo + hi + 1) >> 1;
      if (starts[mid] <= offset) lo = mid;
      else hi = mid - 1;
    }
    return lo + 1;
  };
}

const files = sourceFiles(srcDir);
for (const file of files) {
  const text = read(file, 'a source file');
  const lineAt = lineCounter(text);
  const at = (m) => `${file}:${lineAt(m.index)}`;

  // class="a b c" / class='a b' — split on whitespace, take all.
  for (const m of text.matchAll(/\bclass(?:Name)?\s*=\s*["']([^"']*)["']/g))
    for (const t of m[1].split(/\s+/)) record(t, at(m));

  // class={`a ${x} b`} — strip the ${…} spans, keep the literal remainder.
  for (const m of text.matchAll(/\bclass(?:Name)?\s*=\s*\{`([^`]*)`\}/g))
    for (const t of m[1].replace(/\$\{[^}]*\}/g, ' ').split(/\s+/)) record(t, at(m));

  // classList={{ 'a-b': cond, c: cond }} — quoted and bare keys. Computed keys
  // (`[expr]:`) match neither pattern and are dropped: they are unresolvable.
  for (const m of text.matchAll(/classList\s*=\s*\{\{([^}]*)\}/g)) {
    for (const k of m[1].matchAll(/['"]([^'"]+)['"]\s*:/g))
      for (const t of k[1].split(/\s+/)) record(t, at(m));
    for (const k of m[1].matchAll(/(?:^|,)\s*([a-zA-Z_][a-zA-Z0-9_]*)\s*:/g)) record(k[1], at(m));
  }
}

// --- definitions: any class token mentioned by a loaded sheet --------------

/** token -> the sheet that first mentions it */
const definitions = new Map();
for (const { file } of sheets)
  for (const m of read(file, 'a stylesheet').matchAll(/\.(-?[a-zA-Z_][a-zA-Z0-9_-]*)/g))
    if (!definitions.has(m[1])) definitions.set(m[1], file);

// --- baseline + ratchet ----------------------------------------------------
// The check does not pass on a clean tree: 15 tokens are emitted and unstyled
// today. They are born orphaned, not regressions (`git log -S` over custom.css
// finds no commit that ever added such a rule), so baselining them is honest.
// The ratchet keeps the file from becoming a write-only dumping ground: a line
// that is no longer true — the token is now styled, or no longer emitted at
// all — is itself a failure telling the author to delete it.

const baselineText = read(baselineFile, 'the baseline');
const baseline = new Set();
baselineText.split('\n').forEach((line, i) => {
  const token = line.replace(/#.*$/, '').trim();
  if (!token) return;
  if (!/^[a-zA-Z_][a-zA-Z0-9_-]*$/.test(token))
    die(`${rel(baselineFile)}:${i + 1}: "${token}" is not a class token`);
  if (baseline.has(token)) die(`${rel(baselineFile)}:${i + 1}: "${token}" is listed twice`);
  baseline.add(token);
});

const orphans = [...emitters.keys()].filter((t) => !definitions.has(t)).sort();
const unlisted = orphans.filter((t) => !baseline.has(t));
const nowStyled = [...baseline].filter((t) => definitions.has(t)).sort();
const noLongerEmitted = [...baseline].filter((t) => !emitters.has(t)).sort();

// --- report ---------------------------------------------------------------

if (verbose) {
  say(`aciddog-web root: ${rel(webDir)}`);
  say(`stylesheets, in ${rel(entryFile)} load order:`);
  for (const { spec, file } of sheets) console.log(`    ${spec.padEnd(28)} ${rel(file)}`);
  say(`baselined tokens: ${baseline.size}`);
  say(`dropped template prefixes: ${[...droppedPrefixes].sort().join(' ') || '(none)'}`);
}

const summary =
  `${files.length} source files, ${sheets.length} stylesheets, ` +
  `${emitters.size} emitted tokens, ${definitions.size} defined`;

if (unlisted.length === 0 && nowStyled.length === 0 && noLongerEmitted.length === 0) {
  say(`${summary} — no unstyled classes (${baseline.size} baselined)`);
  process.exit(0);
}

console.error(`css-orphan-check: ${summary}`);

if (unlisted.length > 0) {
  console.error(`\n  ${unlisted.length} class(es) emitted but not styled by any loaded sheet:\n`);
  for (const token of unlisted) {
    const sites = [...emitters.get(token)].sort();
    console.error(
      `    .${token.padEnd(26)} ${String(sites.length).padStart(2)}x  ${rel(sites[0])}`,
    );
    for (const s of sites.slice(1, 5)) console.error(`     ${' '.repeat(27)}     ${rel(s)}`);
    if (sites.length > 5) console.error(`     ${' '.repeat(27)}     …and ${sites.length - 5} more`);
  }
  console.error(
    '\n  Either add a rule for it, or — if the class is a JS/test selector or a\n' +
      `  wrapper that is never meant to be styled — add it to ${rel(baselineFile)}\n` +
      '  with a comment saying which.',
  );
}

if (nowStyled.length > 0) {
  console.error(`\n  ${nowStyled.length} baselined class(es) are now styled:\n`);
  for (const token of nowStyled)
    console.error(`    .${token.padEnd(26)} defined in ${rel(definitions.get(token))}`);
  console.error(`\n  Delete these lines from ${rel(baselineFile)} — they are covered now.`);
}

if (noLongerEmitted.length > 0) {
  console.error(`\n  ${noLongerEmitted.length} baselined class(es) are no longer emitted:\n`);
  for (const token of noLongerEmitted) console.error(`    .${token}`);
  console.error(`\n  Delete these lines from ${rel(baselineFile)} — nothing emits them.`);
}

process.exit(1);
