#!/usr/bin/env bash
# Tests for scripts/rust-rev.sh. No network, no docker, no real toolchain
# install: `rustc` is a throwaway shell script (ACIDDOG_RUSTC), which is what
# lets the version-comparison cases be exact instead of "whatever this machine
# happens to have".
#
# Two headline cases. `check` catching drift is the guard the whole pin rests
# on — CI installs the pinned version, so a container that has moved off it
# means a clean local clippy no longer predicts CI, which is the bug
# t-3ad6065f176f closed. `check-workflows` is the same idea one level up: it is
# what stops a newly added job from installing `@stable` again, so its failure
# modes are exercised against SYNTHETIC workflow files — pointing them at the
# repo's real ones would pass vacuously the moment the tree is correct.
set -uo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
subject=$script_dir/rust-rev.sh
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

expect_eq() {
	[ "$1" = "$2" ] || fail "expected '$2', got '$1'"
}

# A pin file plus a stand-in rustc. The version line is written verbatim so the
# distro-suffix and nightly cases can use the real shapes.
new_fixture() {
	fixture=$(mktemp -d "$tmp_root/fixture.XXXXXX")
	pin=$fixture/.rust-rev
	export ACIDDOG_RUST_REV_FILE=$pin
	fake_rustc 'rustc 1.95.0 (59807616e 2026-04-14)'
}

