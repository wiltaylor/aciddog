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
#   forge-rev.sh guard install     install/repair the commit guard in the sibling
#   forge-rev.sh guard check       fail if that guard is missing or modified
#   forge-rev.sh audit-workflows   fail if any workflow checks forge out unpinned
#
# The guard is `forge-guard-hook.sh` next door, installed as the sibling's
# `reference-transaction` hook: it refuses to let that shared checkout point
# HEAD or a local branch at an unpublished commit. `check` verifies it, `sync`
# installs it, and `sync` also records a durable voucher for every revision it
# has proved published, which is what the hook matches against. Read the header
# of that file for the reasoning and for what the guard deliberately does NOT
# cover.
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

# The versioned guard and the hook slot it is installed into. Installed BY COPY
# rather than by pointing `core.hooksPath` at `scripts/`: a hooksPath aimed at a
# directory that has gone away makes git run NO hooks at all, silently, and
# `.tree/<ticket>` worktrees are deleted the moment their ticket completes —
# the guard would fail open with nothing to say so. A copy can go stale
# instead, which `guard check` reports.
GUARD_HOOK_SRC=$script_dir/forge-guard-hook.sh
GUARD_HOOK_NAME=reference-transaction

# Where a revision proved published is recorded, so the guard still admits it
# after FETCH_HEAD has been overwritten. See `vouch_rev`.
VOUCHED_REF=refs/forge-guard/pinned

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

# --- the commit guard ------------------------------------------------------
# Nothing but this hook stops an agent committing into the sibling checkout, and
# doing so strands every worktree on the machine off the pin — that is how
# 37229df happened (t-0a78c9e3f24a). The hook is per-clone, unversioned local
# state, so it has to be installable in one command, idempotent, and CHECKED,
# never assumed: a clone made tomorrow has none.

# The hook's slot in the sibling's own git directory. `--git-common-dir` so a
# forge checkout that is itself a git worktree gets the directory git actually
# reads hooks from, not the per-worktree one it ignores.
guard_hook_path() {
	local dir
	dir=$(forge_git rev-parse --path-format=absolute --git-common-dir 2>/dev/null ||
		forge_git rev-parse --absolute-git-dir)
	printf '%s/hooks/%s\n' "$dir" "$GUARD_HOOK_NAME"
}

# One word for what is wrong with the installed guard, so the caller owns the
# words the user reads: ok | missing | stale | not-executable | hooks-path.
guard_state() {
	local hooks_path installed
	# Checked first because it silently defeats everything below: with
	# core.hooksPath set, `.git/hooks/` is not where git looks, and if the
	# directory it points at is absent git runs no hooks AT ALL without a word.
	hooks_path=$(forge_git config --get core.hooksPath 2>/dev/null || true)
	if [ -n "$hooks_path" ]; then
		printf 'hooks-path\n'
		return 0
	fi
	installed=$(guard_hook_path)
	if [ ! -f "$installed" ]; then
		printf 'missing\n'
	elif ! cmp -s "$GUARD_HOOK_SRC" "$installed"; then
		printf 'stale\n'
	elif [ ! -x "$installed" ]; then
		printf 'not-executable\n'
	else
		printf 'ok\n'
	fi
}

# The lines `check` prints about a guard that is not ok. Kept next to the states
# it describes rather than inline, because `check` reports it alongside pin
# drift and either can be the only problem.
guard_problem_lines() {
	local state=$1 installed
	installed=$(guard_hook_path)
	case $state in
	hooks-path)
		note "  the forge checkout sets core.hooksPath, so the guard would not run"
		note "    $FORGE_DIR — core.hooksPath = $(forge_git config --get core.hooksPath)"
		note "  git reads hooks from there and NOT from .git/hooks, and if that path"
		note "  is missing it runs no hooks at all without saying so. Unset it"
		note "  (git -C $FORGE_DIR config --unset core.hooksPath) and re-run"
		note "  \`just forge-guard-install\`, or install the guard into that"
		note "  directory by hand."
		;;
	missing)
		note "  the commit guard is not installed in the forge checkout"
		note "    expected: $installed"
		note "  Without it nothing stops a commit landing in that shared checkout,"
		note "  which knocks every aciddog worktree off the pin (t-0a78c9e3f24a)."
		note "  Install it:  just forge-guard-install"
		;;
	stale)
		note "  the installed commit guard does not match the versioned source"
		note "    installed: $installed"
		note "    source:    $GUARD_HOOK_SRC"
		note "  A hand-edited or outdated copy is not the guard this tree ships, so"
		note "  it is reported rather than trusted. Diff them if you meant it, then:"
		note "    just forge-guard-install"
		;;
	not-executable)
		note "  the installed commit guard is not executable, so git skips it"
		note "    $installed"
		note "  Repair it:  just forge-guard-install"
		;;
	esac
}

