#!/usr/bin/env bash
# Tests for scripts/forge-rev.sh. No network: a throwaway local git repo stands
# in for wiltaylor/forge, cloned shallow the way both real sibling checkouts
# (and actions/checkout) are.
#
# The headline case is `bump refuses an unpushed commit` — that guard is why
# this ticket exists (t-b689a31dc819), so it must not be able to rot silently.
set -uo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
subject=$script_dir/forge-rev.sh

# Isolate from the developer's git config; commits need an identity.
export GIT_CONFIG_NOSYSTEM=1
export GIT_AUTHOR_NAME='forge-rev test' GIT_AUTHOR_EMAIL='test@example.invalid'
export GIT_COMMITTER_NAME=$GIT_AUTHOR_NAME GIT_COMMITTER_EMAIL=$GIT_AUTHOR_EMAIL

tmp_root=$(mktemp -d)
export GIT_CONFIG_GLOBAL=$tmp_root/gitconfig
: >"$GIT_CONFIG_GLOBAL"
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

# Run the script under test, capturing both streams and the status.
run() {
	last_output=$("$subject" "$@" 2>&1)
	last_status=$?
	return 0
}

expect_ok() {
	[ "$last_status" -eq 0 ] || fail "expected success, got exit $last_status"
}

expect_fail() {
	[ "$last_status" -ne 0 ] || fail "expected a non-zero exit, got success"
}

expect_output() {
	case $last_output in
	*"$1"*) ;;
	*) fail "output does not mention '$1'" ;;
	esac
}

expect_eq() {
	[ "$1" = "$2" ] || fail "expected '$2', got '$1'"
}

# A fake wiltaylor/forge with three commits on main, plus a shallow clone of it
# standing in for the sibling checkout. Sets remote/work/pin for the test.
new_fixture() {
	fixture=$(mktemp -d "$tmp_root/fixture.XXXXXX")
	remote=$fixture/remote
	work=$fixture/forge
	pin=$fixture/.forge-rev

	git init --quiet -b main "$remote"
	# GitHub serves any commit reachable from a ref; the publish check leans on
	# that, so the stand-in remote has to behave the same way.
	git -C "$remote" config uploadpack.allowReachableSHA1InWant true
	local n
	for n in 1 2 3; do
		printf 'commit %s\n' "$n" >"$remote/file$n"
		git -C "$remote" add -A
		git -C "$remote" commit --quiet -m "commit $n"
	done
	first=$(git -C "$remote" rev-parse HEAD~2)
	tip=$(git -C "$remote" rev-parse HEAD)

	# file:// forces the real protocol, so the clone is genuinely shallow —
	# a local-path clone would just hardlink the whole object store.
	git clone --quiet --depth=1 "file://$remote" "$work"

	export ACIDDOG_FORGE_REV_FILE=$pin ACIDDOG_FORGE_DIR=$work
}

write_pin() { printf '# comment header\n%s\n' "$1" >"$pin"; }

# --- read ------------------------------------------------------------------

start 'read prints the pinned SHA, ignoring the comment header'
new_fixture
write_pin "$tip"
run read
expect_ok
expect_eq "$last_output" "$tip"

start 'read fails when .forge-rev is missing or holds no SHA'
new_fixture
run read
expect_fail
expect_output 'missing'
printf 'not-a-sha\n' >"$pin"
run read
expect_fail
expect_output 'no 40-hex forge SHA'

# --- check -----------------------------------------------------------------

start 'check passes when the sibling checkout is at the pin'
new_fixture
write_pin "$tip"
run check
expect_ok
expect_output "$tip"

start 'check fails on drift, naming both SHAs and the fix'
new_fixture
write_pin "$first"
run check
expect_fail
expect_output "$first"                    # the pin
expect_output "$tip"                      # what is checked out
expect_output "$work"                     # which directory
expect_output 'just forge-sync'           # how to fix it

start 'check fails when there is no sibling checkout at all'
new_fixture
write_pin "$tip"
rm -rf "$work"
run check
expect_fail
expect_output 'no forge checkout at'

# --- sync ------------------------------------------------------------------

start 'sync moves a shallow clone onto a commit it does not have locally'
new_fixture
write_pin "$first"
# The whole point of the shallow fixture: the older commit is genuinely absent.
git -C "$work" cat-file -e "$first^{commit}" 2>/dev/null &&
	fail 'fixture is not shallow — the fetch path would not be exercised'
run sync
expect_ok
expect_output "$work" # says which directory it moved
expect_output 'every aciddog worktree builds against this one checkout'
expect_eq "$(git -C "$work" rev-parse HEAD)" "$first"

start 'sync is a no-op when already at the pin'
new_fixture
write_pin "$tip"
run sync
expect_ok
expect_output 'already at'
expect_eq "$(git -C "$work" rev-parse HEAD)" "$tip"

start 'sync fails clearly when the pin is not published'
new_fixture
# A commit made in someone else's checkout: absent from the sibling here, and
# the remote cannot serve it either.
git clone --quiet --depth=1 "file://$remote" "$fixture/elsewhere"
printf 'local only\n' >"$fixture/elsewhere/unpushed"
git -C "$fixture/elsewhere" add -A
git -C "$fixture/elsewhere" commit --quiet -m 'unpushed work'
write_pin "$(git -C "$fixture/elsewhere" rev-parse HEAD)"
run sync
expect_fail
expect_output 'would not serve it'

# --- bump: the guard this ticket exists for --------------------------------

start 'bump refuses a locally committed but unpushed forge commit'
new_fixture
write_pin "$tip"
printf 'local only\n' >"$work/unpushed"
git -C "$work" add -A
git -C "$work" commit --quiet -m 'unpushed work'
unpushed=$(git -C "$work" rev-parse HEAD)
run bump "$unpushed"
expect_fail
expect_output 'refusing to pin'
expect_output 'not published'
expect_eq "$("$subject" read)" "$tip" # .forge-rev untouched

start 'bump refuses it through a local revision expression too'
# `just forge-bump HEAD` is the natural way to pin what you have checked out,
# and is exactly how t-8ed44f614cbb would have been caught.
run bump HEAD
expect_fail
expect_output 'refusing to pin'
expect_eq "$("$subject" read)" "$tip"

start 'bump defaults to the remote main tip'
new_fixture
write_pin "$first"
run bump
expect_ok
expect_output "$tip"
expect_eq "$("$subject" read)" "$tip"

start 'bump accepts a published commit that is not a branch tip'
new_fixture
write_pin "$tip"
run bump "$first"
expect_ok
expect_eq "$("$subject" read)" "$first"

start 'bump rewrites the file with a do-not-edit header'
expect_output 'pinned forge at'
grep -q 'just forge-bump' "$pin" || fail '.forge-rev lost its header'
expect_eq "$(grep -c -E '^[0-9a-f]{40}$' "$pin")" 1

start 'bump is idempotent'
run bump "$first"
expect_ok
expect_output 'already pinned'

start 'bump rejects a revision that resolves nowhere'
new_fixture
write_pin "$tip"
run bump no-such-branch
expect_fail
expect_output 'cannot resolve'
expect_eq "$("$subject" read)" "$tip"

# --- misc ------------------------------------------------------------------

start 'an unknown subcommand prints usage and fails'
new_fixture
run wibble
expect_fail
expect_output 'usage: forge-rev.sh'

if [ "$failures" -eq 0 ]; then
	printf '\nforge-rev.sh: all tests passed\n'
else
	printf '\nforge-rev.sh: %s test(s) failed\n' "$failures" >&2
fi
exit $((failures > 0))
