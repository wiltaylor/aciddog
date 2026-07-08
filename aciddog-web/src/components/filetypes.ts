// File-type → devicon class + a fallback language name for CodeMirror, keyed by
// extension (and a few exact filenames). Only devicon names that ship in the
// package are used; unknowns fall back to a generic file icon.

// extension → devicon base name (all have a `-plain` variant)
const EXT_ICON: Record<string, string> = {
  js: 'javascript', mjs: 'javascript', cjs: 'javascript',
  ts: 'typescript', mts: 'typescript', cts: 'typescript',
  jsx: 'react', tsx: 'react',
  py: 'python', pyw: 'python', pyi: 'python',
  rs: 'rust',
  go: 'go',
  rb: 'ruby', gemspec: 'ruby', erb: 'ruby',
  java: 'java', jar: 'java',
  c: 'c', h: 'c',
  cpp: 'cplusplus', cc: 'cplusplus', cxx: 'cplusplus', hpp: 'cplusplus', hh: 'cplusplus', hxx: 'cplusplus',
  cs: 'csharp',
  php: 'php',
  swift: 'swift',
  kt: 'kotlin', kts: 'kotlin',
  scala: 'scala', sc: 'scala',
  sh: 'bash', bash: 'bash', zsh: 'bash', fish: 'bash',
  html: 'html5', htm: 'html5', xhtml: 'html5',
  css: 'css3',
  scss: 'sass', sass: 'sass',
  less: 'less',
  json: 'json', jsonc: 'json', json5: 'json',
  yaml: 'yaml', yml: 'yaml',
  md: 'markdown', markdown: 'markdown', mdx: 'markdown',
  lua: 'lua',
  vue: 'vuejs',
  svelte: 'svelte',
  dart: 'dart',
  ex: 'elixir', exs: 'elixir', heex: 'elixir',
  clj: 'clojure', cljs: 'clojure', cljc: 'clojure', edn: 'clojure',
  hs: 'haskell', lhs: 'haskell',
  erl: 'erlang', hrl: 'erlang',
  elm: 'elm',
  ml: 'ocaml', mli: 'ocaml',
  fs: 'fsharp', fsx: 'fsharp', fsi: 'fsharp',
  r: 'r', rmd: 'r',
  pl: 'perl', pm: 'perl',
  sql: 'sqlite',
  graphql: 'graphql', gql: 'graphql',
  prisma: 'prisma',
  sol: 'solidity',
  zig: 'zig',
  nim: 'nim', nims: 'nim',
  cr: 'crystal',
  groovy: 'groovy', gradle: 'groovy',
  cmake: 'cmake',
  tf: 'terraform', tfvars: 'terraform',
  vim: 'vim',
  tex: 'latex',
  ps1: 'powershell', psm1: 'powershell', psd1: 'powershell',
  ipynb: 'jupyter',
  ico: 'html5', // no better icon; keep generic-ish
};

// exact filename → devicon base name
const NAME_ICON: Record<string, string> = {
  dockerfile: 'docker',
  containerfile: 'docker',
  '.gitignore': 'git', '.gitattributes': 'git', '.gitmodules': 'git',
  'package.json': 'nodejs', 'package-lock.json': 'npm', '.npmrc': 'npm',
  'cargo.toml': 'rust', 'cargo.lock': 'rust',
  'go.mod': 'go', 'go.sum': 'go',
  'nginx.conf': 'nginx',
  '.eslintrc': 'eslint', '.eslintrc.json': 'eslint', '.eslintrc.js': 'eslint',
  '.eslintrc.cjs': 'eslint', 'eslint.config.js': 'eslint', 'eslint.config.mjs': 'eslint',
  '.babelrc': 'babel', 'babel.config.js': 'babel',
  'bun.lockb': 'bun', 'deno.json': 'denojs', 'deno.jsonc': 'denojs',
};

function ext(name: string): string {
  const base = name.toLowerCase();
  const dot = base.lastIndexOf('.');
  return dot > 0 ? base.slice(dot + 1) : '';
}

/** Full devicon class for a filename, or null to use a generic icon. */
export function deviconClass(name: string): string | null {
  const lower = name.toLowerCase();
  const icon = NAME_ICON[lower] ?? EXT_ICON[ext(name)];
  return icon ? `devicon-${icon}-plain colored` : null;
}

// Fallback extension → CodeMirror language name (matchLanguageName) for types
// whose LanguageDescription filename patterns don't already match.
const EXT_LANG: Record<string, string> = {
  tsx: 'TSX', jsx: 'JSX', mjs: 'JavaScript', cjs: 'JavaScript',
  mts: 'TypeScript', cts: 'TypeScript',
  toml: 'TOML',
  vue: 'Vue', svelte: 'Svelte',
  zig: 'Zig', nim: 'Nim', cr: 'Crystal',
  gql: 'GraphQL', graphql: 'GraphQL',
  prisma: 'JavaScript',
  kt: 'Kotlin', kts: 'Kotlin',
  ex: 'Elixir', exs: 'Elixir', heex: 'HTML',
  jsonc: 'JSON', json5: 'JSON',
  sh: 'Shell', bash: 'Shell', zsh: 'Shell',
  yml: 'YAML',
  md: 'Markdown', mdx: 'Markdown',
  fs: 'F#', fsx: 'F#',
  ml: 'OCaml', mli: 'OCaml',
};

/** Best-effort CodeMirror language name for a filename when filename matching
 *  fails. May be null (→ no highlighting). */
export function fallbackLanguageName(name: string): string | null {
  return EXT_LANG[ext(name)] ?? null;
}
