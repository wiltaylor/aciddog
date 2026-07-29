#!/usr/bin/env bash
# Plumbing behind the pinned Rust toolchain version.
#
# The agent container installs Fedora's `rust`/`cargo`/`rustfmt`/`clippy`
# packages, so agents lint at whatever fedora:42 ships. CI used to install
# `dtolnay/rust-toolchain@stable`, which floats on the newest release. clippy
# gains lints every version, so code an agent had proved clean locally could
# still redden CI — the local gate was an improvement, not a guarantee.
#
# `.rust-rev` at the repo root closes that: it names the one toolchain version
# CI installs, and it is the version the image ships. Same shape as
# `.forge-rev` — a versioned file read into a job output and consumed by every
# Rust job, so the version is never duplicated across the workflow.
#
#   rust-rev.sh read              print the pinned version (used by the workflows)
#   rust-rev.sh check             fail if the local toolchain is not at the pin
#   rust-rev.sh check-workflows   fail if any workflow installs a different one
#   rust-rev.sh bump [version]    repoint .rust-rev (default: the local rustc)
#
# The two halves keep each other honest: `check` catches the container drifting
# off the pin on an agent's own machine, and the Dockerfile runs the same
# comparison at build time so a Fedora rust bump breaks the image build instead
# of silently reopening the gap.
#
# Test hooks, unset in normal use: ACIDDOG_RUST_REV_FILE overrides the
# .rust-rev path, ACIDDOG_RUSTC overrides the rustc binary.
set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(dirname -- "$script_dir")

REV_FILE=${ACIDDOG_RUST_REV_FILE:-$repo_root/.rust-rev}
RUSTC=${ACIDDOG_RUSTC:-rustc}
WORKFLOW_DIR=$repo_root/.github/workflows

# The action ref and the input expression every Rust job has to carry. Written
# once here because the audit's message quotes them back at the author, and a
# fix suggestion that has drifted from what the check demands is worse than no
# suggestion at all.
ACTION=dtolnay/rust-toolchain
ACTION_REF=master
TOOLCHAIN_EXPR='${{ needs.rust-rev.outputs.version }}'

