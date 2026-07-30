#!/usr/bin/env bash
# Tests for scripts/forge-rev.sh. No network: a throwaway local git repo stands
# in for wiltaylor/forge, cloned shallow the way both real sibling checkouts
# (and actions/checkout) are.
#
# The headline case is `bump refuses an unpushed commit` — that guard is why
# this ticket exists (t-b689a31dc819), so it must not be able to rot silently.
# The `reference-transaction` guard (t-0a78c9e3f24a) is the same idea aimed at
# the checkout instead of the pin, and its cases are written the same way: every
# way of writing a commit is tried for real against a throwaway clone, because
# each of `--no-verify`, `cherry-pick` and `revert` is a MEASURED leak in the
# `pre-commit` design this replaced. The two `forge-sync` cases at the end of
# that section are regressions, not hypotheticals: matching remote-tracking tips
# alone refuses a pin that is not the `origin/main` tip, and matching FETCH_HEAD
# alone refuses it intermittently — both were measured while designing the hook.
# `audit-workflows` is the same idea one level up (t-06828b0bd0b8): it is what
# stops a newly added job from checking forge out unpinned, so its own failure
# modes are exercised against SYNTHETIC workflow files. Pointing those cases at
# the repo's real workflows would pass vacuously the moment the tree is correct.
set -uo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
subject=$script_dir/forge-rev.sh
repo_root=$(dirname -- "$script_dir")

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

	# The publish guard asks the CANONICAL remote, not the sibling's `origin`,
	# so the stand-in has to be named as such — `origin` merely happens to be
	# the same repository here.
	export ACIDDOG_FORGE_REV_FILE=$pin ACIDDOG_FORGE_DIR=$work
	export ACIDDOG_FORGE_REMOTE=file://$remote
}

# The fork case: a sibling checkout whose `origin` is NOT wiltaylor/forge.
# Three repositories, and each of the three commits below matters —
#   upstream : commits 1-3, then commit 4 after the fork was taken
#   fork     : clone of upstream at commit 3, plus one commit of its own
#   work     : sibling checkout, cloned shallow FROM THE FORK
# so `fork_only` is unreachable from upstream (bump must refuse it) and
# `upstream_only` is unreachable from the fork (sync must still fetch it).
new_fork_fixture() {
	fixture=$(mktemp -d "$tmp_root/fork.XXXXXX")
	upstream=$fixture/upstream
	fork=$fixture/fork
	work=$fixture/forge
	pin=$fixture/.forge-rev

	git init --quiet -b main "$upstream"
	git -C "$upstream" config uploadpack.allowReachableSHA1InWant true
	local n
	for n in 1 2 3; do
		printf 'commit %s\n' "$n" >"$upstream/file$n"
		git -C "$upstream" add -A
		git -C "$upstream" commit --quiet -m "commit $n"
	done

	git clone --quiet "file://$upstream" "$fork"
	git -C "$fork" config uploadpack.allowReachableSHA1InWant true
	printf 'fork work\n' >"$fork/fork-file"
	git -C "$fork" add -A
	git -C "$fork" commit --quiet -m 'a commit pushed only to the fork'
	fork_only=$(git -C "$fork" rev-parse HEAD)

	printf 'commit 4\n' >"$upstream/file4"
	git -C "$upstream" add -A
	git -C "$upstream" commit --quiet -m 'commit 4'
	upstream_only=$(git -C "$upstream" rev-parse HEAD)

	git clone --quiet --depth=1 "file://$fork" "$work"

	export ACIDDOG_FORGE_REV_FILE=$pin ACIDDOG_FORGE_DIR=$work
	export ACIDDOG_FORGE_REMOTE=file://$upstream
}

write_pin() { printf '# comment header\n%s\n' "$1" >"$pin"; }

