#!/usr/bin/env bash
# Tests for scripts/publish-gate.sh. No network, no docker, no GitHub: every
# case runs against SYNTHETIC workflow files, because pointing them at the
# repo's real ones would pass vacuously the moment the tree is correct.
#
# The headline case is the one the audit exists for — a gate job present in
# ci.yml and absent from a publish job's `needs:`. That is not a hypothetical
# shape: `needs:` is now the entire publish gate, so a job that escapes the list
# is a job whose failure still ships `latest`, and git sees no conflict when one
# lands beside a branch that listed the rest. An audit nobody has watched fail
# is not an audit, so each failure mode has its own case here.
set -uo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
subject=$script_dir/publish-gate.sh
repo_root=$(dirname -- "$script_dir")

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

expect_no_output() {
	case $last_output in
	*"$1"*) fail "output should not mention '$1'" ;;
	esac
}

new_workflow_fixture() { wf=$(mktemp -d "$tmp_root/workflows.XXXXXX"); }

# The three pieces a correct publish job carries, spelled the way ci.yml spells
# them, so the default fixture is a passing one and each case changes exactly
# the thing under test.
full_needs=$'    needs:\n      - forge-rev\n      - web'
pr_guard="    if: github.event_name != 'pull_request'"
push_true='          push: true'

# A workflow shaped like the real ci.yml: two gate jobs (`forge-rev`, `web`) and
# a `build-push` job that pushes an image. $2 is its `needs:` block, $3 its
# `if:` block, $4 anything extra at the top level, $5 the `push:` input — any of
# which may be empty, which is how a job written in ignorance of the gate looks.
write_workflow() {
	local file=$1 needs=$2 guard=$3 toplevel=$4 push=$5
	{
		printf 'name: synthetic\n'
		printf 'on:\n  push:\n    branches: [main]\n  pull_request:\n'
		[ -z "$toplevel" ] || printf '%s\n' "$toplevel"
		printf 'jobs:\n'
		printf '  forge-rev:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo pin\n'
		printf '  web:\n    runs-on: ubuntu-latest\n    needs: forge-rev\n'
		printf '    steps:\n      - run: echo tsc\n'
		printf '  build-push:\n    runs-on: ubuntu-latest\n'
		[ -z "$needs" ] || printf '%s\n' "$needs"
		[ -z "$guard" ] || printf '%s\n' "$guard"
		printf '    steps:\n'
		printf '      - uses: actions/checkout@v4\n'
		printf '      - uses: docker/build-push-action@v6\n'
		printf '        with:\n'
		[ -z "$push" ] || printf '%s\n' "$push"
		printf '          tags: ghcr.io/wiltaylor/aciddog-web:latest\n'
	} >"$file"
}

# Where the publish job sits, so the reported line number is asserted against
# the file rather than against a count kept in step with it by hand.
job_line() { grep -n "^  $2:" "$1" | head -1 | cut -d: -f1; }

# --- the repo's own workflows ----------------------------------------------

start "check-workflows passes this repo's own workflows, seeing every build"
# Cross-checked against a plain grep rather than a hardcoded 2: a legitimately
# added (and properly gated) image build must not turn this red, and a build
# step the scanner stops seeing must.
run check-workflows
expect_ok
expect_output 'each waiting on every gate job in ci.yml'
real_steps=$(grep -c -E '^[[:space:]]*-?[[:space:]]*uses:[[:space:]]*docker/build-push-action@' \
	"$repo_root"/.github/workflows/ci.yml)
[ "$real_steps" -gt 0 ] || fail 'ci.yml builds no image to audit — check the grep'
expect_output ".github/workflows/ci.yml — $real_steps image build step(s)"

start 'the real ci.yml gates the publish jobs on every job it defines'
# The property restated in its own words and checked without the scanner: every
# job key under `jobs:` other than the publish jobs themselves has to appear in
# each publish job's `needs:`. If this and the audit ever disagree, one of them
# is wrong and the disagreement is the finding.
real_ci=$repo_root/.github/workflows/ci.yml