say() { printf 'rust-rev: %s\n' "$*"; }
note() { printf '%s\n' "$*"; }
die() {
	printf 'rust-rev: %s\n' "$1" >&2
	shift
	[ $# -eq 0 ] || printf '%s\n' "$@" >&2
	exit 1
}

# Fedora reports the compiler as `1.95.0-5.fc42` (rpm) while `rustc --version`
# prints a bare `1.95.0`; that trailing `-<digits>…` is the PACKAGE release,
# not a compiler difference, so it is dropped before any comparison.
#
# A non-numeric suffix is left alone on purpose: `1.98.0-nightly` and
# `1.98.0-beta.2` are genuinely different compilers from `1.98.0`, and
# stripping them would let a nightly quietly satisfy a stable pin — a guard
# reporting success on the one machine it exists to catch.
strip_release_suffix() {
	local v=$1
	if [[ $v =~ ^([0-9]+\.[0-9]+\.[0-9]+)-[0-9] ]]; then
		printf '%s\n' "${BASH_REMATCH[1]}"
	else
		printf '%s\n' "$v"
	fi
}

is_version() { [[ $1 =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; }

# The pinned version, ignoring the file's comment header.
pinned_rev() {
	[ -f "$REV_FILE" ] || die \
		"$REV_FILE is missing" \
		"  It names the Rust toolchain version CI installs." \
		"  Recreate it with: just rust-bump"
	local rev suffixed
	rev=$(grep -m1 -E '^[0-9]+\.[0-9]+\.[0-9]+$' "$REV_FILE" || true)
	if [ -z "$rev" ]; then
		# The likely hand edit: pasting `rpm -q --qf '%{version}-%{release}'`
		# straight in. Worth its own message — "holds no version" would read
		# as a corrupt file rather than as one character too many.
		suffixed=$(grep -m1 -E '^[0-9]+\.[0-9]+\.[0-9]+-' "$REV_FILE" || true)
		[ -z "$suffixed" ] || die \
			"$REV_FILE holds '$suffixed', which is a package release, not a compiler version" \
			"  Fedora's '-5.fc42' is packaging; rustup and dtolnay/rust-toolchain" \
			"  cannot install it. Pin the bare x.y.z instead." \
			"  Rewrite it with: just rust-bump"
		die \
			"$REV_FILE holds no x.y.z Rust version" \
			"  Rewrite it with: just rust-bump"
	fi
	printf '%s\n' "$rev"
}

write_rev_file() {
	cat >"$REV_FILE" <<EOF
# The Rust toolchain version CI pins to.
#
# It MIRRORS what the agent image ships (fedora:42's \`rust\`/\`cargo\`/\`rustfmt\`/
# \`clippy\` packages, aciddog-web/Dockerfile) so that an agent's local
# \`just check\` and CI run the same lint set. Verified: Fedora's clippy
# 1.95.0-5.fc42 and upstream clippy 1.95.0 have identical lint tables (1046
# lints, same names, same default levels), so installing this version in CI
# reproduces what an agent sees.
#
# Never edit by hand — \`just rust-bump\` rewrites it and re-checks the guards.
# Note the release build stage (\`FROM rust:1-trixie\`) is deliberately NOT
# pinned to this: it only compiles, never lints, so it cannot produce a lint
# surprise. See t-3ad6065f176f.
$1
EOF
}

# `rustc --version` verbatim, e.g.
#   rustc 1.95.0 (59807616e 2026-04-14) (Fedora 1.95.0-5.fc42)
# Kept whole because the mismatch message shows it: the bare x.y.z alone hides
# a nightly or a distro rebuild, which is usually the thing worth seeing.
rustc_version_line() {
	command -v "$RUSTC" >/dev/null 2>&1 || die \
		"no \`$RUSTC\` on PATH" \
		"  The pinned toolchain cannot be checked without a compiler to ask." \
		"  Install Rust, or set ACIDDOG_RUSTC to the binary to use."
	local out
	out=$("$RUSTC" --version 2>&1) || die \
		"\`$RUSTC --version\` failed" \
		"$out"
	[ -n "$out" ] || die "\`$RUSTC --version\` printed nothing"
	printf '%s\n' "$out"
}

# Field 2 of that line, release suffix stripped.
version_of_line() {
	local line=$1 ver
	ver=${line#* }
	ver=${ver%% *}
	[ -n "$ver" ] || die \
		"could not read a version out of: $line" \
		"  Expected \`rustc <x.y.z> (…)\`."
	strip_release_suffix "$ver"
}

cmd_read() { pinned_rev; }

cmd_check() {
	local pinned line actual
	pinned=$(pinned_rev)
	line=$(rustc_version_line)
	actual=$(version_of_line "$line")
	if [ "$pinned" = "$actual" ]; then
		say "ok — this machine runs rustc $actual, the version pinned in $REV_FILE"
		return 0
	fi
	die "the toolchain here is not the one CI installs" \
		"  pinned ($REV_FILE): $pinned" \
		"  installed:          $actual" \
		"    $line" \
		"" \
		"  CI installs the pin, so clippy here no longer judges what clippy" \
		"  there will judge — the skew the pin exists to close." \
		"" \
		"  If this IS the agent image and Fedora moved rust:" \
		"    just rust-bump            (then commit .rust-rev)" \
		"  If this is not the agent image, install the pinned toolchain:" \
		"    rustup toolchain install $pinned && rustup default $pinned"
}

cmd_bump() {
	local requested=${1:-} ver old line
	if [ -n "$requested" ]; then
		ver=$(strip_release_suffix "$requested")
	else
		line=$(rustc_version_line)
		ver=$(version_of_line "$line")
	fi
	if ! is_version "$ver"; then
		# `1.95` is the tempting spelling and the dangerous one: the action's
		# `^1\.[0-9]+$` branch expands a bare minor through a date-derived
		# formula rather than taking it literally, so it would not install
		# what it appears to say.
		if [[ $ver =~ ^[0-9]+\.[0-9]+$ ]]; then
			die \
				"refusing to pin '$ver' — a Rust version needs its patch component" \
				"  dtolnay/rust-toolchain expands a bare '$ver' through a date-derived" \
				"  formula instead of installing it verbatim, so the pin would not" \
				"  mean what it reads as. Write $ver.0 (or whatever rustc reports)."
		fi
		die \
			"refusing to pin '$ver' — not an x.y.z Rust version" \
			"  Pass one, or pass nothing to take the local \`$RUSTC --version\`."
	fi
	old=$(grep -m1 -E '^[0-9]+\.[0-9]+\.[0-9]+$' "$REV_FILE" 2>/dev/null || true)
	if [ "$old" = "$ver" ]; then
		say "already pinned at $ver"
		return 0
	fi
	write_rev_file "$ver"
	say "pinned the Rust toolchain at $ver"
	[ -z "$old" ] || note "  was $old"
	note "  Commit $REV_FILE. CI installs this version, so it has to be the one"
	note "  the agent image ships — \`just rust-check\` is what proves that."
}

# The structural pass behind `check-workflows`. Emits tab-separated records so
# every word the user reads lives in the shell below:
#
#   TOOLCHAIN <file> <line> <job> <ref> <missing|other|pinned> <needs|no-needs>
#   FILE      <file> <textual matches> <parsed uses>
#
# No YAML parser: this runs from `just check` and from a bare CI runner, where
# yq/jq/PyYAML are all absent. The property is textual and the file shape is
# uniform; the FILE record is what keeps that honest — see the `textual`
# counter. Deliberately the same scanner shape as forge-rev.sh's
# audit-workflows, because it is the same class of guard over the same files.
workflow_scan_awk() {
	cat <<'AWK'
BEGIN { OFS = "\t"; prev = "" }

# Whole-word, so `needs: rust-review` is not read as `needs: rust-rev`.
# Normalise-then-match rather than an anchored alternation because this has to
# behave the same under mawk, which is what `awk` is on the runners.
function names_rust_rev(s,   t) {
	t = " " s " "
	gsub(/[^-A-Za-z0-9_]/, " ", t)
	return t ~ / rust-rev /
}

function uses_toolchain_action(s) {
	return s ~ /uses:[ \t]*['"]?dtolnay\/rust-toolchain@/
}

# The ref after the `@`, up to the first character a git ref cannot hold.
function uses_ref(s,   t) {
	t = s
	sub(/^.*dtolnay\/rust-toolchain@/, "", t)
	sub(/[^A-Za-z0-9._\/-].*$/, "", t)
	return t
}

# `toolchain:` as a mapping key — on its own line, or inside a flow mapping.
# The value has to be the rust-rev job output verbatim; a hand-written version
# is refused even when it is the RIGHT one, because a second copy of the pin is
# exactly what this file exists to prevent.
function pinned_toolchain(s) {
	return s ~ /(^|[ \t{,])toolchain:[ \t]*['"]?\$\{\{[ \t]*needs\.rust-rev\.outputs\.version[ \t]*\}\}['"]?([ \t,}].*)?$/
}

function any_toolchain(s) {
	return s ~ /(^|[ \t{,])toolchain:[ \t]*[^ \t]/
}

# A step ends when the next one starts or its job does. Bank it rather than
# judging it: `needs:` is allowed to sit below `steps:` in the same job, so
# job_needs is not final until the job is.
function close_step() {
	if (step_open && step_uses) {
		pend_n++
		pend_line[pend_n] = uses_line
		pend_ref[pend_n] = step_ref
		pend_tc[pend_n] = step_tc
	}
	step_open = 0; step_uses = 0; step_ref = ""; step_tc = "missing"
}

function close_job(f,   i) {
	close_step()
	for (i = 1; i <= pend_n; i++) {
		parsed++
		print "TOOLCHAIN", f, pend_line[i], job, pend_ref[i], pend_tc[i], \
			(job_needs ? "needs" : "no-needs")
	}
	pend_n = 0
	in_steps = 0; in_needs = 0; step_indent = -1
}

function close_file(f) {
	close_job(f)
	print "FILE", f, textual, parsed
}

function step_line_checks(s) {
	if (uses_toolchain_action(s)) { step_uses = 1; uses_line = FNR; step_ref = uses_ref(s) }
	if (pinned_toolchain(s)) step_tc = "pinned"
	else if (step_tc == "missing" && any_toolchain(s)) step_tc = "other"
}

FNR == 1 {
	if (prev != "") close_file(prev)
	prev = FILENAME
	textual = 0; parsed = 0; pend_n = 0
	in_jobs = 0; in_steps = 0; in_needs = 0; step_indent = -1
	job = ""; job_needs = 0
	step_open = 0; step_uses = 0; step_ref = ""; step_tc = "missing"
}

{
	line = $0
	sub(/\r$/, "", line)
	if (line ~ /^[ \t]*$/) next

	# Counted before any structural understanding of the file, so a reformat
	# the pass below stops following shows up as textual > parsed and fails
	# loudly, instead of greening a file the scanner no longer reads.
	if (line !~ /^[ \t]*#/ && uses_toolchain_action(line)) textual++
	if (line ~ /^[ \t]*#/) next

	indent = match(line, /[^ ]/) - 1

	if (indent == 0) {
		close_job(prev)
		in_jobs = (line ~ /^jobs:[ \t]*(#.*)?$/)
		job = ""
		next
	}
	if (!in_jobs) next

	if (indent == 2) {
		close_job(prev)
		job = ""
		if (line ~ /^  [A-Za-z0-9_-]+:[ \t]*(#.*)?$/) {
			job = line
			sub(/^ +/, "", job)
			sub(/:.*$/, "", job)
			job_needs = 0
		}
		next
	}
	if (job == "") next

	# An entry of a `needs:` block sequence. YAML lets those dashes sit at the
	# key's own indentation as well as under it, and the two mean the same
	# thing, so this runs before the indent-4 branch below can mistake the
	# flush spelling for a job key and drop it.
	if (in_needs && line ~ /^ +- /) {
		if (names_rust_rev(line)) job_needs = 1
		next
	}

	# A step item, wherever the list is indented: `steps:` fixes the level on
	# the first dash it sees, so both the 4- and 6-space styles parse.
	if (in_steps && line ~ /^ +- /) {
		if (step_indent < 0) step_indent = indent
		if (indent == step_indent) {
			close_step()
			step_open = 1
			step_line_checks(line)
			next
		}
	}

	if (indent == 4) {
		close_step()
		in_steps = 0; in_needs = 0; step_indent = -1
		if (line ~ /^    needs:/) {
			in_needs = 1
			# Scalar and flow-list forms are settled here; the block-list form
			# is picked up from the dashes, above.
			if (names_rust_rev(line)) job_needs = 1
		} else if (line ~ /^    steps:[ \t]*(#.*)?$/) {
			in_steps = 1
		}
		next
	}

	if (in_needs) next
	if (!step_open) next
	step_line_checks(line)
}

END { if (prev != "") close_file(prev) }
AWK
}

# Fail if any workflow installs a toolchain the pin does not name. The forge
# pin has no equivalent guard, and the note in aciddog-knowledge is explicit
# about the consequence: a job added later with `@stable` would silently
# reintroduce exactly the skew this ticket closed, and git would see no
# conflict doing it.
cmd_check_workflows() {
	local dir=${1:-$WORKFLOW_DIR}
	[ -d "$dir" ] || die \
		"no workflow directory at $dir" \
		"  The audit has nothing to read. If the workflows moved, point it at" \
		"  them — finding nothing is not the same as finding nothing wrong."

	# A glob, never the two filenames that exist today: a third workflow that
	# installs a toolchain has to be caught, or this recreates the very bug it
	# is here to stop, one level up.
	local files=() f
	for f in "$dir"/*.yml "$dir"/*.yaml; do
		if [ -f "$f" ]; then files+=("$f"); fi
	done
	[ ${#files[@]} -gt 0 ] || die \
		"no workflow files in $dir" \
		"  Matched *.yml and *.yaml and found none. A scanner that silently" \
		"  reads nothing reports success forever, so this counts as a failure."

	local prog scan
	prog=$(workflow_scan_awk)
	scan=$(awk "$prog" "${files[@]}") || die \
		"the workflow scan did not run" \
		"  awk failed over: ${files[*]}"

	local problems=0 uses=0 nfiles=0
	local kind file line job ref tc needs rel
	while IFS=$'\t' read -r kind file line job ref tc needs; do
		rel=${file#"$repo_root/"}
		case $kind in
		TOOLCHAIN)
			uses=$((uses + 1))
			if [ "$ref" != "$ACTION_REF" ]; then
				problems=$((problems + 1))
				{
					printf 'rust-rev: %s:%s: job `%s` uses %s@%s\n' "$rel" "$line" "$job" "$ACTION" "$ref"
					printf '  a floating channel installs whatever is newest, which is the skew\n'
					printf '  .rust-rev exists to close. Only @%s takes an explicit version.\n' "$ACTION_REF"
					printf '  use:  uses: %s@%s\n' "$ACTION" "$ACTION_REF"
				} >&2
			fi
			case $tc in
			pinned) ;;
			missing)
				problems=$((problems + 1))
				{
					printf 'rust-rev: %s:%s: job `%s` installs a toolchain with no `toolchain:` input\n' "$rel" "$line" "$job"
					printf '  add to that step:\n'
					printf '    with:\n'
					printf '      toolchain: %s\n' "$TOOLCHAIN_EXPR"
				} >&2
				;;
			other)
				problems=$((problems + 1))
				{
					printf 'rust-rev: %s:%s: job `%s` names a toolchain version of its own\n' "$rel" "$line" "$job"
					printf '  the version has to come from the rust-rev job output, even when the\n'
					printf '  literal is currently correct — a second copy of the pin is what\n'
					printf '  .rust-rev exists to prevent.\n'
					printf '  use:  toolchain: %s\n' "$TOOLCHAIN_EXPR"
				} >&2
				;;
			*)
				problems=$((problems + 1))
				printf 'rust-rev: %s:%s: unrecognised scan status `%s`\n' "$rel" "$line" "$tc" >&2
				;;
			esac
			if [ "$needs" != needs ]; then
				problems=$((problems + 1))
				{
					printf 'rust-rev: %s:%s: job `%s` takes the version from rust-rev but does not declare `needs: rust-rev`\n' "$rel" "$line" "$job"
					printf '  the expression resolves to an empty string without it, and the\n'
					printf '  action hard-fails on an empty `toolchain`.\n'
					printf '  add to the job:  needs: rust-rev\n'
				} >&2
			fi
			;;
		FILE)
			# `line` holds the textual match count, `job` the parsed one.
			nfiles=$((nfiles + 1))
			if [ "$line" != "$job" ]; then
				problems=$((problems + 1))
				{
					printf 'rust-rev: %s: %s line(s) use %s but the scan understood %s\n' "$rel" "$line" "$ACTION" "$job"
					printf '  the file has been reshaped into something this audit no longer\n'
					printf '  parses (a flow mapping, an anchor, an unexpected indent). Refusing\n'
					printf '  to report it clean — teach the scanner in scripts/rust-rev.sh.\n'
				} >&2
			fi
			say "$rel — $job toolchain install(s)"
			;;
		esac
	done <<<"$scan"

	if [ "$uses" -eq 0 ]; then
		problems=$((problems + 1))
		{
			printf 'rust-rev: no %s step found in any of the %s workflow file(s)\n' "$ACTION" "$nfiles"
			printf '  Either CI stopped installing a toolchain — in which case this audit\n'
			printf '  and the .rust-rev pin want removing together — or the scan no longer\n'
			printf '  recognises the steps. Both need a human.\n'
		} >&2
	fi

	[ "$problems" -eq 0 ] || die \
		"$problems problem(s) above — the Rust pin is not enforced across $dir" \
		"  Every toolchain install has to be @$ACTION_REF with the version from" \
		"  the rust-rev job output, or CI lints on a different compiler than" \
		"  agents do." \
		"  Background: aciddog-web/CLAUDE.md, 'The Rust toolchain pin'."

	say "ok — $uses toolchain install(s) across $nfiles workflow file(s), every one pinned to .rust-rev"
}

usage() {
	cat >&2 <<'EOF'
usage: rust-rev.sh <read|check|check-workflows [dir]|bump [version]>

  read                     print the version pinned in .rust-rev
  check                    fail if the local rustc is not at the pin
  check-workflows [dir]    fail if any workflow installs a different toolchain
                           (default: .github/workflows)
  bump [version]           repoint .rust-rev (default: the local rustc version)

Normally reached as `just rust-rev` / `just rust-check` / `just rust-pin-audit`
/ `just rust-bump`.
EOF
	exit 2
}

case "${1-}" in
read) cmd_read ;;
check) cmd_check ;;
check-workflows)
	shift
	cmd_check_workflows "$@"
	;;
bump)
	shift
	cmd_bump "$@"
	;;
*) usage ;;
esac