guard_install() {
	require_forge_dir
	[ -f "$GUARD_HOOK_SRC" ] || die \
		"the versioned guard is missing at $GUARD_HOOK_SRC" \
		"  That file IS the guard; without it there is nothing to install."

	local state installed
	state=$(guard_state)
	installed=$(guard_hook_path)

	if [ "$state" = hooks-path ]; then
		die "cannot install the guard while core.hooksPath is set" \
			"  $FORGE_DIR — core.hooksPath = $(forge_git config --get core.hooksPath)" \
			"  git would read hooks from there, not from .git/hooks, so a copy" \
			"  installed here would never run — and a hooksPath pointing at a" \
			"  directory that no longer exists disables hooks entirely, in" \
			"  silence. Refusing to install something that only looks installed." \
			"" \
			"  Unset it and re-run:" \
			"    git -C $FORGE_DIR config --unset core.hooksPath"
	fi
	if [ "$state" = ok ]; then
		say "guard already installed in $FORGE_DIR"
		note "  $installed"
		return 0
	fi

	mkdir -p -- "$(dirname -- "$installed")"
	# Copied to a temporary name and moved into place so a concurrent git
	# operation in this shared checkout never reads a half-written hook.
	local staged=$installed.forge-guard.$$
	cp -- "$GUARD_HOOK_SRC" "$staged"
	chmod 0755 -- "$staged"
	mv -- "$staged" "$installed"

	case $state in
	missing) say "guard installed in $FORGE_DIR" ;;
	*) say "guard repaired in $FORGE_DIR (was: $state)" ;;
	esac
	note "  $installed"
	note "  It refuses to point HEAD or a local branch in that checkout at a"
	note "  commit no remote has served, so a stray commit cannot strand the"
	note "  worktree pool off the .forge-rev pin. Fetch, checkout of a published"
	note "  commit and ref deletion all still work."
	note "  A guardrail, not a lock: the hook can be removed and"
	note "  refs/forge-guard/* written by anyone who means to. \`just forge-check\`"
	note "  is what notices."
}

cmd_guard() {
	case ${1-} in
	install) guard_install ;;
	check)
		require_forge_dir
		local state
		state=$(guard_state)
		if [ "$state" = ok ]; then
			say "ok — the commit guard is installed and current in $FORGE_DIR"
			return 0
		fi
		printf 'forge-rev: the forge checkout is not guarded\n' >&2
		guard_problem_lines "$state" >&2
		exit 1
		;;
	*) usage ;;
	esac
}

# Whether this checkout already carries durable evidence that $1 is published —
# a remote-tracking ref or one of the guard's own vouchers. Deliberately the
# same predicate the hook applies, minus the ephemeral FETCH_HEAD: a revision
# this says yes to is one the hook admits, today and after the next fetch.
rev_is_vouched() {
	local rev=$1 sha
	while IFS= read -r sha; do
		[ "$sha" = "$rev" ] || continue
		return 0
	done < <(forge_git for-each-ref --format='%(objectname)' refs/remotes refs/forge-guard 2>/dev/null)
	return 1
}

# The offline fallback: a commit reachable from a remote-tracking branch was
# published, whatever its own SHA is named by. Safe on the shallow clones this
# workspace actually has even though `branch --contains` is not, because a graft
# boundary can only make ancestry answer NO for a commit that really is an
# ancestor — never yes for one that is not. So it can cost a needless network
# round trip, never a bogus voucher.
rev_reachable_from_remote_branch() {
	local rev=$1 ref
	while IFS= read -r ref; do
		[ -n "$ref" ] || continue
		if forge_git merge-base --is-ancestor "$rev" "$ref" 2>/dev/null; then
			return 0
		fi
	done < <(forge_git for-each-ref --format='%(refname)' refs/remotes 2>/dev/null)
	return 1
}