# A fixture for the commit guard. Two differences from `new_fixture`, both
# needed by the write-path matrix below:
#   * the sibling is cloned FULL — `git revert` and `git cherry-pick` in a
#     depth-1 clone fail for want of the parent commit, which would let a
#     do-nothing guard look like it was working; and
#   * the stand-in remote carries a published `side` branch, so cherry-pick,
#     merge and `am` have real, published work to apply.
# The guard is NOT installed: several cases need the unguarded state first, and
# `install_guard` is one line.
new_guard_fixture() {
	fixture=$(mktemp -d "$tmp_root/guard.XXXXXX")
	remote=$fixture/remote
	work=$fixture/forge
	pin=$fixture/.forge-rev

	git init --quiet -b main "$remote"
	git -C "$remote" config uploadpack.allowReachableSHA1InWant true
	local n
	for n in 1 2 3; do
		printf 'commit %s\n' "$n" >"$remote/file$n"
		git -C "$remote" add -A
		git -C "$remote" commit --quiet -m "commit $n"
	done
	first=$(git -C "$remote" rev-parse HEAD~2)
	tip=$(git -C "$remote" rev-parse HEAD)

	git -C "$remote" checkout --quiet -b side "$first"
	printf 'side work\n' >"$remote/side-file"
	git -C "$remote" add -A
	git -C "$remote" commit --quiet -m 'a commit on a published side branch'
	side=$(git -C "$remote" rev-parse HEAD)
	git -C "$remote" checkout --quiet main

	git clone --quiet "file://$remote" "$work"

	export ACIDDOG_FORGE_REV_FILE=$pin ACIDDOG_FORGE_DIR=$work
	export ACIDDOG_FORGE_REMOTE=file://$remote
	write_pin "$tip"
}

install_guard() {
	run guard install
	expect_ok
}

hook_path() { printf '%s\n' "$work/.git/hooks/reference-transaction"; }

# A git operation IN THE SIBLING CHECKOUT, captured like a `run` so the same
# expectations apply. The guard lives in git, not in this script, so every case
# below drives real git commands rather than asking the hook directly.
work_git() {
	last_output=$(git -C "$work" "$@" 2>&1)
	last_status=$?
	return 0
}

expect_guard_refused() {
	[ "$last_status" -ne 0 ] || fail "the guard let \`git $*\` through"
	case $last_output in
	*'forge-guard: refusing'*) ;;
	*) fail "\`git $*\` failed, but not by the guard" ;;
	esac
}

# Back out whatever the refused operation left half-done, so the next case
# starts from a clean checkout rather than mid-sequencer.
work_reset() {
	local verb
	for verb in cherry-pick revert merge am rebase; do
		git -C "$work" "$verb" --quit >/dev/null 2>&1 ||
			git -C "$work" "$verb" --abort >/dev/null 2>&1 || true
	done
	git -C "$work" reset --quiet --hard HEAD >/dev/null 2>&1 || true
	git -C "$work" clean --quiet -fd >/dev/null 2>&1 || true
}

# A directory of synthetic workflows for `audit-workflows`.
new_workflow_fixture() { wf=$(mktemp -d "$tmp_root/workflows.XXXXXX"); }

pinned_ref='          ref: ${{ needs.forge-rev.outputs.rev }}'

# A workflow shaped like the real ones: a `forge-rev` job publishing the pin,
# and a `builder` job that checks forge out. $2 is the builder's `needs:` block
# and $3 the `ref:` line inside its forge checkout; either may be empty, which
# is exactly how a job written in ignorance of the pin looks.
write_workflow() {
	local file=$1 needs=$2 ref=$3
	{
		printf 'name: synthetic\n'
		printf 'on: [push]\n'
		printf 'jobs:\n'
		printf '  forge-rev:\n'
		printf '    runs-on: ubuntu-latest\n'
		printf '    outputs:\n'
		printf '      rev: ${{ steps.pin.outputs.rev }}\n'
		printf '    steps:\n'
		printf '      - id: pin\n'
		printf '        run: scripts/forge-rev.sh read\n'
		printf '  builder:\n'
		printf '    runs-on: ubuntu-latest\n'
		[ -z "$needs" ] || printf '%s\n' "$needs"
		printf '    steps:\n'
		printf '      - uses: actions/checkout@v4\n'
		printf '        with:\n'
		printf '          path: aciddog\n'
		printf '      - uses: actions/checkout@v4\n'
		printf '        with:\n'
		printf '          repository: wiltaylor/forge\n'
		[ -z "$ref" ] || printf '%s\n' "$ref"
		printf '          path: forge\n'
	} >"$file"
}

