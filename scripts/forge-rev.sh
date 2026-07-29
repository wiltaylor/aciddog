#!/usr/bin/env bash
# Plumbing behind the pinned forge revision.
#
# aciddog reaches the forge framework through a SIBLING CHECKOUT by relative
# path (pnpm `link:../../forge/packages/*`, Cargo `path = "../../../forge/…"`,
# the Dockerfile's `forge` build context), so nothing in the dependency graph
# carries a revision. `.forge-rev` at the repo root is the single source of
# truth for the forge commit this tree builds against: CI checks forge out at
# that SHA and the recipes below hold the local sibling checkout to it.
#
#   forge-rev.sh read              print the pinned SHA (used by the workflows)
#   forge-rev.sh check             fail if the sibling checkout is not at the pin
#   forge-rev.sh sync              move the sibling checkout onto the pin
#   forge-rev.sh bump [rev]        repoint .forge-rev at a PUBLISHED forge commit
#   forge-rev.sh audit-workflows   fail if any workflow checks forge out unpinned
#
# Test hooks, unset in normal use: ACIDDOG_FORGE_REV_FILE overrides the
# .forge-rev path, ACIDDOG_FORGE_DIR overrides the sibling checkout,
# ACIDDOG_FORGE_REMOTE overrides the canonical wiltaylor/forge URL.
set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(dirname -- "$script_dir")

# Resolved from this script's own location, never hardcoded: there are two live
# layouts — a plain clone with forge beside it, and the worktree pool, where
# every `<repo>/.tree/<ticket>` shares one `<repo>/.tree/forge`.
REV_FILE=${ACIDDOG_FORGE_REV_FILE:-$repo_root/.forge-rev}
FORGE_DIR=${ACIDDOG_FORGE_DIR:-$(dirname -- "$repo_root")/forge}