ci_job_keys() {
	awk '/^jobs:/ { inj = 1; next }
		/^[^ ]/ { inj = 0 }
		inj && /^  [A-Za-z0-9_-]+:[ \t]*$/ { j = $1; sub(/:$/, "", j); print j }' "$real_ci"
}
ci_needs_of() {
	awk -v want="$1" '
		/^  [A-Za-z0-9_-]+:[ \t]*$/ { j = $1; sub(/:$/, "", j); injob = (j == want); needs = 0; next }
		!injob { next }
		/^    needs:[ \t]*$/ { needs = 1; next }
		/^    [A-Za-z]/ { needs = 0 }
		needs && /^ +- / { print $2 }' "$real_ci"
}

ci_publishers=$(awk '/^  [A-Za-z0-9_-]+:[ \t]*$/ { j = $1; sub(/:$/, "", j) }
	/uses:[ \t]*docker\/build-push-action@/ { print j }' "$real_ci" | sort -u | tr '\n' ' ')
[ -n "${ci_publishers// /}" ] || fail 'ci.yml has no publish job — check the awk'
for pj in $ci_publishers; do
	pj_needs=$'\n'$(ci_needs_of "$pj")$'\n'
	[ "$pj_needs" != $'\n\n' ] || fail "ci.yml: publish job '$pj' has no block-list needs:"
	while read -r other; do
		[ -n "$other" ] || continue
		case " $ci_publishers " in *" $other "*) continue ;; esac
		case $pj_needs in
		*$'\n'"$other"$'\n'*) ;;
		*) fail "ci.yml: publish job '$pj' does not need gate job '$other'" ;;
		esac
	done < <(ci_job_keys)
done

# --- the headline case: a gate job outside the needs list -------------------

start 'check-workflows fails a publish job that misses a gate job, naming it'
new_workflow_fixture
write_workflow "$wf/ci.yml" '    needs: forge-rev' "$pr_guard" '' "$push_true"
run check-workflows "$wf"
expect_fail
expect_output "ci.yml:$(job_line "$wf/ci.yml" build-push): publish job \`build-push\`"
expect_output 'does not wait for 1 gate job(s)'
expect_output '    - web' # says which one
expect_no_output '    - forge-rev'

start 'check-workflows fails a publish job with no needs: at all'
new_workflow_fixture
write_workflow "$wf/ci.yml" '' "$pr_guard" '' "$push_true"
run check-workflows "$wf"
expect_fail
expect_output 'does not wait for 2 gate job(s)'

start 'check-workflows accepts the scalar, flow-list and block-list needs forms'
# Both spellings of the block list: YAML lets the dashes sit under the key or at
# its own indentation, and they mean the same thing. Failing the flush one would
# order the author to add a line already three lines above — a false alarm on a
# correct file, which is how a guard gets switched off.
for needs_form in '    needs: [forge-rev, web]' \
	$'    needs:\n      - forge-rev\n      - web' \
	$'    needs:\n    - forge-rev\n    - web'; do
	new_workflow_fixture
	write_workflow "$wf/ci.yml" "$needs_form" "$pr_guard" '' "$push_true"
	run check-workflows "$wf"
	expect_ok
	expect_output 'ok — 1 publish job(s) across 1 workflow file(s)'
done

start 'check-workflows does not read `needs: web-e2e` as covering `web`'
new_workflow_fixture
write_workflow "$wf/ci.yml" '    needs: [forge-rev, web-e2e]' "$pr_guard" '' "$push_true"
run check-workflows "$wf"
expect_fail
expect_output '    - web'

start 'check-workflows does not take a job named in a comment as a dependency'
new_workflow_fixture
write_workflow "$wf/ci.yml" '    needs: forge-rev # web is covered by forge-rev' \
	"$pr_guard" '' "$push_true"
run check-workflows "$wf"
expect_fail
expect_output '    - web'

start 'check-workflows stays green when a gate job is added AND listed'
# The audit has to leave the ordinary change alone, or it becomes the thing
# people route around.
new_workflow_fixture
write_workflow "$wf/ci.yml" $'    needs:\n      - forge-rev\n      - web\n      - bridge' \
	"$pr_guard" '' "$push_true"
printf '  bridge:\n    runs-on: ubuntu-latest\n    steps:\n      - run: cargo test\n' >>"$wf/ci.yml"
run check-workflows "$wf"
expect_ok

