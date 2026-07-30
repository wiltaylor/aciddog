#!/usr/bin/env bash
# The guard behind the container publish gate.
#
# The image build used to live in its own `docker-image.yml`, triggered by the
# same push as CI and depending on nothing in it, so a commit whose CI run was
# red still pushed `ghcr.io/wiltaylor/aciddog-web:latest` and its sha tag — and
# `latest` is the DEFAULT in the deploy path (deploy/env.template,
# docker-compose.yml, deploy.py), not just an alias someone might pin. 11 of the
# last 97 pushes to `main` published from a red commit before t-35aafb2f7366
# moved both publish jobs into ci.yml behind `needs:`.
#
#   publish-gate.sh check-workflows [dir]   fail if the publish gate is not complete
#
# `needs:` IS the gate now, which makes the gate exactly as complete as that
# list. A gate job added to ci.yml six months from now and not added to the
# publish jobs' `needs:` would sit outside it, and git would see no conflict
# doing that — the same rot that took `.forge-rev` (t-b689a31dc819) and
# `.rust-rev` (t-3ad6065f176f) out one job at a time. So the rule here is a
# universal, never a curated subset: EVERY non-publish job in the file has to be
# in EVERY publish job's `needs:`.
#
# Deliberately the same shape as its two neighbours — `forge-rev.sh
# audit-workflows` and `rust-rev.sh check-workflows` — because it is the same
# class of guard over the same files: bash + awk, no YAML parser (this runs from
# `just check` and from a bare CI runner, where yq/jq/PyYAML are all absent),
# and a textual tripwire so a reshaped file fails loudly instead of passing by
# default.
set -euo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
repo_root=$(dirname -- "$script_dir")

WORKFLOW_DIR=$repo_root/.github/workflows

# The one workflow allowed to push an image. Named rather than inferred: the
# whole bug was a SECOND file that could publish on its own, so "wherever the
# publish jobs happen to live" is precisely the thing that must not be
# self-fulfilling here.
GATE_FILE=ci.yml
ACTION=docker/build-push-action
# The guard expression the publish jobs have to carry, verbatim. Written once
# because the failure message quotes it back at the author, and a fix
# suggestion that has drifted from what the check demands is worse than none.
PR_GUARD="github.event_name != 'pull_request'"

# The scan output, filled in by check-workflows and read back by has_need. A
# global rather than a parameter because every lookup wants the whole thing.
scan=