# Where the forge checkout sits, so the reported line number is asserted
# against the file rather than against a count kept in step with it by hand.
forge_line() { grep -n 'repository: wiltaylor/forge' "$1" | head -1 | cut -d: -f1; }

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

start 'check passes when the sibling checkout is at the pin and guarded'
# Both halves, because `check` is the versioned detection layer for both: being
# at the pin is worth nothing in a checkout anything can commit into.
new_fixture
write_pin "$tip"
install_guard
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

# --- the sibling checkout's origin is not necessarily wiltaylor/forge ------

start 'bump refuses a commit published only to a fork'
# `origin` here is a fork, so "published" against it proves nothing: CI checks
# wiltaylor/forge out and could not fetch this SHA.
new_fork_fixture
write_pin "$upstream_only"
git -C "$upstream" cat-file -e "$fork_only^{commit}" 2>/dev/null &&
	fail 'fixture is wrong — upstream can reach the fork-only commit'
run bump "$fork_only"
expect_fail
expect_output 'refusing to pin'
expect_output 'not published to wiltaylor/forge'
expect_eq "$("$subject" read)" "$upstream_only" # .forge-rev untouched

start 'bump still accepts a commit that IS on the canonical remote'
# Same fork-origin sibling: the guard has to refuse the fork's commit without
# refusing everything, or it is just an outage.
write_pin "$fork_only"
run bump "$upstream_only"
expect_ok
expect_output 'pinned forge at'
expect_eq "$("$subject" read)" "$upstream_only"

start 'bump main follows wiltaylor/forge main, not the fork the sibling was cloned from'
new_fork_fixture
write_pin "$fork_only"
run bump
expect_ok
expect_eq "$("$subject" read)" "$upstream_only"

start 'sync fetches a pin the fork origin cannot serve'
new_fork_fixture
write_pin "$upstream_only"
git -C "$fork" cat-file -e "$upstream_only^{commit}" 2>/dev/null &&
	fail 'fixture is wrong — the fork already has the upstream-only commit'
run sync
expect_ok
expect_output 'origin cannot serve it'
expect_eq "$(git -C "$work" rev-parse HEAD)" "$upstream_only"

# --- the commit guard: nothing may commit into the shared checkout ---------
# One checkout is shared by every aciddog worktree, so a commit made in it
# strands the whole pool off the pin — that is what 37229df did. The hook is
# what stops it (t-0a78c9e3f24a); these cases are what stop the hook rotting.

start 'guard install installs the versioned hook, and is idempotent'
new_guard_fixture
run guard install
expect_ok
expect_output 'guard installed'
cmp -s "$repo_root/scripts/forge-guard-hook.sh" "$(hook_path)" ||
	fail 'the installed hook is not the versioned source'
[ -x "$(hook_path)" ] || fail 'the installed hook is not executable'
run guard install
expect_ok
expect_output 'already installed'
run guard check
expect_ok

start 'the guard blocks every way of writing a commit into the checkout'
# Each row is a MEASURED leak in the `pre-commit` design this replaced:
# `--no-verify` skips that hook outright, and cherry-pick and revert run through
# git's sequencer, which never invokes it at all.
new_guard_fixture
install_guard
head_before=$(git -C "$work" rev-parse HEAD)
git -C "$remote" format-patch -1 --stdout "$side" >"$fixture/side.patch"

printf 'drive-by\n' >"$work/drive-by"
git -C "$work" add -A
work_git commit -m 'a drive-by commit'
expect_guard_refused commit
expect_output 'SHARED by every aciddog worktree'
expect_output '.forge-rev'
work_git commit --no-verify -m 'a drive-by commit'
expect_guard_refused 'commit --no-verify'
work_reset

