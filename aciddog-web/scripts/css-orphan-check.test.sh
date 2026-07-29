#!/usr/bin/env bash
# Tests for scripts/css-orphan-check.mjs. No network and no dependency on the
# real tree: each case builds a throwaway aciddog-web-shaped fixture (an
# index.tsx importing stylesheets, a src/ emitting markup, a node_modules with
# a linked package) and points the script at it with the ACIDDOG_CSS_CHECK_*
# hooks.
#
# The headline cases are `an emitted class with no rule fails` and `a deleted
# rule fails` — reproducing the ecc6575 shape the check exists to catch — plus
# both directions of the baseline ratchet, without which the baseline file is
# worthless within a year.
set -uo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
subject=$script_dir/css-orphan-check.mjs

tmp_root=$(mktemp -d)
trap 'rm -rf "$tmp_root"' EXIT

failures=0
current=

start() {
	current=$1
	printf '• %s\n' "$current"
}

fail() {
	failures=$((failures + 1))
	printf '  FAIL: %s\n' "$*" >&2
	[ -z "${last_output:-}" ] || printf '  --- output ---\n%s\n  --------------\n' "$last_output" >&2
}

# Run the script under test against the current fixture, capturing both streams.
run() {
	last_output=$(ACIDDOG_CSS_CHECK_WEB_DIR=$web ACIDDOG_CSS_CHECK_BASELINE=$baseline \
		node "$subject" "$@" 2>&1)
	last_status=$?
	return 0
}

expect_ok() {
	[ "$last_status" -eq 0 ] || fail "expected success, got exit $last_status"
}

# Exit 1 is a finding; exit 2 is "the check could not run". They are different
# failures and the script must not conflate them.
expect_finding() {
	[ "$last_status" -eq 1 ] || fail "expected exit 1 (a finding), got exit $last_status"
}

expect_config_error() {
	[ "$last_status" -eq 2 ] || fail "expected exit 2 (cannot run), got exit $last_status"
}

expect_output() {
	case $last_output in
	*"$1"*) ;;
	*) fail "output does not mention '$1'" ;;
	esac
}

expect_no_output() {
	case $last_output in
	*"$1"*) fail "output should not mention '$1'" ;;
	esac
}

# A minimal aciddog-web: index.tsx importing one linked-package sheet and one
# relative sheet, one component, an empty baseline. Mirrors the real layout —
# an @scope/pkg with an `exports` map reached through a symlink, exactly like
# the @forge/* link: deps.
new_fixture() {
	fixture=$(mktemp -d "$tmp_root/fixture.XXXXXX")
	web=$fixture/aciddog-web
	baseline=$fixture/baseline.txt
	mkdir -p "$web/src/components" "$web/src/forge" "$fixture/pkgs/ui/styles" "$web/node_modules/@acme"
	ln -s ../../../pkgs/ui "$web/node_modules/@acme/ui"

	cat >"$fixture/pkgs/ui/package.json" <<-'EOF'
		{ "name": "@acme/ui", "exports": { "./styles.css": "./styles/console.css" } }
	EOF
	cat >"$fixture/pkgs/ui/styles/console.css" <<-'EOF'
		.fbtn { border: 0; }
		.fbadge { color: red; }
	EOF
	cat >"$web/src/forge/custom.css" <<-'EOF'
		.panel { display: grid; }
		.panel-head { font-weight: 600; }
	EOF
	cat >"$web/src/index.tsx" <<-'EOF'
		import '@acme/ui/styles.css';
		import './forge/custom.css';
	EOF
	cat >"$web/src/components/Panel.tsx" <<-'EOF'
		export default function Panel() {
		  return (
		    <section class="panel">
		      <div class="panel-head">
		        <button class="fbtn">go</button>
		      </div>
		    </section>
		  );
		}
	EOF
	: >"$baseline"
}

# --- the case this check exists for ----------------------------------------

start 'a clean fixture passes'
new_fixture
run
expect_ok
expect_output 'no unstyled classes'

start 'an emitted class with no rule anywhere fails and names an emitting file:line'
new_fixture
printf '<div class="brand-new-thing" />;\n' >"$web/src/components/New.tsx"
run
expect_finding
expect_output '.brand-new-thing'
expect_output 'components/New.tsx:1'

start 'deleting a rule that markup still emits fails — the ecc6575 shape'
new_fixture
grep -v '^\.panel-head' "$web/src/forge/custom.css" >"$web/src/forge/custom.css.new"
mv "$web/src/forge/custom.css.new" "$web/src/forge/custom.css"
run
expect_finding
expect_output '.panel-head'
expect_output 'components/Panel.tsx:4'

start 'restoring the rule passes again'
new_fixture
run
expect_ok

start 'a class defined only in a sheet index.tsx does NOT import still fails'
new_fixture
printf '.orphan-only-here { color: blue; }\n' >"$fixture/pkgs/ui/styles/unimported.css"
printf '<div class="orphan-only-here" />;\n' >"$web/src/components/New.tsx"
run
expect_finding
expect_output '.orphan-only-here'

start 'every emitter site is reported, not just the first'
new_fixture
cat >"$web/src/components/New.tsx" <<-'EOF'
	<div class="repeated" />;
	<div class="repeated" />;
EOF
run
expect_finding
expect_output '2x'
expect_output 'components/New.tsx:1'
expect_output 'components/New.tsx:2'

# --- baseline + ratchet ----------------------------------------------------