say() { printf 'publish-gate: %s\n' "$*"; }
die() {
	printf 'publish-gate: %s\n' "$1" >&2
	shift
	[ $# -eq 0 ] || printf '%s\n' "$@" >&2
	exit 1
}

# The structural pass behind `check-workflows`. Emits tab-separated records so
# every word the user reads lives in the shell below:
#
#   JOB   <file> <job> <line> <publishes 0|1> <unreadable-push 0|1> <pr-guard 0|1>
#   NEEDS <file> <job> <needed job>
#   FILE  <file> <textual matches> <parsed steps> <workflow-level concurrency 0|1>
#
# A job "publishes" when one of its steps uses docker/build-push-action with
# `push: true`. A step that uses the action with a `push:` this pass cannot read
# is reported rather than assumed harmless: guessing `false` there would be a
# silent hole in exactly the direction this guard exists to close.
workflow_scan_awk() {
	cat <<'AWK'
BEGIN { OFS = "\t"; prev = "" }

function uses_push_action(s) {
	return s ~ /uses:[ \t]*['"]?docker\/build-push-action@/
}

# `push:` as a step input — on its own line or inside a flow mapping. Only a
# bare boolean is read; an expression is left "other" and reported.
function push_true(s) {
	return s ~ /(^|[ \t{,])push:[ \t]*['"]?true['"]?([ \t,}].*)?$/
}
function push_false(s) {
	return s ~ /(^|[ \t{,])push:[ \t]*['"]?false['"]?([ \t,}].*)?$/
}
function any_push(s) {
	return s ~ /(^|[ \t{,])push:[ \t]*[^ \t]/
}

# The canonical spelling, demanded even though `github.event_name == 'push'`
# and friends would also work: a second way to say it is a second thing to get
# subtly wrong, and `== 'pull_request'` is one character from the inversion.
function pr_guard(s) {
	return s ~ /event_name[ \t]*!=[ \t]*['"]pull_request['"]/
}

# One NEEDS record per job named, from any of the three spellings: a scalar, a
# flow list, or an entry of a block list. The comment is cut FIRST — otherwise
# `needs: forge-rev # web is covered by it` would report `web` as a dependency
# that is present, which is a false pass.
function emit_needs(f, s,   t, n, i, parts) {
	t = s
	sub(/#.*$/, "", t)
	sub(/^[ \t]*needs:[ \t]*/, "", t)
	sub(/^[ \t]*-[ \t]*/, "", t)
	gsub(/[^-A-Za-z0-9_]/, " ", t)
	n = split(t, parts, " ")
	for (i = 1; i <= n; i++)
		if (parts[i] != "") print "NEEDS", f, job, parts[i]
}

# A step ends when the next one starts or its job does. Banked rather than
# judged on the spot: `push:` may sit either side of the `uses:` line within the
# same step.
function close_step() {
	if (step_open && step_action) {
		parsed++
		if (step_push == "true") job_pub = 1
		else if (step_push != "false") job_unclear = 1
	}
	step_open = 0; step_action = 0; step_push = "unset"
}

function close_job(f) {
	close_step()
	if (job != "") print "JOB", f, job, job_line, job_pub, job_unclear, job_prguard
	job = ""
	in_steps = 0; in_needs = 0; in_if = 0; step_indent = -1
}

function close_file(f) {
	close_job(f)
	print "FILE", f, textual, parsed, toplevel_conc
}

function step_line_checks(s) {
	if (uses_push_action(s)) step_action = 1
	if (push_true(s)) step_push = "true"
	else if (push_false(s)) step_push = "false"
	else if (step_push == "unset" && any_push(s)) step_push = "other"
}

FNR == 1 {
	if (prev != "") close_file(prev)
	prev = FILENAME
	textual = 0; parsed = 0; toplevel_conc = 0
	in_jobs = 0; in_steps = 0; in_needs = 0; in_if = 0; step_indent = -1
	job = ""; job_line = 0; job_pub = 0; job_unclear = 0; job_prguard = 0
	step_open = 0; step_action = 0; step_push = "unset"
}

{
	line = $0
	sub(/\r$/, "", line)
	if (line ~ /^[ \t]*$/) next

	# Counted before any structural understanding of the file, so a reformat
	# the pass below stops following shows up as textual > parsed and fails
	# loudly, instead of greening a file the scanner no longer reads.
	if (line !~ /^[ \t]*#/ && uses_push_action(line)) textual++
	if (line ~ /^[ \t]*#/) next

	indent = match(line, /[^ ]/) - 1

	if (indent == 0) {
		close_job(prev)
		in_jobs = (line ~ /^jobs:[ \t]*(#.*)?$/)
		# Workflow-level `cancel-in-progress` would start cancelling the GATE
		# jobs on back-to-back pushes — a regression in a different direction,
		# and an easy one to reach for when moving the image builds' own
		# concurrency block around. Recorded here, judged in the shell.
		if (line ~ /^concurrency:/) toplevel_conc = 1
		next
	}
	if (!in_jobs) next

	if (indent == 2) {
		close_job(prev)
		if (line ~ /^  [A-Za-z0-9_-]+:[ \t]*(#.*)?$/) {
			job = line
			sub(/^ +/, "", job)
			sub(/:.*$/, "", job)
			job_line = FNR
			job_pub = 0; job_unclear = 0; job_prguard = 0
		}
		next
	}
	if (job == "") next

	# An entry of a `needs:` block sequence. YAML lets those dashes sit at the
	# key's own indentation as well as under it, and the two mean the same
	# thing, so this runs before the indent-4 branch below can mistake the
	# flush spelling for a job key and drop it.
	if (in_needs && line ~ /^ +- /) {
		emit_needs(prev, line)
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
		in_steps = 0; in_needs = 0; in_if = 0; step_indent = -1
		if (line ~ /^    needs:/) {
			in_needs = 1
			# Scalar and flow-list forms are settled here; the block-list form
			# is picked up from the dashes, above.
			emit_needs(prev, line)
		} else if (line ~ /^    steps:[ \t]*(#.*)?$/) {
			in_steps = 1
		} else if (line ~ /^    if:/) {
			# The guard is nearly always a folded block scalar spanning several
			# lines, so the key line alone is not enough — see the in_if branch.
			in_if = 1
			if (pr_guard(line)) job_prguard = 1
		}
		next
	}

	if (in_if) {
		if (pr_guard(line)) job_prguard = 1
		next
	}
	if (in_needs) next
	if (!step_open) next
	step_line_checks(line)
}

END { if (prev != "") close_file(prev) }
AWK
}

# Every field of a NEEDS record, matched whole, so `needs: web-e2e` is never
# read as `needs: web`.
has_need() {
	local pattern
	pattern=$(printf 'NEEDS\t%s\t%s\t%s' "$1" "$2" "$3")
	printf '%s\n' "$scan" | grep -qxF -- "$pattern"
}

cmd_check_workflows() {
	local dir=${1:-$WORKFLOW_DIR}
	[ -d "$dir" ] || die \
		"no workflow directory at $dir" \
		"  The audit has nothing to read. If the workflows moved, point it at" \
		"  them — finding nothing is not the same as finding nothing wrong."

	# A glob, never the filenames that exist today: a workflow added later that
	# pushes an image has to be caught, or this recreates the very bug it is
	# here to stop, one level up.
	local files=() f
	for f in "$dir"/*.yml "$dir"/*.yaml; do
		if [ -f "$f" ]; then files+=("$f"); fi
	done
	[ ${#files[@]} -gt 0 ] || die \
		"no workflow files in $dir" \
		"  Matched *.yml and *.yaml and found none. A scanner that silently" \
		"  reads nothing reports success forever, so this counts as a failure."

	local prog
	prog=$(workflow_scan_awk)
	scan=$(awk "$prog" "${files[@]}") || die \
		"the workflow scan did not run" \
		"  awk failed over: ${files[*]}"

	local problems=0 publishers=0 nfiles=0
	local kind file a b c d e rel base _f

	# Pass 1 — the JOB records, so pass 2 can ask "every other job in this file"
	# without re-parsing. Kept as newline-delimited `file<TAB>job` text rather
	# than associative arrays: same reason there is no YAML parser here.
	local all_jobs='' pub_jobs=''
	while IFS=$'\t' read -r kind file a b c d e; do
		[ "$kind" = JOB ] || continue
		all_jobs+=$(printf '%s\t%s\n' "$file" "$a")$'\n'
		[ "$c" = 1 ] || continue
		pub_jobs+=$(printf '%s\t%s\n' "$file" "$a")$'\n'
	done <<<"$scan"

	# Pass 2 — the judgements.
	while IFS=$'\t' read -r kind file a b c d e; do
		rel=${file#"$repo_root/"}
		base=${file##*/}
		case $kind in
		JOB)
			if [ "$c" != 1 ] && [ "$d" != 1 ]; then continue; fi
			if [ "$d" = 1 ]; then
				problems=$((problems + 1))
				{
					printf 'publish-gate: %s:%s: job `%s` uses %s with a `push:` this audit cannot read\n' "$rel" "$b" "$a" "$ACTION"
					printf '  It has to be a literal `push: true` or `push: false`. An expression\n'
					printf '  there decides at run time whether the image is published, which is a\n'
					printf '  gate this file cannot check — and assuming it means `false` would be\n'
					printf '  a silent hole in the direction that matters.\n'
				} >&2
			fi
			[ "$c" = 1 ] || continue
			publishers=$((publishers + 1))

			if [ "$base" != "$GATE_FILE" ]; then
				problems=$((problems + 1))
				{
					printf 'publish-gate: %s:%s: job `%s` pushes an image from outside %s\n' "$rel" "$b" "$a" "$GATE_FILE"
					printf '  A second workflow that can publish on its own IS the bug this gate\n'
					printf '  closed: it runs on the same push as CI and knows nothing about it, so\n'
					printf '  a red commit ships `latest` anyway (t-35aafb2f7366).\n'
					printf '  Move the job into %s and give it `needs:` on every job there.\n' "$GATE_FILE"
				} >&2
				continue
			fi

			# Every non-publish job in the same file, in file order.
			local other missing='' n_missing=0
			while IFS=$'\t' read -r _f other; do
				[ -n "$other" ] || continue
				[ "$_f" = "$file" ] || continue
				[ "$other" != "$a" ] || continue
				# Publish jobs do not gate each other: the web image and the
				# updater image are siblings, and chaining them would make one
				# failure withhold the other for no safety gain.
				if printf '%s\n' "$pub_jobs" | grep -qxF -- "$(printf '%s\t%s' "$_f" "$other")"; then
					continue
				fi
				if ! has_need "$file" "$a" "$other"; then
					missing+="    - $other"$'\n'
					n_missing=$((n_missing + 1))
				fi
			done <<<"$all_jobs"

			if [ "$n_missing" -gt 0 ]; then
				problems=$((problems + 1))
				{
					printf 'publish-gate: %s:%s: publish job `%s` does not wait for %s gate job(s)\n' "$rel" "$b" "$a" "$n_missing"
					printf '  `needs:` is the entire gate, so a job missing from it is a job whose\n'
					printf '  failure still ships an image. Add to that job:\n'
					printf '%s' "$missing"
				} >&2
			fi
			;;
		NEEDS) ;;
		FILE)
			# `a` holds the textual match count, `b` the parsed one, `c` the
			# workflow-level concurrency flag.
			nfiles=$((nfiles + 1))
			if [ "$a" != "$b" ]; then
				problems=$((problems + 1))
				{
					printf 'publish-gate: %s: %s line(s) use %s but the scan understood %s\n' "$rel" "$a" "$ACTION" "$b"
					printf '  the file has been reshaped into something this audit no longer\n'
					printf '  parses (a flow mapping, an anchor, an unexpected indent). Refusing\n'
					printf '  to report it clean — teach the scanner in scripts/publish-gate.sh.\n'
				} >&2
			fi
			say "$rel — $b image build step(s)"
			;;
		esac
	done <<<"$scan"

	# The `if:` guard and the workflow-level concurrency ban, both scoped to the
	# gate file, in a second sweep so their messages read in file order.
	local pfile pjob
	while IFS=$'\t' read -r pfile pjob; do
		[ -n "$pjob" ] || continue
		rel=${pfile#"$repo_root/"}
		if ! printf '%s\n' "$scan" | awk -F'\t' -v f="$pfile" -v j="$pjob" \
			'$1 == "JOB" && $2 == f && $3 == j && $7 == 1 { found = 1 } END { exit !found }'; then
			problems=$((problems + 1))
			{
				printf 'publish-gate: %s: publish job `%s` has no pull_request guard\n' "$rel" "$pjob"
				printf '  It lives in the workflow that runs on `pull_request`, so without one\n'
				printf '  every PR — including from a fork — pushes to the registry.\n'
				printf "  add to the job:  if: … %s …\n" "$PR_GUARD"
			} >&2
		fi
	done <<<"$pub_jobs"

	while IFS=$'\t' read -r kind file a b c d e; do
		[ "$kind" = FILE ] || continue
		[ "$c" = 1 ] || continue
		printf '%s\n' "$pub_jobs" | awk -F'\t' -v f="$file" '$1 == f { found = 1 } END { exit !found }' || continue
		rel=${file#"$repo_root/"}
		problems=$((problems + 1))
		{
			printf 'publish-gate: %s: workflow-level `concurrency:` in the file that gates publishing\n' "$rel"
			printf '  With `cancel-in-progress` it cancels the GATE jobs on back-to-back\n'
			printf '  pushes, so a run can end without having judged the commit at all.\n'
			printf '  Put the block on the publish jobs instead — job-level concurrency is\n'
			printf '  where the image builds want it, and only they want it.\n'
		} >&2
	done <<<"$scan"

	if [ "$publishers" -eq 0 ]; then
		problems=$((problems + 1))
		{
			printf 'publish-gate: no job pushes an image in any of the %s workflow file(s)\n' "$nfiles"
			printf '  Either the images stopped being published — in which case this audit\n'
			printf '  wants removing with them — or the scan no longer recognises the build\n'
			printf '  step and has quietly become a no-op. Both need a human.\n'
		} >&2
	fi

	[ "$problems" -eq 0 ] || die \
		"$problems problem(s) above — the publish gate is not complete across $dir" \
		"  Every job that pushes an image has to live in $GATE_FILE and wait on" \
		"  every gate job there, or a red commit reaches GHCR again." \
		"  Background: aciddog-web/CLAUDE.md, 'The container publish gate'."

	say "ok — $publishers publish job(s) across $nfiles workflow file(s), each waiting on every gate job in $GATE_FILE"
}

usage() {
	cat >&2 <<'EOF'
usage: publish-gate.sh <check-workflows [dir]>

  check-workflows [dir]   fail if any job that pushes a container image is not
                          gated on every other job in ci.yml
                          (default: .github/workflows)

Normally reached as `just publish-gate-audit`.
EOF
	exit 2
}

case "${1-}" in
check-workflows)
	shift
	cmd_check_workflows "$@"
	;;
*) usage ;;
esac