# The remote a pin has to be published to, which is the one CI's
# `actions/checkout` fetches — NOT whatever `origin` happens to be in the
# sibling checkout. On a fork-based sibling those differ, and proving a SHA
# against the fork would bless a pin CI cannot resolve.
FORGE_REMOTE=${ACIDDOG_FORGE_REMOTE:-https://github.com/wiltaylor/forge.git}

WORKFLOW_DIR=$repo_root/.github/workflows

say() { printf 'forge-rev: %s\n' "$*"; }
note() { printf '%s\n' "$*"; }
die() {
	printf 'forge-rev: %s\n' "$1" >&2
	shift
	[ $# -eq 0 ] || printf '%s\n' "$@" >&2
	exit 1
}

forge_git() { git -C "$FORGE_DIR" "$@"; }

require_forge_dir() {
	[ -d "$FORGE_DIR" ] || die \
		"no forge checkout at $FORGE_DIR" \
		"  aciddog builds against forge as a sibling checkout. Clone it:" \
		"    git clone https://github.com/wiltaylor/forge.git $FORGE_DIR"
	forge_git rev-parse --git-dir >/dev/null 2>&1 || die \
		"$FORGE_DIR is not a git checkout" \
		"  The pinned revision can only be enforced against a real clone."
}

# The pinned SHA, ignoring the file's comment header.
pinned_rev() {
	[ -f "$REV_FILE" ] || die \
		"$REV_FILE is missing" \
		"  It names the forge commit this tree builds against." \
		"  Recreate it with: just forge-bump"
	local rev
	rev=$(grep -m1 -E '^[0-9a-f]{40}$' "$REV_FILE" || true)
	[ -n "$rev" ] || die \
		"$REV_FILE holds no 40-hex forge SHA" \
		"  Rewrite it with: just forge-bump"
	printf '%s\n' "$rev"
}

write_rev_file() {
	cat >"$REV_FILE" <<EOF
# The wiltaylor/forge commit this aciddog tree builds against.
#
# Single source of truth: the CI and Docker workflows check forge out at this
# SHA, and \`just forge-check\` holds the local sibling checkout to it. Because
# it is versioned with the commit, an old aciddog commit still names the exact
# forge tree that built it.
#
# Never edit by hand — \`just forge-bump [rev]\` refuses a commit that has not
# been pushed to wiltaylor/forge, which is the whole point of the file.
$1
EOF
}

# True when wiltaylor/forge can prove it has the commit. A branch tip settles
# it outright; otherwise we ask the remote to serve the object directly, which
# GitHub only honours for commits reachable from a ref
# (uploadpack.allowReachableSHA1InWant). A successful fetch is therefore the
# reachability proof, and it works from a shallow clone, which `git branch -r
# --contains` does not. An unpushed local commit can never satisfy it.
#
# Asked of $FORGE_REMOTE by URL, never of the sibling's `origin`: origin is a
# fork on plenty of setups, and "published to the fork" is not the property CI
# depends on. Querying the canonical remote IS the proof; matching origin's URL
# against a list of spellings would only be a proxy for it.
remote_has_rev() {
	local rev=$1
	if forge_git ls-remote --heads "$FORGE_REMOTE" | grep -q "^$rev[[:space:]]"; then
		return 0
	fi
	forge_git fetch --quiet --depth=1 "$FORGE_REMOTE" "$rev" >/dev/null 2>&1
}

# Make the commit available locally. Both live sibling checkouts are shallow,
# so the pinned SHA is usually absent and a bare `git checkout` would not find
# it. `origin` first because it is the cheap, usually-right answer; the
# canonical remote after it, so a fork-based sibling can still reach a pin only
# upstream carries.
fetch_rev() {
	local rev=$1
	if forge_git cat-file -e "$rev^{commit}" 2>/dev/null; then
		return 0
	fi
	say "fetching $rev from $(forge_git remote get-url origin 2>/dev/null || echo origin)"
	forge_git fetch --quiet --depth=1 origin "$rev" >/dev/null 2>&1 && return 0
	say "origin cannot serve it — trying $FORGE_REMOTE"
	forge_git fetch --quiet --depth=1 "$FORGE_REMOTE" "$rev" >/dev/null 2>&1 || die \
		"$FORGE_DIR does not have $rev and the remote would not serve it" \
		"  The pin names a commit that is not published to wiltaylor/forge." \
		"  Push it, or re-pin with: just forge-bump"
}

# Resolve what the operator asked for to a full SHA: a literal SHA is taken
# verbatim (remote_has_rev judges it), then remote branches and tags, then a
# local revision expression — `just forge-bump HEAD` is the natural way to pin
# what you have checked out, and the guard is what stops it when unpushed.
#
# Branches and tags come from $FORGE_REMOTE, so `just forge-bump main` means
# wiltaylor/forge's main even on a fork-based sibling. The local fallback stays:
# it is how `forge-bump HEAD` reaches the publish guard rather than failing to
# resolve at all.
resolve_rev() {
	local input=$1 short=${1#origin/} sha
	if [[ $input =~ ^[0-9a-f]{40}$ ]]; then
		printf '%s\n' "$input"
		return
	fi
	# ls-remote exits non-zero when a pattern matches nothing; falling through
	# to the next lookup is the point, so do not let that abort the script.
	sha=$(forge_git ls-remote "$FORGE_REMOTE" "refs/heads/$short" 2>/dev/null | head -1 | cut -f1 || true)
	if [ -z "$sha" ]; then
		# Prefer an annotated tag's peeled commit over the tag object.
		sha=$(forge_git ls-remote "$FORGE_REMOTE" "refs/tags/$short" "refs/tags/$short^{}" 2>/dev/null |
			awk '$2 ~ /\^\{\}$/ { print $1; peeled = 1; exit } { plain = $1 }
			     END { if (!peeled) print plain }' || true)
	fi
	if [ -z "$sha" ]; then
		sha=$(forge_git rev-parse --verify --quiet "$input^{commit}" || true)
	fi
	[ -n "$sha" ] || die \
		"cannot resolve '$input' to a forge commit" \
		"  Tried wiltaylor/forge branches and tags, then $FORGE_DIR itself."
	printf '%s\n' "$sha"
}

rebuild_hint() {
	note "  forge gitignores dist/ and the @forge/* exports point into it, so"
	note "  rebuild the linked packages:"
	note "    (cd $FORGE_DIR && pnpm install --filter './packages/**' && pnpm --filter './packages/**' run build)"
}

cmd_read() { pinned_rev; }

cmd_check() {
	local rev head
	rev=$(pinned_rev)
	require_forge_dir
	head=$(forge_git rev-parse HEAD)
	if [ "$head" = "$rev" ]; then
		say "ok — $FORGE_DIR is at the pinned $rev"
		return 0
	fi
	die "the forge checkout is not at the pinned revision" \
		"  pinned  ($REV_FILE): $rev" \
		"  checked out ($FORGE_DIR): $head" \
		"" \
		"  Build against the pin:      just forge-sync" \
		"  Or move the pin forward:    just forge-bump   (then commit .forge-rev)"
}

cmd_sync() {
	local rev head
	rev=$(pinned_rev)
	require_forge_dir
	head=$(forge_git rev-parse HEAD)
	if [ "$head" = "$rev" ]; then
		say "$FORGE_DIR is already at the pinned $rev"
		return 0
	fi
	# Worth saying out loud: in the worktree pool this directory is shared by
	# every worktree, so moving it is a side effect outside the caller's own.
	say "moving $FORGE_DIR"
	note "  from $head"
	note "    to $rev (the pin in $REV_FILE)"
	note "  NOTE: every aciddog worktree builds against this one checkout, so"
	note "  this also moves forge for anything else running against it."
	fetch_rev "$rev"
	forge_git checkout --quiet --detach "$rev" || die \
		"could not check $FORGE_DIR out at $rev" \
		"  Local changes there are in the way — sort them out and re-run."
	say "$FORGE_DIR is now at $rev (detached HEAD)"
	rebuild_hint
}

cmd_bump() {
	local requested=${1:-main} rev old
	require_forge_dir
	rev=$(resolve_rev "$requested")
	remote_has_rev "$rev" || die \
		"refusing to pin $rev — it is not published to wiltaylor/forge" \
		"  It is not a branch tip there and the remote will not serve it, so" \
		"  nothing there can reach it. Almost always this is a forge commit" \
		"  that is still only on your disk — or one pushed to a fork only," \
		"  which is just as unreachable for CI." \
		"  Asked: $FORGE_REMOTE" \
		"" \
		"  Push it to wiltaylor/forge from $FORGE_DIR first, then re-run this." \
		"  (aciddog CI checks out wiltaylor/forge, so a commit it cannot fetch" \
		"  would turn main red with no aciddog change involved — that is exactly" \
		"  the failure this pin exists to stop.)"
	old=$(grep -m1 -E '^[0-9a-f]{40}$' "$REV_FILE" 2>/dev/null || true)
	if [ "$old" = "$rev" ]; then
		say "already pinned at $rev"
		return 0
	fi
	write_rev_file "$rev"
	say "pinned forge at $rev"
	[ -z "$old" ] || note "  was $old"
	local subject
	subject=$(forge_git log -1 --format=%s "$rev" 2>/dev/null || true)
	[ -z "$subject" ] || note "  $subject"
	note "  Commit $REV_FILE, and run \`just forge-sync\` to build against it."
}

# The structural pass behind `audit-workflows`. Emits tab-separated records so
# every word the user reads lives in the shell below:
#
#   CHECKOUT <file> <line> <job> <ok|no-ref|no-needs>
#   FILE     <file> <textual matches> <parsed checkouts>
#
# There is no YAML parser here on purpose: this runs from `just check` and from
# a bare CI runner, where yq/jq/PyYAML are all absent. The property is textual
# and the file shape is uniform, and the FILE record is what keeps that honest
# — see the `textual` counter.
workflow_scan_awk() {
	cat <<'AWK'
BEGIN { OFS = "\t"; prev = "" }

# Whole-word, so `needs: forge-review` is not read as `needs: forge-rev`.
# Written as a normalise-then-match rather than an anchored alternation because
# this has to behave the same under mawk, which is what `awk` is on the runners.
function names_forge_rev(s,   t) {
	t = " " s " "
	gsub(/[^-A-Za-z0-9_]/, " ", t)
	return t ~ / forge-rev /
}

# A step ends when the next one starts or its job does. Bank it rather than
# judging it: `needs:` is allowed to sit below `steps:` in the same job, so
# job_needs is not final until the job is.
function close_step() {
	if (step_open && step_forge) {
		pend_n++
		pend_line[pend_n] = forge_line
		pend_ref[pend_n] = step_ref
	}
	step_open = 0; step_forge = 0; step_ref = 0
}

function close_job(f,   i, status) {
	close_step()
	for (i = 1; i <= pend_n; i++) {
		parsed++
		if (!pend_ref[i]) status = "no-ref"
		else if (!job_needs) status = "no-needs"
		else status = "ok"
		print "CHECKOUT", f, pend_line[i], job, status
	}
	pend_n = 0
	in_steps = 0; in_needs = 0; step_indent = -1
}

function close_file(f) {
	close_job(f)
	print "FILE", f, textual, parsed
}

# The two properties, wherever in the step they appear — including on the dash
# line itself, which is legal for a one-line step.
#
# The repository match ends at the end of the VALUE, not just at the end of
# `wiltaylor/forge`, so a sibling repo like wiltaylor/forge-docs is not ordered
# to carry a pin that has nothing to do with it. The terminator has to admit a
# trailing comment and a flow mapping (`with: { repository: wiltaylor/forge,
# ref: … }`) as well as end-of-line, or tightening it would trade a wrong
# demand for a silent miss — the far worse of the two. Kept in one function
# because the textual tripwire below uses the same expression, and the two
# drifting apart would fire that tripwire on a file that is perfectly fine.
function forge_repository_line(s) {
	return s ~ /repository:[ \t]*['"]?wiltaylor\/forge['"]?([ \t,}].*)?$/
}

function step_line_checks(s) {
	if (forge_repository_line(s)) { step_forge = 1; forge_line = FNR }
	if (s ~ /ref:[ \t]*['"]?\$\{\{[ \t]*needs\.forge-rev\.outputs\.rev[ \t]*\}\}/) step_ref = 1
}

FNR == 1 {
	if (prev != "") close_file(prev)
	prev = FILENAME
	textual = 0; parsed = 0; pend_n = 0
	in_jobs = 0; in_steps = 0; in_needs = 0; step_indent = -1
	job = ""; job_needs = 0
	step_open = 0; step_forge = 0; step_ref = 0; forge_line = 0
}

{
	line = $0
	sub(/\r$/, "", line)
	if (line ~ /^[ \t]*$/) next

	# Counted before any structural understanding of the file, so a reformat
	# the pass below stops following shows up as textual > parsed and fails
	# loudly, instead of greening a file the scanner no longer reads.
	if (line !~ /^[ \t]*#/ && forge_repository_line(line)) textual++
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
		if (names_forge_rev(line)) job_needs = 1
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
			if (names_forge_rev(line)) job_needs = 1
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

# Fail if any workflow checks wiltaylor/forge out without taking its ref from
# the pin. The pin was correct when it was written; nothing made it stay that
# way, and a job added on main while a branch was in flight rebased cleanly
# straight past it once already (t-b689a31dc819).
cmd_audit_workflows() {
	local dir=${1:-$WORKFLOW_DIR}
	[ -d "$dir" ] || die \
		"no workflow directory at $dir" \
		"  The audit has nothing to read. If the workflows moved, point it at" \
		"  them — finding nothing is not the same as finding nothing wrong."

	# A glob, never the two filenames that exist today: a third workflow that
	# checks forge out has to be caught, or this recreates the very bug it is
	# here to stop, one level up.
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

	local problems=0 checkouts=0 nfiles=0
	local kind file line job status rel
	while IFS=$'\t' read -r kind file line job status; do
		rel=${file#"$repo_root/"}
		case $kind in
		CHECKOUT)
			checkouts=$((checkouts + 1))
			case $status in
			ok) ;;
			no-ref)
				problems=$((problems + 1))
				{
					printf 'forge-rev: %s:%s: job `%s` checks out wiltaylor/forge WITHOUT the pin\n' "$rel" "$line" "$job"
					printf '  it floats on forge@main, which is what .forge-rev exists to stop.\n'
					printf '  add to that checkout step:  ref: ${{ needs.forge-rev.outputs.rev }}\n'
					printf '  and to the job:             needs: forge-rev\n'
				} >&2
				;;
			no-needs)
				problems=$((problems + 1))
				{
					printf 'forge-rev: %s:%s: job `%s` pins the forge checkout but does not declare `needs: forge-rev`\n' "$rel" "$line" "$job"
					printf '  the ref expression resolves to an empty string without it, so the\n'
					printf '  checkout floats on forge@main just the same.\n'
					printf '  add to the job:  needs: forge-rev\n'
				} >&2
				;;
			*)
				problems=$((problems + 1))
				printf 'forge-rev: %s:%s: unrecognised scan status `%s`\n' "$rel" "$line" "$status" >&2
				;;
			esac
			;;
		FILE)
			# `line` holds the textual match count, `job` the parsed one.
			nfiles=$((nfiles + 1))
			if [ "$line" != "$job" ]; then
				problems=$((problems + 1))
				{
					printf 'forge-rev: %s: %s line(s) name wiltaylor/forge as a `repository:` but the scan understood %s\n' "$rel" "$line" "$job"
					printf '  the file has been reshaped into something this audit no longer\n'
					printf '  parses (a flow mapping, an anchor, an unexpected indent). Refusing\n'
					printf '  to report it clean — teach the scanner in scripts/forge-rev.sh.\n'
				} >&2
			fi
			say "$rel — $job forge checkout(s)"
			;;
		esac
	done <<<"$scan"

	if [ "$checkouts" -eq 0 ]; then
		problems=$((problems + 1))
		{
			printf 'forge-rev: no forge checkout found in any of the %s workflow file(s)\n' "$nfiles"
			printf '  Either they stopped checking forge out — in which case this audit\n'
			printf '  and the .forge-rev pin want removing together — or the scan no\n'
			printf '  longer recognises them. Both need a human.\n'
		} >&2
	fi

	[ "$problems" -eq 0 ] || die \
		"$problems problem(s) above — the forge pin is not enforced across $dir" \
		"  Every step that checks wiltaylor/forge out has to take its ref from" \
		"  the .forge-rev pin, or CI silently builds against forge@main again." \
		"  Background: aciddog-web/CLAUDE.md, 'The forge revision pin'."

	say "ok — $checkouts forge checkout(s) across $nfiles workflow file(s), every one pinned to .forge-rev"
}

usage() {
	cat >&2 <<'EOF'
usage: forge-rev.sh <read|check|sync|bump [rev]|audit-workflows [dir]>

  read                    print the SHA pinned in .forge-rev
  check                   fail if the sibling forge checkout is not at the pin
  sync                    move the sibling forge checkout onto the pin
  bump [rev]              repoint .forge-rev at a published forge commit (default: main)
  audit-workflows [dir]   fail if any workflow checks forge out without the pin
                          (default: .github/workflows)

Normally reached as `just forge-check` / `just forge-sync` / `just forge-bump` /
`just forge-pin-audit`.
EOF
	exit 2
}

case "${1-}" in
read) cmd_read ;;
check) cmd_check ;;
sync) cmd_sync ;;
bump)
	shift
	cmd_bump "$@"
	;;
audit-workflows)
	shift
	cmd_audit_workflows "$@"
	;;
*) usage ;;
esac
