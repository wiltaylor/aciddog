#!/usr/bin/env bash
# forge-guard — a `reference-transaction` hook for the SHARED forge sibling
# checkout aciddog builds against.
#
# This file is the VERSIONED SOURCE. It runs from a copy installed as
# `<forge>/.git/hooks/reference-transaction`; install or repair that copy with
# `just forge-guard-install`, and `just forge-check` compares the two so a
# missing, stale or hand-edited copy is reported instead of trusted.
#
# WHY IT EXISTS. aciddog reaches forge as a sibling checkout by relative path
# (pnpm `link:`, Cargo `path`), so no lockfile carries a revision — the working
# checkout *is* what the build sees, and `.forge-rev` is the only thing holding
# it in place. One checkout is shared by every aciddog worktree and every agent
# running against it, so a single commit made in here knocks the whole pool off
# the pin: `just forge-check`, and with it every `just check`, fails for
# everyone until someone syncs it back. That happened on 2026-07-29 — an agent
# committed onto this checkout's `main` (37229df, a patch already published as
# 9f6bf79, so it added nothing at all) and it cost three tickets' time.
#
# THE INVARIANT. This checkout may only ever point `HEAD` or a local branch at
# a commit that is PUBLISHED — one a remote has served us, evidenced by a
# remote-tracking ref, by `FETCH_HEAD`, or by the durable `refs/forge-guard/*`
# vouchers `scripts/forge-rev.sh` writes once it has proved a revision
# published. Fetching, checking a published commit out, stashing and DELETING
# refs all stay allowed; committing, amending, cherry-picking, reverting,
# merging and `git am` do not.
#
# WHY THIS HOOK AND NOT `pre-commit`. `pre-commit` sees `git commit` and
# nothing else: `--no-verify` skips it, and `cherry-pick` and `revert` run
# through git's sequencer, which never invokes it at all — no combination of
# the `pre-*` hooks closes those. `reference-transaction` fires on every ref
# update, so there is no path around it. (`git am` matters here specifically:
# the documented way to move a forge change out of an aciddog worktree is a
# `format-patch` / `git am` round trip, so patch application is a path agents
# are actively told to use near this checkout.)
#
# WHAT IT IS NOT. A sandbox. `refs/forge-guard/*` is writable, and a hook can
# be deleted by anyone who means to — this stops the ACCIDENT, which is the
# whole of the threat model. The versioned detection layer in
# `scripts/forge-rev.sh check` is what covers a clone where the hook is gone or
# was never installed.
#
# Matching is by SHA, never by ancestry (`merge-base --is-ancestor`,
# `branch --contains`): both real forge checkouts are shallow, where those
# answer wrong.
set -uo pipefail

# `prepared` is the only phase that can still refuse the transaction; the
# `committed` and `aborted` callbacks are after the fact.
[ "${1-}" = prepared ] || exit 0

zero=0000000000000000000000000000000000000000

# Empty rather than fatal if it cannot be resolved: `for-each-ref` below still
# works, and only the FETCH_HEAD evidence is lost.
git_dir=$(git rev-parse --absolute-git-dir 2>/dev/null || true)

# Every SHA this checkout can show came from a remote. Collected once, lazily —
# most transactions are skipped outright by the case list below.
#
# `refs/tags/*` is deliberately NOT evidence: a local tag on a local commit
# would otherwise launder it into a published one.
evidence=
load_evidence() {
	[ -z "$evidence" ] || return 0
	evidence=$(git for-each-ref --format='%(objectname)' refs/remotes refs/forge-guard 2>/dev/null)
	# `git fetch <sha>` updates no remote-tracking ref, so for a pin that is
	# not the current branch tip FETCH_HEAD is the only fresh evidence there
	# is. It is also ephemeral — the next fetch overwrites it — which is why
	# forge-rev.sh records a durable voucher as well.
	if [ -n "$git_dir" ] && [ -f "$git_dir/FETCH_HEAD" ]; then
		evidence=$evidence$'\n'$(awk '{ print $1 }' "$git_dir/FETCH_HEAD" 2>/dev/null || true)
	fi
	# A newline keeps the empty case from matching everything below.
	evidence=$evidence$'\n'
}

is_published() {
	local sha
	load_evidence
	while IFS= read -r sha; do
		[ "$sha" = "$1" ] || continue
		return 0
	done <<<"$evidence"
	return 1
}

refused=0
while read -r old new ref; do
	via=
	case $ref in
	# Remote-tracking refs and FETCH_HEAD are how publication arrives in the
	# first place. Tags, stash and bisect refs cannot move what the build
	# compiles. `refs/forge-guard/*` MUST be here: it is the namespace the
	# vouchers live in, and guarding it would trip the guard that reads it.
	refs/remotes/* | refs/tags/* | refs/stash | refs/notes/* | refs/bisect/* | refs/forge-guard/* | FETCH_HEAD | ORIG_HEAD)
		continue
		;;
	esac
	# Deletions are permitted on purpose: cleaning a stale local branch up —
	# `git branch -f main origin/main`, `git branch -D main` — has to stay
	# possible with the guard live, or the guard would freeze the very mess it
	# is here to prevent.
	[ "$new" = "$zero" ] && continue
	# A transaction that does not change the value cannot introduce drift
	# (`git pack-refs`, a re-`checkout` of where you already are).
	[ "$new" = "$old" ] && continue
	# `git checkout <branch>` / `git switch` writes HEAD as a SYMREF, so the
	# value is `ref:refs/heads/<branch>`, not a SHA. Judge where that resolves:
	# attaching HEAD to a branch is exactly as safe as where the branch points,
	# and reading the raw value as a SHA would refuse it with nonsense.
	if [ "${new#ref:}" != "$new" ]; then
		target=${new#ref:}
		resolved=$(git rev-parse --verify --quiet "$target^{commit}" 2>/dev/null || true)
		# A symref aimed at a branch that does not exist yet points at no
		# commit, so there is nothing here to judge.
		[ -n "$resolved" ] || continue
		via=" (via $target)"
		new=$resolved
	fi
	is_published "$new" && continue

	refused=1
	{
		printf 'forge-guard: refusing to point %s%s at %s — that commit is not published.\n' "$ref" "$via" "${new:0:12}"
		printf '\n'
		printf '  This is the forge checkout SHARED by every aciddog worktree:\n'
		printf '    %s\n' "${git_dir%/.git}"
		printf '  It is held to the SHA in aciddog'"'"'s .forge-rev, so a commit made in\n'
		printf '  here strands the whole pool off the pin and reddens `just check` for\n'
		printf '  every agent on the machine. Nothing else here carries a forge\n'
		printf '  revision, which is why the checkout itself has to stay put.\n'
		printf '\n'
		printf '  To change forge: commit in your OWN forge clone, push it, then from\n'
		printf '  aciddog `just forge-bump <sha>` (it refuses an unpublished commit)\n'
		printf '  and `just forge-sync`.\n'
		printf '\n'
		printf '  Refusing the ref update can leave a half-finished operation behind\n'
		printf '  (a cherry-pick, merge, am or rebase in progress). Back out with the\n'
		printf '  matching `git -C <above> <verb> --abort`, or `just forge-sync` to put\n'
		printf '  the checkout back on the pin.\n'
		printf '\n'
		printf '  This is a guardrail, not a lock. If you truly mean it:\n'
		printf '    git -C %s update-ref refs/forge-guard/manual-%s %s\n' "${git_dir%/.git}" "${new:0:12}" "$new"
		printf '  and own the fallout — every worktree on this machine builds against\n'
		printf '  what you leave behind.\n'
	} >&2
done

exit "$refused"