work_git commit --amend -m 'an amended tip'
expect_guard_refused 'commit --amend'
work_reset

work_git cherry-pick "$side"
expect_guard_refused cherry-pick
work_reset

work_git revert --no-edit HEAD
expect_guard_refused revert
work_reset

work_git merge --no-ff --no-edit "$side"
expect_guard_refused 'merge --no-ff'
work_reset

work_git am "$fixture/side.patch"
expect_guard_refused am
work_reset

# The property all seven share, stated once: the checkout did not move.
expect_eq "$(git -C "$work" rev-parse HEAD)" "$head_before"
expect_eq "$(git -C "$work" rev-parse refs/heads/main)" "$head_before"

start 'the guard leaves fetch, checkout, stash and ref deletion alone'
# A guard that refuses these is not a guard, it is an outage: `forge-sync`,
# `forge-bump` and the stale-branch cleanup all live here.
new_guard_fixture
install_guard
work_git fetch origin
expect_ok
work_git checkout --detach origin/main
expect_ok
work_git branch scratch origin/main # a branch AT a published commit
expect_ok
work_git checkout scratch # attaching HEAD by symref, not by SHA
expect_ok
expect_eq "$(git -C "$work" symbolic-ref --short HEAD)" scratch
work_git checkout --detach origin/main
expect_ok
work_git branch -D scratch # deletion: how the stale local branch gets cleaned up
expect_ok
work_git update-ref -d refs/heads/main
expect_ok
work_git branch main origin/main
expect_ok
printf 'untracked\n' >"$work/scratch-file"
work_git stash push -u
expect_ok
work_git stash pop
expect_ok
rm -f "$work/scratch-file"
work_git tag a-local-tag
expect_ok
work_git gc --quiet --prune=now
expect_ok
run check
expect_ok

start 'the guard blocks attaching HEAD to a branch that is off the map, naming it'
# `git checkout <branch>` writes a SYMREF, so the hook has to resolve it — read
# raw, `ref:refs/heads/…` is not a SHA and the refusal message is gibberish.
new_guard_fixture
install_guard
tree=$(git -C "$work" rev-parse 'HEAD^{tree}')
orphan=$(git -C "$work" commit-tree "$tree" -p HEAD -m 'unpublished')
# Aimed by plumbing rather than by committing, which the guard would refuse —
# the point here is the HEAD move, not the branch write.
git -C "$work" update-ref refs/forge-guard/fixture "$orphan"
git -C "$work" branch -f off-the-map "$orphan"
git -C "$work" update-ref -d refs/forge-guard/fixture
work_git checkout off-the-map
expect_guard_refused 'checkout off-the-map'
expect_output 'via refs/heads/off-the-map'
expect_eq "$(git -C "$work" rev-parse HEAD)" "$tip"

start 'sync still works with the guard live, onto a pin that is NOT the origin/main tip'
# REGRESSION (measured): `forge-rev.sh` fetches the pin BY OBJECT ID, which
# updates no remote-tracking ref — so a guard matching remote tips alone refuses
# forge-sync itself, and `cmd_sync` misreports it as "local changes are in the
# way". Shallow on purpose: that is what both real checkouts are.
new_fixture
write_pin "$first"
install_guard
run sync
expect_ok
expect_eq "$(git -C "$work" rev-parse HEAD)" "$first"
# The proof has to be durable, which is what the next case leans on.
expect_eq "$(git -C "$work" rev-parse refs/forge-guard/pinned)" "$first"

start 'sync still works after an unrelated fetch has overwritten FETCH_HEAD'
# REGRESSION (measured): FETCH_HEAD is ephemeral and `fetch_rev` skips
# re-fetching an object it already has, so a FETCH_HEAD-only predicate breaks
# forge-sync *intermittently* — the worst kind of guard.
git -C "$work" checkout --quiet --detach origin/main
git -C "$work" fetch --quiet origin
grep -q "^$first" "$work/.git/FETCH_HEAD" &&
	fail 'fixture is wrong — FETCH_HEAD still names the pin'