# Record that $rev is published, durably. The guard needs evidence and the
# obvious sources do not survive: `fetch_rev` proves publication by fetching the
# pin BY OBJECT ID, which updates no remote-tracking ref and writes only
# FETCH_HEAD — and the next fetch of anything overwrites that, while `fetch_rev`
# skips re-fetching an object it already has. Both failure modes were measured
# on this very design; a ref of our own is what fixes them.
#
# Nothing to record if the object is not here yet — the caller fetches first,
# and vouching a missing object would just fail.
vouch_rev() {
	forge_git cat-file -e "$1^{commit}" 2>/dev/null || return 0
	forge_git update-ref "$VOUCHED_REF" "$1"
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
# Every path out of here that succeeds leaves a durable voucher behind, because
# the guard will not let HEAD move onto a revision it cannot see is published.
fetch_rev() {
	local rev=$1
	if forge_git cat-file -e "$rev^{commit}" 2>/dev/null; then
		# Having the object is NOT proof it is published — a commit made in this
		# checkout is here too, and that is precisely the case the guard exists
		# to refuse. Cheap evidence first, then ancestry (offline), then the
		# remote.
		rev_is_vouched "$rev" && return 0
		if rev_reachable_from_remote_branch "$rev"; then
			vouch_rev "$rev"
			return 0
		fi
		remote_has_rev "$rev" || die \
			"$FORGE_DIR has $rev, but nothing here shows it was ever published" \
			"  No remote-tracking ref names it, it is not reachable from one, and" \
			"  $FORGE_REMOTE did not answer for it just now — so either you are" \
			"  offline or the pin names a commit that only exists on this disk." \
			"  Moving the shared checkout onto it would strand every worktree on" \
			"  an unpublishable forge tree, so this stops here." \
			"" \
			"  If it really is published and you are simply offline:" \
			"    git -C $FORGE_DIR update-ref $VOUCHED_REF $rev" \
			"  If it is not, re-pin with: just forge-bump"
		vouch_rev "$rev"
		return 0
	fi
	say "fetching $rev from $(forge_git remote get-url origin 2>/dev/null || echo origin)"
	# A successful fetch IS the publication proof, so vouch on the way out.
	if forge_git fetch --quiet --depth=1 origin "$rev" >/dev/null 2>&1; then
		vouch_rev "$rev"
		return 0
	fi
	say "origin cannot serve it — trying $FORGE_REMOTE"
	forge_git fetch --quiet --depth=1 "$FORGE_REMOTE" "$rev" >/dev/null 2>&1 || die \
		"$FORGE_DIR does not have $rev and the remote would not serve it" \
		"  The pin names a commit that is not published to wiltaylor/forge." \
		"  Push it, or re-pin with: just forge-bump"
	vouch_rev "$rev"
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

# What KIND of drift this is, not just that there is some. `forge-check`'s two
# bare SHAs read as "you are behind, fast-forward" and that is often untrue: in
# the incident behind the guard the checkout had DIVERGED onto an unpushed
# commit, where fast-forwarding is not the fix and bumping the pin is not even
# legal. The shape decides which move is available, so print the shape.
drift_report() {
	local rev=$1 head=$2 published=yes track branch dirty
	rev_is_vouched "$head" || rev_reachable_from_remote_branch "$head" || published=no

	note "  pinned  ($REV_FILE): $rev"
	note "  checked out ($FORGE_DIR): $head"
	local subject
	subject=$(forge_git log -1 --format='%h %an, %ar — %s' "$head" 2>/dev/null || true)
	[ -z "$subject" ] || note "    $subject"
	note ""
	if [ "$published" = yes ]; then
		note "  SHAPE: the checkout is on a PUBLISHED commit, just not the pinned"
		note "  one — the ordinary case. Either move is legal:"
		note "    build against the pin:   just forge-sync"
		note "    or move the pin forward: just forge-bump   (then commit .forge-rev)"
	else
		note "  SHAPE: nothing here shows that commit was ever published — no"
		note "  remote-tracking ref names it and none can reach it. It looks like a"
		note "  commit made INSIDE this shared checkout, which is exactly the"
		note "  accident the guard (below) exists to stop, and it strands every"
		note "  aciddog worktree on this machine, not just yours."
		note "    \`just forge-bump\` CANNOT take it: the pin only accepts a commit"
		note "    wiltaylor/forge can serve, or CI could not check it out."
		note "    So the move is:  just forge-sync"
		note "    The commit is not lost — it stays in $FORGE_DIR's reflog. If it is"
		note "    work worth keeping, push it from your own forge clone first."
	fi
	# Local branches that carry unpushed commits, which is the state 37229df
	# left behind on `main` in both clones and what turned one commit into a
	# lasting mess. `%(upstream:track)` rather than `rev-list`: it is what git
	# itself reports and it works on a shallow clone.
	local ahead=0
	while IFS=$'\t' read -r branch track; do
		case $track in
		*ahead*)
			[ "$ahead" -ne 0 ] || note ""
			ahead=$((ahead + 1))
			note "  ALSO: local branch $branch is $track its upstream — unpushed commits"
			;;
		esac
	done < <(forge_git for-each-ref --format='%(refname:short)%09%(upstream:track)' refs/heads 2>/dev/null)
	[ "$ahead" -eq 0 ] || note "  Clean that up with: git -C $FORGE_DIR branch -f <branch> <its upstream>"

	dirty=$(forge_git status --porcelain 2>/dev/null | head -5 || true)
	if [ -n "$dirty" ]; then
		note ""
		note "  ALSO: the working tree there is dirty, so the checkout may refuse to"
		note "  move at all:"
		printf '%s\n' "$dirty" | sed 's/^/    /'
	fi
}

cmd_check() {
	local rev head state problems=0
	rev=$(pinned_rev)
	require_forge_dir
	head=$(forge_git rev-parse HEAD)
	state=$(guard_state)

	[ "$head" = "$rev" ] || problems=$((problems + 1))
	[ "$state" = ok ] || problems=$((problems + 1))

	if [ "$problems" -eq 0 ]; then
		say "ok — $FORGE_DIR is at the pinned $rev, and guarded"
		return 0
	fi

	# Both halves are reported in one run: they have the same cause often enough
	# (an unguarded clone is how the drift got in) that fixing one and
	# rediscovering the other is a wasted round trip.
	{
		if [ "$head" != "$rev" ]; then
			printf 'forge-rev: the forge checkout is not at the pinned revision\n'
			drift_report "$rev" "$head"
		fi
		if [ "$state" != ok ]; then
			[ "$head" = "$rev" ] || printf '\n'
			printf 'forge-rev: the forge checkout is not guarded\n'
			guard_problem_lines "$state"
		fi
	} >&2
	exit 1
}

cmd_sync() {
	local rev head
	rev=$(pinned_rev)
	require_forge_dir
	# Sync is the one command that already reaches into this checkout to change
	# it, and it is what every "forge is off the pin" message sends people to —
	# so it is where the guard heals itself into a clone that has none. It runs
	# before the early return below on purpose: a checkout already at the pin
	# still needs guarding, and that is the state a fresh clone is in.
	local guard
	guard=$(guard_state)
	case $guard in
	ok) ;;
	hooks-path)
		# Loud, but not fatal: moving the checkout onto the pin is still the
		# thing the caller asked for, and `check` is where an unguarded clone
		# gets stopped. Dying here would also take `aciddog update` with it —
		# selfupdate/binaries.rs runs `just forge-sync` mid hot-swap.
		say "WARNING: the commit guard cannot be installed here"
		guard_problem_lines "$guard"
		;;
	*) guard_install ;;
	esac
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
	# `remote_has_rev` just proved this one published, so bank it while the proof
	# is fresh: the documented next step is `just forge-sync`, and the voucher is
	# what lets the guard admit the pin when the object is already local.
	vouch_rev "$rev"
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
usage: forge-rev.sh <read|check|sync|bump [rev]|guard <install|check>|audit-workflows [dir]>

  read                    print the SHA pinned in .forge-rev
  check                   fail if the sibling forge checkout is off the pin or unguarded
  sync                    move the sibling forge checkout onto the pin (installs the guard)
  bump [rev]              repoint .forge-rev at a published forge commit (default: main)
  guard install           install or repair the commit guard in the sibling checkout
  guard check             fail if that guard is missing, modified or bypassed
  audit-workflows [dir]   fail if any workflow checks forge out without the pin
                          (default: .github/workflows)

Normally reached as `just forge-check` / `just forge-sync` / `just forge-bump` /
`just forge-guard-install` / `just forge-guard-check` / `just forge-pin-audit`.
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
guard)
	shift
	cmd_guard "$@"
	;;
audit-workflows)
	shift
	cmd_audit_workflows "$@"
	;;
*) usage ;;
esac
