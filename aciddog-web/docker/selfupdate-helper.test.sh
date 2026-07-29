#!/usr/bin/env bash
# Tests for docker/selfupdate-helper.sh — the detached process that restarts
# the bridge after a binary hot-swap and puts the previous binaries back when
# the new ones do not come up.
#
# It is worth testing precisely because it is the one component nothing else
# can rescue: it runs while the bridge is down, `autorestart=true` turns a bad
# bridge binary into a crash-loop, and the UI that would let a human intervene
# is inside the process that is broken. A silent regression here means a failed
# update leaves the instance dead.
#
# No container, no supervisord, no bridge: `supervisorctl` and `curl` are
# replaced with stubs on PATH, so the script's real control flow runs against a
# scripted world.
set -uo pipefail

script_dir=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)
subject=$script_dir/selfupdate-helper.sh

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

expect_eq() {
	[ "$1" = "$2" ] || fail "$3: expected '$2', got '$1'"
}

# A fresh world per case: a stub bin dir on PATH, a shadow bin dir with two
# binary sets, and an update dir for the handoff/result files.
setup_case() {
	case_dir=$tmp_root/$1
	rm -rf "$case_dir"
	stub_bin=$case_dir/stubbin
	update_dir=$case_dir/updates
	bin_dir=$case_dir/bin
	mkdir -p "$stub_bin" "$update_dir" "$bin_dir/sets/old" "$bin_dir/sets/new"
	ln -sfn "$bin_dir/sets/new" "$bin_dir/current"
	ln -sfn "$bin_dir/sets/old" "$bin_dir/previous"

	# Records every restart so a case can assert the rollback restarted too.
	cat >"$stub_bin/supervisorctl" <<-EOF
		#!/bin/sh
		echo "\$@" >> "$case_dir/restarts"
		exit \${SUPERVISORCTL_EXIT:-0}
	EOF

	# The bridge answers iff the binary set named in `healthy-set` is the one
	# `current` points at. Modelling health as a property of the live symlink
	# rather than as a queue of scripted replies keeps the cases independent of
	# how many times the helper happens to poll.
	cat >"$stub_bin/curl" <<-EOF
		#!/bin/sh
		[ "\$(readlink "$bin_dir/current")" = "\$(cat "$case_dir/healthy-set")" ] || exit 7
	EOF
	chmod +x "$stub_bin/supervisorctl" "$stub_bin/curl"
	: >"$case_dir/restarts"
	: >"$case_dir/healthy-set"
}

# Which binary set, if any, produces a bridge that answers /api/health.
healthy_set() {
	printf '%s\n' "$1" >"$case_dir/healthy-set"
}

run_helper() {
	last_output=$(
		PATH="$stub_bin:$PATH" \
			ACIDDOG_UPDATE_DIR="$update_dir" \
			ACIDDOG_UPDATE_BIN_DIR="$bin_dir" \
			ACIDDOG_UPDATE_HEALTH_URL="http://127.0.0.1:65535/api/health" \
			ACIDDOG_UPDATE_DEADLINE_SECS="${DEADLINE:-2}" \
			ACIDDOG_UPDATE_PROGRAMS="taskd bridge" \
			"$subject" "$@" 2>&1
	)
	last_status=$?
}

outcome() {
	sed -n 's/.*"outcome":"\([^"]*\)".*/\1/p' "$update_dir/result-$1.json" 2>/dev/null
}

current_target() {
	readlink "$bin_dir/current"
}

# --- the happy path -------------------------------------------------------

start 'a bridge that answers is kept, and the run is reported ok'
setup_case healthy
healthy_set "$bin_dir/sets/new"
run_helper up-1
expect_eq "$last_status" 0 'exit status'
expect_eq "$(outcome up-1)" ok 'outcome'
expect_eq "$(current_target)" "$bin_dir/sets/new" 'current stays on the new set'
expect_eq "$(wc -l <"$case_dir/restarts")" 2 'restarted taskd and bridge once each'

# --- the case the helper exists for ---------------------------------------

start 'a bridge that never answers is rolled back to the previous set'
setup_case unhealthy
# The new set is broken; only the previous one serves.
healthy_set "$bin_dir/sets/old"
run_helper up-2
expect_eq "$last_status" 0 'exit status'
expect_eq "$(outcome up-2)" rolled_back 'outcome'
expect_eq "$(current_target)" "$bin_dir/sets/old" 'current flipped back to the previous set'
# Two restarts for the update, two more after the flip: a rollback that does
# not restart leaves the broken binaries running.
expect_eq "$(wc -l <"$case_dir/restarts")" 4 'restarted again after the flip'

start 'a first update has nothing to roll back to, and says so'
setup_case no-previous
rm "$bin_dir/previous"
healthy_set "$bin_dir/sets/old"
run_helper up-3
expect_eq "$last_status" 1 'exit status'
expect_eq "$(outcome up-3)" error 'outcome'
case $(cat "$update_dir/result-up-3.json") in
*"no previous binary set"*) ;;
*) fail 'the result should say there is nothing to roll back to' ;;
esac

start 'neither set answering is reported as needing a container restart'
setup_case both-dead
healthy_set "(nothing serves)"
run_helper up-4
expect_eq "$last_status" 1 'exit status'
expect_eq "$(outcome up-4)" error 'outcome'
expect_eq "$(current_target)" "$bin_dir/sets/old" 'still flipped back'

# --- failures in the control channel itself -------------------------------

start 'a failing supervisorctl is reported rather than silently waited out'
setup_case supervisor-down
healthy_set "$bin_dir/sets/new"
last_output=$(
	PATH="$stub_bin:$PATH" SUPERVISORCTL_EXIT=1 \
		ACIDDOG_UPDATE_DIR="$update_dir" \
		ACIDDOG_UPDATE_BIN_DIR="$bin_dir" \
		ACIDDOG_UPDATE_HEALTH_URL="http://127.0.0.1:65535/api/health" \
		ACIDDOG_UPDATE_DEADLINE_SECS=2 \
		"$subject" up-5 2>&1
)
expect_eq "$?" 1 'exit status'
expect_eq "$(outcome up-5)" error 'outcome'

start 'no run id is a usage error, not a restart'
setup_case no-args
run_helper
expect_eq "$last_status" 2 'exit status'
expect_eq "$(wc -l <"$case_dir/restarts")" 0 'nothing was restarted'

# --- result ---------------------------------------------------------------

if [ "$failures" -eq 0 ]; then
	printf '\nselfupdate-helper: all cases passed\n'
	exit 0
fi
printf '\nselfupdate-helper: %d case(s) failed\n' "$failures" >&2
exit 1