run sync
expect_ok
expect_eq "$(git -C "$work" rev-parse HEAD)" "$first"

start 'sync re-proves publication when the durable voucher has been deleted'
# refs/forge-guard/* is writable by anyone, so the voucher going missing is a
# state to recover from, not one to trust.
git -C "$work" update-ref -d refs/forge-guard/pinned
git -C "$work" checkout --quiet --detach origin/main
run sync
expect_ok
expect_eq "$(git -C "$work" rev-parse HEAD)" "$first"

start 'sync heals the guard into a clone that has none, even when already at the pin'
# A clone made tomorrow has no hook, and `.git/hooks` is unversioned local
# state — so the command everyone already runs has to install it. The
# already-at-the-pin path matters because that is a fresh clone's state.
new_fixture
write_pin "$tip"
run sync
expect_ok
expect_output 'already at'
expect_output 'guard installed'
[ -x "$(hook_path)" ] || fail 'sync did not install the guard'
run check
expect_ok

start 'check fails when the guard is missing, and says how to install it'
new_fixture
write_pin "$tip"
run check
expect_fail
expect_output 'not guarded'
expect_output 'not installed'
expect_output 'just forge-guard-install'
install_guard
run check
expect_ok
expect_output 'and guarded'

start 'check fails when the installed guard is not the versioned source'
printf '# a hand edit\n' >>"$(hook_path)"
run check
expect_fail
expect_output 'does not match the versioned source'
run guard install
expect_ok
expect_output 'guard repaired'
run check
expect_ok

start 'check fails when the installed guard cannot run'
chmod -x "$(hook_path)"
run check
expect_fail
expect_output 'not executable'
run guard install
expect_ok
run check
expect_ok

start 'check and install both refuse a checkout that sets core.hooksPath'
# MEASURED trap: git reads hooks from core.hooksPath and NOT from .git/hooks,
# and if that directory is absent it runs NO hooks at all, silently. A copy
# installed here would be a guard that only looks installed — which is why this
# is reported rather than worked around, and why the guard is installed by copy
# instead of by pointing hooksPath at `scripts/`.
new_fixture
write_pin "$tip"
install_guard
git -C "$work" config core.hooksPath "$fixture/nowhere"
run check
expect_fail
expect_output 'core.hooksPath'
run guard check
expect_fail
expect_output 'core.hooksPath'
run guard install
expect_fail
expect_output 'cannot install the guard while core.hooksPath is set'
# sync says so too, but still does the job it was asked to do — a hot-swap
# (`selfupdate/binaries.rs` runs `just forge-sync`) must not die of it.
write_pin "$first"
run sync
expect_ok
expect_output 'WARNING'
expect_eq "$(git -C "$work" rev-parse HEAD)" "$first"

start 'check tells an unpushed commit in the checkout apart from a lag behind the pin'
# forge-check used to print two bare SHAs, which read as "you are behind,
# fast-forward" — and in the incident that was false: the checkout had diverged
# onto an unpushed commit, where bumping the pin is not even legal. The shape is
# what picks the fix, so the shape is what it prints.
new_guard_fixture # unguarded first: that is the state the incident happened in
printf 'local only\n' >"$work/local-only"
git -C "$work" add -A
git -C "$work" commit --quiet -m 'a drive-by commit, as in the incident'
unpushed=$(git -C "$work" rev-parse HEAD)
write_pin "$tip"
install_guard
run check
expect_fail
expect_output 'not at the pinned revision'
expect_output "$unpushed"
expect_output 'nothing here shows that commit was ever published'
expect_output 'CANNOT take it' # bump is not on the table for an unpushed commit
expect_output 'just forge-sync'
expect_output 'unpushed commits' # local main is ahead of its upstream