start 'a baselined class is allowed to be unstyled'
new_fixture
printf '<div class="known-orphan" />;\n' >"$web/src/components/New.tsx"
printf '# a comment\nknown-orphan   # hook: test selector\n' >"$baseline"
run
expect_ok
expect_output '1 baselined'

start 'ratchet: a baselined class that becomes styled fails'
new_fixture
printf '<div class="known-orphan" />;\n' >"$web/src/components/New.tsx"
printf 'known-orphan  # hook\n' >"$baseline"
printf '.known-orphan { color: green; }\n' >>"$web/src/forge/custom.css"
run
expect_finding
expect_output 'now styled'
expect_output 'Delete these lines'

start 'ratchet: a baselined class nothing emits any more fails'
new_fixture
printf 'never-emitted  # hook\n' >"$baseline"
run
expect_finding
expect_output 'no longer emitted'
expect_output 'Delete these lines'

start 'a baseline entry that is not a class token is a config error'
new_fixture
printf '.leading-dot-is-wrong\n' >"$baseline"
run
expect_config_error
expect_output 'is not a class token'

start 'a duplicated baseline entry is a config error'
new_fixture
printf 'dupe\ndupe\n' >"$baseline"
run
expect_config_error
expect_output 'listed twice'

# --- the sheet list tracks index.tsx ---------------------------------------

start 'adding a CSS import to index.tsx is picked up without editing the script'
new_fixture
printf '<div class="late-arrival" />;\n' >"$web/src/components/New.tsx"
printf '.late-arrival { color: teal; }\n' >"$web/src/forge/extra.css"
run
expect_finding
expect_output '.late-arrival'
printf "import './forge/extra.css';\n" >>"$web/src/index.tsx"
run
expect_ok

start 'an import in index.tsx that resolves nowhere fails loudly, never silently'
new_fixture
printf "import './forge/missing.css';\n" >>"$web/src/index.tsx"
run
expect_config_error
expect_output 'resolves to a file that does not exist'

start 'a subpath the package does not export fails loudly'
new_fixture
printf "import '@acme/ui/nope.css';\n" >>"$web/src/index.tsx"
run
expect_config_error
expect_output 'is not exported by @acme/ui'

start 'an import of a package that is not installed fails loudly'
new_fixture
printf "import '@acme/missing/styles.css';\n" >>"$web/src/index.tsx"
run
expect_config_error
expect_output 'not installed'

start 'a package with no exports map resolves the subpath as a plain file'
new_fixture
mkdir -p "$fixture/pkgs/legacy"
printf '{ "name": "legacy", "main": "legacy.css" }\n' >"$fixture/pkgs/legacy/package.json"
printf '.legacy-thing { color: grey; }\n' >"$fixture/pkgs/legacy/legacy.css"
ln -s ../../pkgs/legacy "$web/node_modules/legacy"
printf "import 'legacy/legacy.css';\n" >>"$web/src/index.tsx"
printf '<div class="legacy-thing" />;\n' >"$web/src/components/New.tsx"
run
expect_ok

start 'an index.tsx importing no stylesheets at all is a config error'
new_fixture
: >"$web/src/index.tsx"
run
expect_config_error
expect_output 'imports no stylesheets'

# --- extraction rules (spec §2.3) ------------------------------------------

start 'template-literal classes: the literal parts are checked'
new_fixture
printf '<div class={`panel ${x} unstyled-literal`} />;\n' >"$web/src/components/New.tsx"
run
expect_finding
expect_output '.unstyled-literal'

start 'template-literal prefixes are dropped, not reported as classes'
new_fixture
printf '<div class={`fbadge fbadge-${tone}`} />;\n' >"$web/src/components/New.tsx"
run
expect_ok
run --verbose
expect_output 'fbadge-'

start 'classList keys are checked, quoted and bare'
new_fixture
printf '<div classList={{ "quoted-orphan": a, bare_orphan: b, panel: c }} />;\n' \
	>"$web/src/components/New.tsx"
run
expect_finding
expect_output '.quoted-orphan'
expect_output '.bare_orphan'

start 'computed classList keys are dropped — they are unresolvable'
new_fixture
printf '<div classList={{ [`tone-${t}`]: true }} />;\n' >"$web/src/components/New.tsx"
run
expect_ok

start 'a class attribute split over several lines is still read'
new_fixture
cat >"$web/src/components/New.tsx" <<-'EOF'
	<div
	  class="panel
	         wrapped-orphan"
	/>;
EOF
run
expect_finding
expect_output '.wrapped-orphan'

start 'test files and tests/ directories are ignored — fixtures emit throwaway markup'
new_fixture
printf '<div class="fixture-only" />;\n' >"$web/src/components/New.test.tsx"
mkdir -p "$web/src/tests"
printf '<div class="another-fixture" />;\n' >"$web/src/tests/helper.tsx"
run
expect_ok
expect_no_output 'fixture-only'
expect_no_output 'another-fixture'

# --- misc ------------------------------------------------------------------

start '--verbose lists the sheets in index.tsx load order'
new_fixture
run --verbose
expect_ok
expect_output '@acme/ui/styles.css'
expect_output './forge/custom.css'

start 'a missing baseline file is a config error, not a silent pass'
new_fixture
rm -f "$baseline"
run
expect_config_error
expect_output 'cannot read the baseline'

if [ "$failures" -eq 0 ]; then
	printf '\ncss-orphan-check.mjs: all tests passed\n'
else
	printf '\ncss-orphan-check.mjs: %s test(s) failed\n' "$failures" >&2
fi
exit $((failures > 0))