# $1 is what `rustc --version` prints; passing nothing removes the binary, so
# the "no compiler to ask" path is reachable.
fake_rustc() {
	if [ $# -eq 0 ]; then
		export ACIDDOG_RUSTC=$fixture/nowhere/rustc
		return
	fi
	mkdir -p "$fixture/bin"
	{
		printf '#!/usr/bin/env bash\n'
		printf 'printf "%%s\\n" %q\n' "$1"
	} >"$fixture/bin/rustc"
	chmod +x "$fixture/bin/rustc"
	export ACIDDOG_RUSTC=$fixture/bin/rustc
}

write_pin() { printf '# comment header\n%s\n' "$1" >"$pin"; }

# A directory of synthetic workflows for `check-workflows`.
new_workflow_fixture() { wf=$(mktemp -d "$tmp_root/workflows.XXXXXX"); }

pinned_toolchain='          toolchain: ${{ needs.rust-rev.outputs.version }}'

# A workflow shaped like the real one: a `rust-rev` job publishing the pin and
# a `builder` job installing a toolchain. $2 is the builder's `needs:` block,
# $3 the action ref and $4 the `toolchain:` line — any of which may be empty,
# which is exactly how a job written in ignorance of the pin looks.
write_workflow() {
	local file=$1 needs=$2 ref=$3 toolchain=$4
	{
		printf 'name: synthetic\n'
		printf 'on: [push]\n'
		printf 'jobs:\n'
		printf '  rust-rev:\n'
		printf '    runs-on: ubuntu-latest\n'
		printf '    outputs:\n'
		printf '      version: ${{ steps.pin.outputs.version }}\n'
		printf '    steps:\n'
		printf '      - id: pin\n'
		printf '        run: scripts/rust-rev.sh read\n'
		printf '  builder:\n'
		printf '    runs-on: ubuntu-latest\n'
		[ -z "$needs" ] || printf '%s\n' "$needs"
		printf '    steps:\n'
		printf '      - uses: actions/checkout@v4\n'
		printf '      - uses: dtolnay/rust-toolchain@%s\n' "$ref"
		printf '        with:\n'
		[ -z "$toolchain" ] || printf '%s\n' "$toolchain"
		printf '          components: rustfmt, clippy\n'
		printf '      - run: cargo clippy -- -D warnings\n'
	} >"$file"
}

# Where the toolchain step sits, so the reported line number is asserted
# against the file rather than against a count kept in step with it by hand.
toolchain_line() { grep -n 'dtolnay/rust-toolchain@' "$1" | head -1 | cut -d: -f1; }

# --- read ------------------------------------------------------------------

start 'read prints the pinned version, ignoring the comment header'
new_fixture
write_pin 1.95.0
run read
expect_ok
expect_eq "$last_output" 1.95.0

start 'read fails when .rust-rev is missing'
new_fixture
run read
expect_fail
expect_output 'missing'
expect_output 'just rust-bump'

start 'read fails when .rust-rev holds no version line'
new_fixture
printf '# only a header\nnot-a-version\n' >"$pin"
run read
expect_fail
expect_output 'no x.y.z Rust version'

start "read explains a pin left at Fedora's package release"
# `rpm -q --qf '%{version}-%{release}'` is the tempting thing to paste in, and
# "holds no version" would read as a corrupt file rather than as packaging.
new_fixture
write_pin 1.95.0-5.fc42
run read
expect_fail
expect_output '1.95.0-5.fc42'
expect_output 'package release, not a compiler version'

# --- check -----------------------------------------------------------------

start 'check passes when the local toolchain is at the pin'
new_fixture
write_pin 1.95.0
run check
expect_ok
expect_output '1.95.0'

start 'check fails on drift, naming both versions and the fix'
new_fixture
write_pin 1.95.0
fake_rustc 'rustc 1.97.1 (8bab26f4f 2026-07-14)'
run check
expect_fail
expect_output '1.95.0' # the pin
expect_output '1.97.1' # what is installed
expect_output 'just rust-bump'
expect_output 'rustup toolchain install 1.95.0'

start "check strips Fedora's release suffix rather than comparing it"
# The container reports 1.95.0-5.fc42 through rpm but `rustc --version` prints
# the bare version with the package build in a trailing parenthesis. Both
# spellings have to satisfy a 1.95.0 pin — the release number is packaging, not
# a different compiler.
new_fixture
write_pin 1.95.0
fake_rustc 'rustc 1.95.0 (59807616e 2026-04-14) (Fedora 1.95.0-5.fc42)'
run check
expect_ok
fake_rustc 'rustc 1.95.0-5.fc42 (59807616e 2026-04-14)'
run check
expect_ok

start 'check does not let a nightly satisfy a stable pin'
# The suffix strip is deliberately numeric-only: 1.95.0-nightly is a different
# compiler from 1.95.0, and a guard that greens on it is worse than none.
new_fixture
write_pin 1.95.0
fake_rustc 'rustc 1.95.0-nightly (abcdef123 2026-04-14)'
run check
expect_fail
expect_output '1.95.0-nightly'

start 'check fails clearly when there is no rustc at all'
new_fixture
write_pin 1.95.0
fake_rustc
run check
expect_fail
expect_output 'on PATH'

start 'check reports a missing pin before looking at the toolchain'
new_fixture
run check
expect_fail
expect_output 'missing'

# --- bump ------------------------------------------------------------------

start 'bump defaults to the local toolchain version'
new_fixture
write_pin 1.90.0
fake_rustc 'rustc 1.95.0 (59807616e 2026-04-14) (Fedora 1.95.0-5.fc42)'
run bump
expect_ok
expect_output 'pinned the Rust toolchain at 1.95.0'
expect_output 'was 1.90.0'
expect_eq "$("$subject" read)" 1.95.0

start 'bump writes a file the do-not-edit header and read agree on'
grep -q 'just rust-bump' "$pin" || fail '.rust-rev lost its header'
expect_eq "$(grep -c -E '^[0-9]+\.[0-9]+\.[0-9]+$' "$pin")" 1

start 'bump is idempotent'
run bump 1.95.0
expect_ok
expect_output 'already pinned'

start 'bump accepts an explicit version'
new_fixture
write_pin 1.95.0
run bump 1.97.1
expect_ok
expect_eq "$("$subject" read)" 1.97.1

start 'bump strips a package release passed on the command line'
new_fixture
write_pin 1.90.0
run bump 1.95.0-5.fc42
expect_ok
expect_eq "$("$subject" read)" 1.95.0

start 'bump refuses a version with no patch component'
# `1.95` is the tempting spelling and the dangerous one: dtolnay's action
# expands a bare minor through a date-derived formula instead of installing it
# verbatim, so the pin would not mean what it reads as.
new_fixture
write_pin 1.90.0
run bump 1.95
expect_fail
expect_output 'patch component'
expect_output '1.95.0'
expect_eq "$("$subject" read)" 1.90.0

start 'bump refuses something that is not a version at all'
new_fixture
write_pin 1.90.0
run bump stable
expect_fail
expect_output 'not an x.y.z Rust version'
expect_eq "$("$subject" read)" 1.90.0

start 'bump works from nothing, so a deleted pin is recoverable'
new_fixture
run bump 1.95.0
expect_ok
expect_eq "$("$subject" read)" 1.95.0

# --- check-workflows: the pin has to stay complete as jobs are added -------

start "check-workflows passes this repo's own workflows, seeing every install"
# Cross-checked against a plain grep rather than a hardcoded 10: a legitimately
# added (and properly pinned) job must not turn this red.
new_fixture
run check-workflows
expect_ok
expect_output 'every one pinned to .rust-rev'
real_uses=$(cat "$repo_root"/.github/workflows/*.yml 2>/dev/null |
	grep -c -E '^[[:space:]]*-?[[:space:]]*uses:[[:space:]]*dtolnay/rust-toolchain@' || true)
[ "$real_uses" -gt 0 ] || fail 'the repo installs no toolchain to audit — check the grep'
expect_output "ok — $real_uses toolchain install(s)"

start 'check-workflows fails a job left on @stable, naming file, job and line'
new_workflow_fixture
write_workflow "$wf/ci.yml" '    needs: rust-rev' stable "$pinned_toolchain"
run check-workflows "$wf"
expect_fail
expect_output "ci.yml:$(toolchain_line "$wf/ci.yml"): job \`builder\`"
expect_output 'dtolnay/rust-toolchain@stable'
expect_output 'uses: dtolnay/rust-toolchain@master' # says how to fix it

start 'check-workflows fails a @master job that names a version of its own'
new_workflow_fixture
write_workflow "$wf/ci.yml" '    needs: rust-rev' master '          toolchain: 1.90.0'
run check-workflows "$wf"
expect_fail
expect_output 'names a toolchain version of its own'
expect_output 'toolchain: ${{ needs.rust-rev.outputs.version }}'

start 'check-workflows fails a hardcoded version even when it matches the pin'
# The literal being right today is exactly how a second copy of the pin gets
# in, and it is the copy nothing updates on the next bump.
new_workflow_fixture
real_pin=$(ACIDDOG_RUST_REV_FILE=$repo_root/.rust-rev "$subject" read)
write_workflow "$wf/ci.yml" '    needs: rust-rev' master "          toolchain: $real_pin"
run check-workflows "$wf"
expect_fail
expect_output 'even when the'

start 'check-workflows fails a @master job with no toolchain input'
new_workflow_fixture
write_workflow "$wf/ci.yml" '    needs: rust-rev' master ''
run check-workflows "$wf"
expect_fail
expect_output 'no `toolchain:` input'

start 'check-workflows fails a pinned job that does not declare needs: rust-rev'
new_workflow_fixture
write_workflow "$wf/ci.yml" '' master "$pinned_toolchain"
run check-workflows "$wf"
expect_fail
expect_output 'does not declare `needs: rust-rev`'

start 'check-workflows accepts the scalar, flow-list and block-list needs forms'
# Both spellings of the block list: YAML lets the dashes sit under the key or
# at its own indentation, and they mean the same thing. Failing the flush one
# would order the author to add a line already three lines above — a false
# alarm on a correct file, which is how a guard gets switched off.
for needs_form in '    needs: rust-rev' \
	'    needs: [forge-rev, rust-rev]' \
	$'    needs:\n      - forge-rev\n      - rust-rev' \
	$'    needs:\n    - forge-rev\n    - rust-rev'; do
	new_workflow_fixture
	write_workflow "$wf/ci.yml" "$needs_form" master "$pinned_toolchain"
	run check-workflows "$wf"
	expect_ok
	expect_output 'ok — 1 toolchain install(s) across 1 workflow file(s)'
done

start 'check-workflows does not read `needs: rust-review` as `needs: rust-rev`'
new_workflow_fixture
write_workflow "$wf/ci.yml" '    needs: rust-review' master "$pinned_toolchain"
run check-workflows "$wf"
expect_fail
expect_output 'does not declare `needs: rust-rev`'

start 'check-workflows rejects a renamed output in the toolchain expression'
# The rebase hazard: `outputs.rev` copied from the forge job resolves to an
# empty string, and the action then hard-fails with an unrelated message.
new_workflow_fixture
write_workflow "$wf/ci.yml" '    needs: rust-rev' master \
	'          toolchain: ${{ needs.rust-rev.outputs.rev }}'
run check-workflows "$wf"
expect_fail
expect_output 'names a toolchain version of its own'

start 'check-workflows accepts the quoted and flow-mapping spellings'
# One `with:` on its own line, one quoted value and one flow mapping all say
# the same thing. Missing a spelling would be a SILENT pass, so the counter in
# the summary is the assertion: three, not fewer.
new_workflow_fixture
{
	printf 'name: spellings\non: [push]\njobs:\n'
	printf '  rust-rev:\n    runs-on: ubuntu-latest\n'
	printf '  plain:\n    runs-on: ubuntu-latest\n    needs: rust-rev\n'
	printf '    steps:\n      - uses: dtolnay/rust-toolchain@master\n        with:\n'
	printf '%s\n' "$pinned_toolchain"
	printf '  quoted:\n    runs-on: ubuntu-latest\n    needs: rust-rev\n'
	printf '    steps:\n      - uses: "dtolnay/rust-toolchain@master"\n        with:\n'
	printf '          toolchain: "${{ needs.rust-rev.outputs.version }}"\n'
	printf '  flowmap:\n    runs-on: ubuntu-latest\n    needs: rust-rev\n'
	printf '    steps:\n      - uses: dtolnay/rust-toolchain@master\n'
	printf '        with: { toolchain: "${{ needs.rust-rev.outputs.version }}", components: clippy }\n'
} >"$wf/ci.yml"
run check-workflows "$wf"
expect_ok
expect_output 'ok — 3 toolchain install(s)'

start 'check-workflows covers every workflow in the directory, not the first one'
new_workflow_fixture
write_workflow "$wf/ci.yml" '    needs: rust-rev' master "$pinned_toolchain"
write_workflow "$wf/docker-image.yaml" '    needs: rust-rev' stable "$pinned_toolchain" # .yaml too
run check-workflows "$wf"
expect_fail
expect_output 'docker-image.yaml'
expect_no_output 'ci.yml:'

# The scanner must not be able to quietly become a no-op: one that matches
# nothing reports success forever, which is worse than having none at all.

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
	printf '    builder:\n        runs-on: ubuntu-latest\n        needs: rust-rev\n'
	printf '        steps:\n            - uses: dtolnay/rust-toolchain@master\n'
	printf '              with:\n'
	printf '                  toolchain: ${{ needs.rust-rev.outputs.version }}\n'
} >"$wf/ci.yml"
run check-workflows "$wf"
expect_fail
expect_output 'the scan understood 0'

start 'check-workflows fails when no workflow installs a toolchain at all'
new_workflow_fixture
printf 'name: empty\non: [push]\njobs:\n  a:\n    runs-on: ubuntu-latest\n    steps:\n      - run: echo hi\n' >"$wf/ci.yml"
run check-workflows "$wf"
expect_fail
expect_output 'no dtolnay/rust-toolchain step found'

start 'check-workflows ignores a commented-out toolchain step'
new_workflow_fixture
{
	printf 'name: commented\non: [push]\njobs:\n'
	printf '  rust-rev:\n    runs-on: ubuntu-latest\n'
	printf '  builder:\n    runs-on: ubuntu-latest\n    needs: rust-rev\n'
	printf '    steps:\n'
	printf '      # - uses: dtolnay/rust-toolchain@stable\n'
	printf '      - uses: dtolnay/rust-toolchain@master\n        with:\n'
	printf '%s\n' "$pinned_toolchain"
} >"$wf/ci.yml"
run check-workflows "$wf"
expect_ok
expect_output 'ok — 1 toolchain install(s)'

# --- misc ------------------------------------------------------------------

start 'an unknown subcommand prints usage and fails'
new_fixture
run wibble
expect_fail
expect_output 'usage: rust-rev.sh'

if [ "$failures" -eq 0 ]; then
	printf '\nrust-rev.sh: all tests passed\n'
else
	printf '\nrust-rev.sh: %s test(s) failed\n' "$failures" >&2
fi
exit $((failures > 0))