start 'the cleanup that incident needs is still possible with the guard live'
# Repointing the stale branch and detaching back onto the pin: if the guard
# froze either, it would preserve the very mess it exists to prevent.
git -C "$work" checkout --quiet --detach "$tip" ||
	fail 'the guard blocked a detach onto the pin'
git -C "$work" branch -f main origin/main ||
	fail 'the guard blocked repointing the stale local branch'
run check
expect_ok
expect_eq "$(git -C "$work" rev-parse main)" "$tip"

start 'check reports the ordinary lag as the ordinary lag'
new_guard_fixture
install_guard
write_pin "$first" # HEAD is at the published tip; the pin is an older commit
run check
expect_fail
expect_output 'on a PUBLISHED commit'
expect_output 'just forge-sync'
expect_output 'just forge-bump'

start 'check reports a dirty checkout, which is what stops sync moving it'
printf 'edited\n' >>"$work/file1"
run check
expect_fail
expect_output 'dirty'
expect_output 'file1'
git -C "$work" checkout --quiet -- file1

# --- audit-workflows: the pin has to stay complete as jobs are added -------

start "the audit passes this repo's own workflows, seeing every forge checkout"
# Cross-checked against a plain grep rather than a hardcoded 12: a legitimately
# added (and properly pinned) job must not turn this red.
run audit-workflows
expect_ok
expect_output 'every one pinned to .forge-rev'
real_checkouts=$(cat "$repo_root"/.github/workflows/*.yml 2>/dev/null |
	grep -c -E '^[[:space:]]*repository:[[:space:]]*wiltaylor/forge' || true)
[ "$real_checkouts" -gt 0 ] || fail 'the repo has no forge checkouts to audit — check the grep'
expect_output "ok — $real_checkouts forge checkout(s)"

start 'the audit fails a forge checkout with no ref, naming file, job and line'
new_workflow_fixture
write_workflow "$wf/ci.yml" '' ''
run audit-workflows "$wf"
expect_fail
expect_output "ci.yml:$(forge_line "$wf/ci.yml"): job \`builder\`"
expect_output 'WITHOUT the pin'
expect_output 'ref: ${{ needs.forge-rev.outputs.rev }}' # says how to fix it
expect_output 'needs: forge-rev'

start 'the audit fails a pinned checkout whose job does not declare needs: forge-rev'
new_workflow_fixture
write_workflow "$wf/ci.yml" '' "$pinned_ref"
run audit-workflows "$wf"
expect_fail
expect_output "ci.yml:$(forge_line "$wf/ci.yml"): job \`builder\`"
expect_output 'does not declare `needs: forge-rev`'

start 'the audit accepts the scalar, flow-list and block-list needs forms'
# Both spellings of the block list: YAML lets the dashes sit under the key or
# at its own indentation, and they mean the same thing. Failing the flush one
# would order the author to add a line already three lines above — a false
# alarm on a correct file, which is how a guard gets switched off.
for needs_form in '    needs: forge-rev' \
	'    needs: [web, forge-rev]' \
	$'    needs:\n      - web\n      - forge-rev' \
	$'    needs:\n    - web\n    - forge-rev'; do
	new_workflow_fixture
	write_workflow "$wf/ci.yml" "$needs_form" "$pinned_ref"
	run audit-workflows "$wf"
	expect_ok
	expect_output 'ok — 1 forge checkout(s) across 1 workflow file(s)'
done

start 'the audit rejects a ref that is not the pin expression'
# A hand-inlined SHA is the tempting shortcut, and a renamed output is the
# rebase hazard; both leave the checkout unpinned in practice.
for bad_ref in '          ref: 9f6bf7954348c1a1eb7c7075cd119104541da66a' \
	'          ref: ${{ needs.forge-rev.outputs.sha }}' \
	'          ref: main'; do
	new_workflow_fixture
	write_workflow "$wf/ci.yml" '    needs: forge-rev' "$bad_ref"
	run audit-workflows "$wf"
	expect_fail
	expect_output 'WITHOUT the pin'
done

start 'the audit finds the forge checkout however the repository is spelled'
# Quotes, a trailing comment and a one-line flow mapping all name the same
# repository. Missing one would be a SILENT pass, so each is pinned down here —
# and `wiltaylor/forge-docs` is a different repository that must not be ordered
# to carry this pin. The counter in the summary is the assertion: four, not
# three (a missed spelling) and not five (forge-docs swept in).
new_workflow_fixture
spelling_n=0
{
	printf 'name: spellings\non: [push]\njobs:\n'
	printf '  forge-rev:\n    runs-on: ubuntu-latest\n'
	for spelling in "          repository: wiltaylor/forge" \
		"          repository: 'wiltaylor/forge'" \
		"          repository: wiltaylor/forge  # the framework"; do
		spelling_n=$((spelling_n + 1))
		printf '  job%s:\n    runs-on: ubuntu-latest\n    needs: forge-rev\n' "$spelling_n"
		printf '    steps:\n      - uses: actions/checkout@v4\n        with:\n'
		printf '%s\n%s\n' "$spelling" "$pinned_ref"
	done
	printf '  flowmap:\n    runs-on: ubuntu-latest\n    needs: forge-rev\n'
	printf '    steps:\n'
	printf '      - uses: actions/checkout@v4\n'
	printf '        with: { repository: wiltaylor/forge, ref: "${{ needs.forge-rev.outputs.rev }}" }\n'
	printf '  other-repo:\n    runs-on: ubuntu-latest\n'
	printf '    steps:\n      - uses: actions/checkout@v4\n        with:\n'
	printf '          repository: wiltaylor/forge-docs\n          path: docs\n'
} >"$wf/ci.yml"
run audit-workflows "$wf"
expect_ok
expect_output 'ok — 4 forge checkout(s)'

start 'the audit does not read `needs: forge-review` as `needs: forge-rev`'
new_workflow_fixture
write_workflow "$wf/ci.yml" '    needs: forge-review' "$pinned_ref"
run audit-workflows "$wf"
expect_fail
expect_output 'does not declare `needs: forge-rev`'

start 'the audit covers every workflow in the directory, not the first one'
new_workflow_fixture
write_workflow "$wf/ci.yml" '    needs: forge-rev' "$pinned_ref"
write_workflow "$wf/docker-image.yaml" '    needs: forge-rev' '' # .yaml too
run audit-workflows "$wf"
expect_fail
expect_output 'docker-image.yaml'
expect_output 'WITHOUT the pin'

# The scanner must not be able to quietly become a no-op: one that matches
# nothing reports success forever, which is worse than having none at all.

start 'the audit fails when the glob matches no workflow file'
new_workflow_fixture
run audit-workflows "$wf"
expect_fail
expect_output 'no workflow files in'
printf 'not a workflow\n' >"$wf/README.md"
run audit-workflows "$wf"
expect_fail
run audit-workflows "$wf/nowhere"
expect_fail
expect_output 'no workflow directory at'

start 'the audit fails loudly on a file it can no longer parse'
new_workflow_fixture
# Same content, indented four spaces per level — legal YAML that the structural
# pass does not follow. It must demand a look, not report the file clean.
{
	printf 'name: reindented\non: [push]\njobs:\n'
	printf '    builder:\n        runs-on: ubuntu-latest\n        needs: forge-rev\n'
	printf '        steps:\n            - uses: actions/checkout@v4\n'
	printf '              with:\n                  repository: wiltaylor/forge\n'
	printf '                  ref: ${{ needs.forge-rev.outputs.rev }}\n'
} >"$wf/ci.yml"
run audit-workflows "$wf"
expect_fail
expect_output 'the scan understood 0'

start 'the audit fails when no workflow checks forge out at all'
new_workflow_fixture
printf 'name: empty\non: [push]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n' >"$wf/ci.yml"
run audit-workflows "$wf"
expect_fail
expect_output 'no forge checkout found'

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