start 'two publish jobs in the gate file do not have to wait for each other'
# The web image and the updater image are siblings; chaining them would make one
# failure withhold the other for no safety gain.
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" "$pr_guard" '' "$push_true"
{
	printf '  build-push-updater:\n    runs-on: ubuntu-latest\n'
	printf '%s\n' "$full_needs"
	printf '%s\n' "$pr_guard"
	printf '    steps:\n      - uses: docker/build-push-action@v6\n        with:\n'
	printf '%s\n' "$push_true"
	printf '          tags: ghcr.io/wiltaylor/aciddog-updater:latest\n'
} >>"$wf/ci.yml"
run check-workflows "$wf"
expect_ok
expect_output 'ok — 2 publish job(s)'

# --- no second path to the registry ----------------------------------------

start 'check-workflows fails a publish job living outside ci.yml'
# This is the ticket itself: a second workflow triggered by the same push,
# knowing nothing about CI, publishing `latest` from a red commit.
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" "$pr_guard" '' "$push_true"
write_workflow "$wf/docker-image.yml" "$full_needs" "$pr_guard" '' "$push_true"
run check-workflows "$wf"
expect_fail
expect_output 'docker-image.yml'
expect_output 'pushes an image from outside ci.yml'
expect_no_output 'ci.yml:' # the correctly-placed one is left alone

start 'check-workflows reads .yaml as well as .yml'
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" "$pr_guard" '' "$push_true"
write_workflow "$wf/docker-image.yaml" "$full_needs" "$pr_guard" '' "$push_true"
run check-workflows "$wf"
expect_fail
expect_output 'docker-image.yaml'

# --- the pull_request guard -------------------------------------------------

start 'check-workflows fails a publish job with no pull_request guard'
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" '' '' "$push_true"
run check-workflows "$wf"
expect_fail
expect_output 'has no pull_request guard'
expect_output "github.event_name != 'pull_request'"

start 'check-workflows reads the guard out of a folded multi-line if:'
# The real shape: the condition spans five lines under `if: >-`, so a check that
# only looked at the key line would demand a guard that is already there.
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" \
	$'    if: >-\n      ${{ !cancelled()\n      && github.event_name != \'pull_request\'\n      && github.ref == \'refs/heads/main\' }}' \
	'' "$push_true"
run check-workflows "$wf"
expect_ok

start 'check-workflows does not accept the inverted guard'
# `== 'pull_request'` is one character from the correct condition and publishes
# on exactly the events that must not publish.
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" "    if: github.event_name == 'pull_request'" \
	'' "$push_true"
run check-workflows "$wf"
expect_fail
expect_output 'has no pull_request guard'

# --- concurrency has to stay on the jobs ------------------------------------

start 'check-workflows fails a workflow-level concurrency block in the gate file'
# With `cancel-in-progress` up there, a second push cancels the GATE jobs, so a
# run can finish without ever having judged the commit.
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" "$pr_guard" \
	$'concurrency:\n  group: ci-${{ github.ref }}\n  cancel-in-progress: true' "$push_true"
run check-workflows "$wf"
expect_fail
expect_output 'workflow-level `concurrency:`'

start 'check-workflows accepts concurrency on the publish job itself'
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" "$pr_guard" '' "$push_true"
# Re-open the publish job with a job-level block, which is where it belongs.
sed -i 's|^    steps:$|    concurrency:\n      group: docker-image-web\n      cancel-in-progress: true\n    steps:|' "$wf/ci.yml"
run check-workflows "$wf"
expect_ok

# --- what counts as publishing ----------------------------------------------

start 'a build with `push: false` is a gate job, not a publish path'
# An image build that never reaches a registry is not a second publish path: it
# may live outside ci.yml and needs no pull_request guard. Demanding either of
# those would be a false alarm on a correct file, which is how a guard gets
# switched off. It still has to be gated FOR — see the next case.
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" "$pr_guard" '' "$push_true"
{
	printf 'name: smoke\non: [pull_request]\njobs:\n'
	printf '  image-smoke:\n    runs-on: ubuntu-latest\n'
	printf '    steps:\n      - uses: docker/build-push-action@v6\n        with:\n'
	printf '          push: false\n'
	printf '          tags: local/scratch:test\n'
} >"$wf/smoke.yml"
run check-workflows "$wf"
expect_ok
expect_output 'ok — 1 publish job(s) across 2 workflow file(s)'
expect_output 'smoke.yml — 1 image build step(s)'

