#!/usr/bin/env bash
# Tests for the `bridge-ensure-dist` justfile recipe and the `bridge-build`
# guard that deliberately does NOT use it (t-5df8457c0a47).
#
# No cargo, no pnpm, no network: each case copies the REAL justfile into a
# throwaway aciddog-web-shaped fixture and puts stub `cargo`/`pnpm` on PATH, so
# what is under test is the recipe text as shipped — dependencies, ordering and
# the guard message — rather than a paraphrase of it. A stub also lets a case
# assert that cargo was never reached, which is the whole point of the guard.
#
# The headline cases are the two halves of the fix: a tree with no `dist/` must
# still be able to COMPILE the bridge (rust-embed resolves `bridge/../dist` at
# compile time, so a fresh worktree could not run `bridge-test` at all), while
# `bridge-build`, which embeds the SPA for real, must refuse rather than ship a
# binary serving a blank page.
set -uo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
real_web=$(cd -- "$script_dir/.." && pwd)

tmp_root=$(mktemp -d)
trap 'rm -rf "$tmp_root"' EXIT

failures=0
current=
case_n=0

start() {
	current=$1
	printf '• %s\n' "$current"
}

fail() {
	failures=$((failures + 1))
	printf '  FAIL: %s\n' "$*" >&2
	[ -z "${last_output:-}" ] || printf '  --- output ---\n%s\n  --------------\n' "$last_output" >&2
}

# A fixture is a minimal aciddog-web: the real justfile, a `bridge/` for the
# recipes to `cd` into, and stubs for the tools the recipes shell out to. The
# stubs log their argv so a case can assert what a recipe reached.
fixture() {
	case_n=$((case_n + 1))
	web=$tmp_root/case$case_n
	mkdir -p "$web/bridge" "$web/bin"
	cp "$real_web/justfile" "$web/justfile"
	for tool in cargo pnpm; do
		cat >"$web/bin/$tool" <<-EOF
			#!/usr/bin/env bash
			printf '$tool %s\n' "\$*" >>"$web/tools.log"
		EOF
		chmod +x "$web/bin/$tool"
	done
	: >"$web/tools.log"
}

# Run a recipe of the fixture's justfile. --working-directory is what the
# recipes' relative `cd bridge` resolves against; source_directory() stays the
# justfile's own directory, which is what the recipes under test use.
run() {
	last_output=$(PATH="$web/bin:$PATH" timeout 60 \
		just --justfile "$web/justfile" --working-directory "$web" "$@" 2>&1)
	last_status=$?
	return 0
}

expect_ok() {
	[ "$last_status" -eq 0 ] || fail "expected exit 0, got $last_status"
}

expect_fail() {
	[ "$last_status" -ne 0 ] || fail 'expected a non-zero exit, got 0'
	[ "$last_status" -ne 124 ] || fail 'the recipe timed out'
}

expect_output() {
	case $last_output in
	*"$1"*) ;;
	*) fail "expected the output to mention '$1'" ;;
	esac
}

expect_dist() {
	[ -d "$web/dist" ] || fail 'expected dist/ to exist'
}

expect_no_dist() {
	[ ! -e "$web/dist" ] || fail 'expected dist/ NOT to be created'
}

expect_tool() {
	if ! grep -qF -- "$1" "$web/tools.log"; then
		last_output=$(cat "$web/tools.log")
		fail "expected a tool invocation matching '$1'"
	fi
}

expect_no_tool() {
	if [ -s "$web/tools.log" ]; then
		last_output=$(cat "$web/tools.log")
		fail 'expected no tool to be invoked at all'
	fi
}

# A stand-in for a real `pnpm build` output: a few files in nested dirs, so the
# non-destructive case has something to lose.
populate_dist() {
	mkdir -p "$web/dist/assets"
	printf '<!doctype html>\n<title>real</title>\n' >"$web/dist/index.html"
	printf 'console.log(1)\n' >"$web/dist/assets/index-abc123.js"
	printf 'svg\n' >"$web/dist/favicon.svg"
}

# The listing a non-destructive recipe must not change: every path, its bytes
# and its mtime.
dist_state() {
	(cd "$web/dist" && find . -printf '%p %s %T@\n' | LC_ALL=C sort)
}

# --- compiling recipes work without a dist ---------------------------------

start 'bridge-test creates a missing dist and still runs the suite'
fixture
run bridge-test
expect_ok
expect_dist
expect_tool 'cargo test'

start 'bridge-lint creates a missing dist and still runs clippy'
fixture
run bridge-lint
expect_ok
expect_dist
expect_tool 'cargo clippy --all-targets -- -D warnings'

start 'the dev recipe creates a missing dist too'
fixture
run bridge
expect_ok
expect_dist
expect_tool 'cargo run'

start 'dev-all creates a missing dist too'
fixture
run dev-all
expect_ok
expect_dist
expect_tool 'pnpm dev'

start 'the created dist is empty — it is a compile stub, not a build'
fixture
run bridge-test
expect_ok
if [ ! -d "$web/dist" ] || [ -n "$(ls -A "$web/dist" 2>/dev/null)" ]; then
	fail 'expected the created dist/ to be an empty directory'
fi

start 'running twice is idempotent'
fixture
run bridge-test
run bridge-test
expect_ok
expect_dist

# --- a real dist is never touched ------------------------------------------

start 'a real dist is left byte-identical'
fixture
populate_dist
before=$(dist_state)
run bridge-test
expect_ok
after=$(dist_state)
if [ "$before" != "$after" ]; then
	last_output=$(printf 'before:\n%s\nafter:\n%s\n' "$before" "$after")
	fail 'the recipe modified an existing dist/'
fi

start 'a real dist survives bridge-lint as well'
fixture
populate_dist
before=$(dist_state)
run bridge-lint
expect_ok
[ "$before" = "$(dist_state)" ] || fail 'the recipe modified an existing dist/'

# --- recipes that must NOT get the stub ------------------------------------

start 'bridge-fmt-check does not create a dist (rustfmt never compiles)'
fixture
run bridge-fmt-check
expect_ok
expect_no_dist
expect_tool 'cargo fmt --check'

start 'bridge-fmt does not create a dist either'
fixture
run bridge-fmt
expect_ok
expect_no_dist

# --- the release build refuses instead of embedding an empty SPA -----------

start 'bridge-build with no dist fails, naming dist and the fix'
fixture
run bridge-build
expect_fail
expect_output 'dist/index.html'
expect_output 'just aciddog-web::build'
expect_no_tool
expect_no_dist

start 'bridge-build with an empty dist fails the same way'
fixture
mkdir -p "$web/dist"
run bridge-build
expect_fail
expect_output 'just aciddog-web::build'
expect_no_tool

start 'bridge-build with a real dist proceeds to cargo'
fixture
populate_dist
run bridge-build
expect_ok
expect_tool 'cargo build --release'

if [ "$failures" -eq 0 ]; then
	printf '\nbridge-ensure-dist: all tests passed\n'
else
	printf '\nbridge-ensure-dist: %s test(s) failed\n' "$failures" >&2
fi
exit $((failures > 0))
