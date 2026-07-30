#!/usr/bin/env bash
# Tests for the `web-ensure-deps` justfile preflight — the frontend half of
# "a fresh worktree cannot run the gate" (t-04934dfc7a06).
#
# No pnpm, no install, no network: each case copies the REAL justfile into a
# throwaway aciddog-web-shaped fixture and puts a stub `pnpm` (plus `cargo` and
# `node`) on PATH that logs its argv, so what is under test is the recipe text
# as shipped — the sentinel, the dependency list, the ordering and the failure
# message — rather than a paraphrase of it. The stub is also what lets a case
# assert pnpm was NEVER reached, which is the point of the sentinel: the
# already-installed path must not shell into pnpm at all (`pnpm -v` alone was
# measured at 22s on a loaded machine).
#
# The headline cases are the two halves of the fix: a tree with no
# `node_modules/` must install and then reach its own tool (without it,
# `pnpm exec tsc` dies as `Command "tsc" not found`, naming neither
# `pnpm install` nor `node_modules`), while an install that CANNOT succeed must
# fail naming `just aciddog-web::install` instead of falling through and
# reproducing that same confusing error.
#
# WHAT THE STUBS CANNOT TELL YOU, and it bit this file once. A stub `node` means
# the scripts a recipe invokes never actually execute, so this suite can prove
# which recipes DEPEND on the preflight but never that a recipe rightly does
# not. `web-css-check` was excluded here on the strength of `loaded-sheets.mjs`
# importing only `node:` builtins, and the stub happily agreed — while the real
# script resolves bare specifiers by walking `node_modules` and cannot run
# without one. When classifying a recipe, run it for real against a tree with no
# `node_modules`; the one case below that skips the stub (`loaded-sheets.mjs
# resolves through node_modules`) is what keeps that particular answer honest.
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

# A fixture is a minimal aciddog-web: the real justfile, a `pnpm-lock.yaml` for
# the sentinel to compare against, a `bridge/` for the Rust recipes to `cd`
# into, and stubs for the tools the recipes shell out to. The stubs log their
# argv so a case can assert what a recipe reached; the `pnpm` stub also
# emulates the one side effect the sentinel reads — a successful `install`
# writes `node_modules/.modules.yaml`.
#
# The lockfile is stamped with an explicit old mtime so "the state file is
# newer than the lockfile" is deterministic rather than a race with the clock.
fixture() {
	case_n=$((case_n + 1))
	web=$tmp_root/case$case_n
	mkdir -p "$web/bridge" "$web/bin"
	cp "$real_web/justfile" "$web/justfile"
	printf 'lockfileVersion: stub\n' >"$web/pnpm-lock.yaml"
	touch -d '2020-01-01 00:00:00' "$web/pnpm-lock.yaml"
	cat >"$web/bin/pnpm" <<-EOF
		#!/usr/bin/env bash
		printf 'pnpm %s\n' "\$*" >>"$web/tools.log"
		[ -z "\${STUB_PNPM_FAIL:-}" ] || exit 1
		if [ "\${1:-}" = install ]; then
			mkdir -p "$web/node_modules"
			: >"$web/node_modules/.modules.yaml"
		fi
	EOF
	for tool in cargo node; do
		cat >"$web/bin/$tool" <<-EOF
			#!/usr/bin/env bash
			printf '$tool %s\n' "\$*" >>"$web/tools.log"
		EOF
	done
	# The recipes that call a script of their own by path rather than through
	# PATH get a stub in place, so a case can assert they reach it without an
	# install.
	mkdir -p "$web/scripts"
	cat >"$web/scripts/favicon-check.sh" <<-EOF
		#!/usr/bin/env bash
		printf 'favicon-check.sh %s\n' "\$*" >>"$web/tools.log"
	EOF
	chmod +x "$web/bin/pnpm" "$web/bin/cargo" "$web/bin/node" "$web/scripts/favicon-check.sh"
	: >"$web/tools.log"
	stub_pnpm_fail=
}

# Pretend a previous install happened: `.modules.yaml` present and newer than
# the lockfile, which is the state the sentinel must treat as satisfied.
installed() {
	mkdir -p "$web/node_modules"
	touch -d '2025-01-01 00:00:00' "$web/node_modules/.modules.yaml"
}

# Pretend the tree was rebased onto a main that bumped a dependency: the state
# file exists but the lockfile has moved on since.
stale() {
	installed
	touch -d '2026-01-01 00:00:00' "$web/pnpm-lock.yaml"
}