start 'a `push: false` job inside ci.yml still has to be waited for'
# It is a gate job like any other: if the image cannot even be built, the one
# that ships must not go out either.
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" "$pr_guard" '' "$push_true"
{
	printf '  image-smoke:\n    runs-on: ubuntu-latest\n'
	printf '    steps:\n      - uses: docker/build-push-action@v6\n        with:\n'
	printf '          push: false\n'
	printf '          tags: local/scratch:test\n'
} >>"$wf/ci.yml"
run check-workflows "$wf"
expect_fail
expect_output '    - image-smoke'

start 'check-workflows refuses to guess at a `push:` it cannot read'
# An expression decides at run time whether the image ships, which is a gate
# this file cannot check — and reading it as `false` would be a silent hole in
# the one direction that matters.
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" "$pr_guard" '' \
	'          push: ${{ github.event_name != '"'"'pull_request'"'"' }}'
run check-workflows "$wf"
expect_fail
expect_output 'cannot read'

start 'check-workflows accepts the quoted and flow-mapping spellings of push'
# Missing a spelling would be a SILENT pass, so the counter in the summary is
# the assertion: two publish jobs, not one.
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" "$pr_guard" '' '          push: "true"'
{
	printf '  build-push-updater:\n    runs-on: ubuntu-latest\n'
	printf '%s\n' "$full_needs"
	printf '%s\n' "$pr_guard"
	printf '    steps:\n'
	printf '      - uses: docker/build-push-action@v6\n'
	printf '        with: { push: true, tags: ghcr.io/x/y:latest }\n'
} >>"$wf/ci.yml"
run check-workflows "$wf"
expect_ok
expect_output 'ok — 2 publish job(s)'

start 'check-workflows ignores a commented-out build step'
new_workflow_fixture
write_workflow "$wf/ci.yml" "$full_needs" "$pr_guard" '' "$push_true"
sed -i 's|^      - uses: actions/checkout@v4$|      # - uses: docker/build-push-action@v5\n      - uses: actions/checkout@v4|' "$wf/ci.yml"
run check-workflows "$wf"
expect_ok
expect_output '1 image build step(s)'

# --- the scanner must not be able to become a quiet no-op -------------------

start 'check-workflows fails when the glob matches no workflow file'
new_workflow_fixture
run check-workflows "$wf"
expect_fail
expect_output 'no workflow files in'
printf 'not a workflow\n' >"$wf/README.md"
run check-workflows "$wf"
expect_fail
run check-workflows "$wf/nowhere"
expect_fail
expect_output 'no workflow directory at'

start 'check-workflows fails loudly on a file it can no longer parse'
new_workflow_fixture
# Same content, indented four spaces per level — legal YAML that the structural
# pass does not follow. It must demand a look, not report the file clean.
{
	printf 'name: reindented\non: [push]\njobs:\n'
	printf '    build-push:\n        runs-on: ubuntu-latest\n'
	printf '        steps:\n            - uses: docker/build-push-action@v6\n'
	printf '              with:\n                  push: true\n'
} >"$wf/ci.yml"
run check-workflows "$wf"
expect_fail
expect_output 'the scan understood 0'

start 'check-workflows fails when nothing in the tree publishes an image'
new_workflow_fixture
printf 'name: empty\non: [push]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n' >"$wf/ci.yml"
run check-workflows "$wf"
expect_fail
expect_output 'no job pushes an image'

# --- misc -------------------------------------------------------------------

start 'an unknown subcommand prints usage and fails'
run wibble
expect_fail
expect_output 'usage: publish-gate.sh'

start 'no subcommand prints usage and fails'
run
expect_fail
expect_output 'usage: publish-gate.sh'

if [ "$failures" -eq 0 ]; then
	printf '\npublish-gate.sh: all tests passed\n'
else
	printf '\npublish-gate.sh: %s test(s) failed\n' "$failures" >&2
fi
exit $((failures > 0))
