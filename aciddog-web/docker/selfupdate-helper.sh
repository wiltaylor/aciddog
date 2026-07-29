#!/bin/sh
# Detached restart + health-deadline + rollback helper for the Phase 1 binary
# hot-swap.
#
# The bridge cannot do this itself: `supervisorctl restart bridge` kills the
# process serving the HTTP request. So the bridge stages the new binary set,
# flips the `current` symlink, persists a handoff record and execs this script
# detached; the script restarts taskd + bridge, waits for the NEW bridge to
# answer /api/health, and — if it never does — flips `current` back to
# `previous` and restarts again. autorestart=true means a bad bridge binary
# would otherwise crash-loop with no UI left to fix it from.
#
# This script is deliberately shipped by the IMAGE and never hot-swapped: it is
# the one component that must survive a bad update.
#
# Usage: aciddog-selfupdate-helper <run-id>
# Env (all set by the bridge):
#   ACIDDOG_UPDATE_DIR             run records + the handoff/result files
#   ACIDDOG_UPDATE_BIN_DIR         shadow bin dir holding current/previous
#   ACIDDOG_UPDATE_HEALTH_URL      health endpoint of the restarted bridge
#   ACIDDOG_UPDATE_DEADLINE_SECS   how long the new bridge has to answer
#   ACIDDOG_UPDATE_PROGRAMS        supervisord programs to restart, in order
set -u

run_id="${1:-}"
if [ -z "$run_id" ]; then
    echo "usage: $0 <run-id>" >&2
    exit 2
fi

update_dir="${ACIDDOG_UPDATE_DIR:-$HOME/.local/share/aciddog-web/updates}"
bin_dir="${ACIDDOG_UPDATE_BIN_DIR:-$HOME/.local/share/aciddog/bin}"
health_url="${ACIDDOG_UPDATE_HEALTH_URL:-http://127.0.0.1:8080/api/health}"
deadline_secs="${ACIDDOG_UPDATE_DEADLINE_SECS:-180}"
programs="${ACIDDOG_UPDATE_PROGRAMS:-taskd bridge}"

log_file="$update_dir/helper-$run_id.log"
result_file="$update_dir/result-$run_id.json"

mkdir -p "$update_dir" 2>/dev/null || true

log() {
    echo "[selfupdate-helper] $*" >>"$log_file" 2>/dev/null
    echo "[selfupdate-helper] $*"
}

# Single-line JSON — the bridge reads this file on its next boot (or from the
# watcher task if it survived) and finalizes the run from it.
write_result() {
    outcome="$1"
    detail="$2"
    escaped=$(printf '%s' "$detail" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g' | tr '\n' ' ')
    printf '{"run":"%s","outcome":"%s","detail":"%s","at":%s}\n' \
        "$run_id" "$outcome" "$escaped" "$(date +%s)" >"$result_file.tmp"
    mv "$result_file.tmp" "$result_file"
}

restart_programs() {
    for program in $programs; do
        log "restarting $program"
        if ! supervisorctl restart "$program" >>"$log_file" 2>&1; then
            log "supervisorctl restart $program failed"
            return 1
        fi
    done
    return 0
}

# Poll until the bridge answers or the deadline elapses. A *reachable* bridge
# is the whole test: it proves the new binary starts, binds and serves.
wait_healthy() {
    limit="$1"
    elapsed=0
    while [ "$elapsed" -lt "$limit" ]; do
        if curl -fsS --max-time 5 "$health_url" >/dev/null 2>&1; then
            return 0
        fi
        sleep 2
        elapsed=$((elapsed + 2))
    done
    return 1
}

# Give the bridge a moment to flush its 202 response before we kill it.
sleep 1

log "run $run_id: restarting [$programs]"
if ! restart_programs; then
    write_result "error" "supervisorctl restart failed — see $log_file"
    exit 1
fi

if wait_healthy "$deadline_secs"; then
    log "bridge healthy within ${deadline_secs}s"
    write_result "ok" ""
    exit 0
fi

log "bridge did not answer $health_url within ${deadline_secs}s — rolling back"

previous="$bin_dir/previous"
if [ ! -L "$previous" ]; then
    log "no previous binary set to roll back to"
    write_result "error" "bridge did not become healthy within ${deadline_secs}s and there is no previous binary set to roll back to"
    exit 1
fi

target=$(readlink "$previous")
ln -sfn "$target" "$bin_dir/current.tmp" && mv -T "$bin_dir/current.tmp" "$bin_dir/current"
log "current -> $target (rolled back)"

if ! restart_programs; then
    write_result "error" "rollback flip succeeded but supervisorctl restart failed — see $log_file"
    exit 1
fi

if wait_healthy "$deadline_secs"; then
    write_result "rolled_back" "the new binaries never answered $health_url within ${deadline_secs}s; the previous set is running again"
    exit 0
fi

write_result "error" "neither the new nor the previous binaries answered $health_url — the container needs a restart"
exit 1