# Run a recipe of the fixture's justfile. --working-directory is what the
# recipes' relative `cd bridge` resolves against; source_directory() stays the
# justfile's own directory, which is what the preflight uses.
run() {
	last_output=$(PATH="$web/bin:$PATH" STUB_PNPM_FAIL="${stub_pnpm_fail:-}" timeout 60 \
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

expect_tool() {
	if ! grep -qF -- "$1" "$web/tools.log"; then
		last_output=$(cat "$web/tools.log")
		fail "expected a tool invocation matching '$1'"
	fi
}

# The sentinel's whole job: on the already-installed path pnpm must not be
# invoked for the preflight. A recipe's OWN pnpm call (`pnpm exec tsc`) is
# fine — an install is not.
expect_installs() {
	local n
	n=$(grep -cF -- 'pnpm install' "$web/tools.log")
	if [ "$n" -ne "$1" ]; then
		last_output=$(cat "$web/tools.log")
		fail "expected $1 install(s), saw $n"
	fi
}

expect_no_pnpm() {
	if grep -qF -- 'pnpm ' "$web/tools.log"; then
		last_output=$(cat "$web/tools.log")
		fail 'expected pnpm never to be invoked'
	fi
}

# --- a tree that has never installed ---------------------------------------

start 'web-typecheck with no node_modules installs, then reaches tsc'
fixture
run web-typecheck
expect_ok
expect_installs 1
expect_tool 'pnpm install --frozen-lockfile'
expect_tool 'pnpm exec tsc --noEmit'
expect_output 'node_modules/ is missing'
expect_output 'pnpm install --frozen-lockfile'

start 'the install is frozen — the preflight can never rewrite pnpm-lock.yaml'
fixture
before=$(cat "$web/pnpm-lock.yaml")
run web-typecheck
expect_ok
expect_tool 'pnpm install --frozen-lockfile'
if grep -qE '^pnpm install$' "$web/tools.log"; then
	last_output=$(cat "$web/tools.log")
	fail 'the preflight ran a non-frozen `pnpm install`'
fi
[ "$before" = "$(cat "$web/pnpm-lock.yaml")" ] || fail 'the preflight changed pnpm-lock.yaml'

# --- the already-installed path never shells into pnpm ----------------------

start 'an installed tree does not invoke pnpm for the preflight at all'
fixture
installed
run web-typecheck
expect_ok
expect_installs 0
expect_tool 'pnpm exec tsc --noEmit'

start 'an installed tree leaves node_modules untouched'
fixture
installed
printf 'payload\n' >"$web/node_modules/marker"
before=$(cd "$web/node_modules" && find . -printf '%p %s %T@\n' | LC_ALL=C sort)
run web-lint
expect_ok
expect_installs 0
[ "$before" = "$(cd "$web/node_modules" && find . -printf '%p %s %T@\n' | LC_ALL=C sort)" ] ||
	fail 'the preflight modified an existing node_modules/'

# --- the lockfile moving is what a bare existence check misses --------------

start 'a lockfile newer than the install state reinstalls'
fixture
stale
run web-typecheck
expect_ok
expect_installs 1
expect_output 'node_modules/ is older than pnpm-lock.yaml'

start 'running twice installs exactly once'
fixture
run web-typecheck
run web-typecheck
expect_ok
expect_installs 1

# --- every affected recipe gets the preflight -------------------------------

for recipe in web-typecheck web-lint web-fmt-check web-fmt web-test build dev preview dev-all web-css-check; do
	start "$recipe triggers the preflight in a tree that has never installed"
	fixture
	run "$recipe"
	expect_ok
	expect_installs 1
done

# --- the classification web-css-check belongs to, proven with the REAL script --
#
# This is the case that would have caught the original misclassification, and it
# is deliberately the one case that does NOT go through the fixture's stub
# `node`. `loaded-sheets.mjs` imports only `node:` builtins, so "what does it
# import" scored it as needing nothing — but it RESOLVES the bare specifiers
# `src/index.tsx` imports by walking `node_modules`, which is a run-time read.
# Point it at a directory with no `node_modules` above it and it must say so.

start 'loaded-sheets.mjs resolves through node_modules — it is why web-css-check needs the preflight'
fixture
# The only case here that needs a real interpreter. Say so rather than letting
# a missing one surface as "expected the output to mention 'is not installed'".
command -v node >/dev/null || fail 'this case needs a real `node` on PATH'
mkdir -p "$web/src"
cp "$real_web/src/index.tsx" "$web/src/index.tsx"
last_output=$(node --input-type=module -e "
import { loadedSheets } from '$real_web/scripts/loaded-sheets.mjs';
loadedSheets('$web');
" 2>&1)
last_status=$?
expect_fail
expect_output 'is not installed'

# --- and the recipes that do not touch node_modules do not ------------------

start 'web-favicon-check does not install (it reads only files in the repo)'
fixture
run web-favicon-check
expect_ok
expect_no_pnpm
expect_tool 'favicon-check.sh'

start 'bridge-test does not install (the Rust half needs no node_modules)'
fixture
run bridge-test
expect_ok
expect_no_pnpm
expect_tool 'cargo test'

start 'bridge-fmt-check does not install either'
fixture
run bridge-fmt-check
expect_ok
expect_no_pnpm

start 'install itself is not wrapped in the preflight'
fixture
run install
expect_ok
expect_installs 1
if grep -qF -- 'pnpm install --frozen-lockfile' "$web/tools.log"; then
	last_output=$(cat "$web/tools.log")
	fail '`install` ran the frozen preflight rather than its own `pnpm install`'
fi

# --- an install that cannot succeed names the fix ---------------------------

start 'a failing install fails the recipe, names the fix, and never reaches tsc'
fixture
stub_pnpm_fail=1
run web-typecheck
expect_fail
expect_output 'just aciddog-web::install'
expect_output '../../forge'
expect_installs 1
if grep -qF -- 'pnpm exec tsc' "$web/tools.log"; then
	last_output=$(cat "$web/tools.log")
	fail 'the recipe fell through to tsc after a failed install'
fi
case $last_output in
*'Command "tsc" not found'*) fail 'the original confusing error was reproduced' ;;
esac

start 'a failing install stops `build` before vite too'
fixture
stub_pnpm_fail=1
run build
expect_fail
expect_output 'just aciddog-web::install'
if grep -qF -- 'pnpm build' "$web/tools.log"; then
	last_output=$(cat "$web/tools.log")
	fail 'the recipe fell through to `pnpm build` after a failed install'
fi

# --- this test is itself in the gate ----------------------------------------

start 'web-deps-test is wired into both `test` and `check`'
fixture
run --show test
expect_ok
expect_output 'web-deps-test'
run --show check
expect_ok
expect_output 'web-deps-test'

if [ "$failures" -eq 0 ]; then
	printf '\nweb-ensure-deps: all tests passed\n'
else
	printf '\nweb-ensure-deps: %s test(s) failed\n' "$failures" >&2
fi
exit $((failures > 0))
