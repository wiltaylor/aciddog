#!/usr/bin/env bash
# Tests for scripts/forge-rev.sh. No network: a throwaway local git repo stands
# in for wiltaylor/forge, cloned shallow the way both real sibling checkouts
# (and actions/checkout) are.
#
# The headline case is `bump refuses an unpushed commit` — that guard is why
# this ticket exists (t-b689a31dc819), so it must not be able to rot silently.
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
