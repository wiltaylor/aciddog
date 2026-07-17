#!/bin/sh
set -eu

name="${ACIDDOG_REMOTE_TEST_NAME:-compose-linux}"
url="${ACIDDOG_REMOTE_TEST_URL:-ws://aciddog-web:8791}"
socket="${ACIDDOG_REMOTE_SOCKET:-/run/aciddog-remote/daemon.sock}"

admin() {
    ACIDDOG_REMOTE_HOME_OVERRIDE=/admin-home \
        aciddog-remote-control admin "$@"
}

endpoint() {
    ACIDDOG_REMOTE_HOME_OVERRIDE=/state \
        aciddog-remote-control endpoint "$@"
}

attempt=0
until [ -S "$socket" ] && admin info >/dev/null 2>&1; do
    attempt=$((attempt + 1))
    if [ "$attempt" -ge 120 ]; then
        echo "remote test setup: daemon did not become ready" >&2
        exit 1
    fi
    sleep 1
done

endpoint_key="$(endpoint info | jq -r '.public_key')"
registered_key="$(admin machine.list | jq -r --arg name "$name" \
    '.machines[] | select(.name == $name) | .public_key' | head -n 1)"

if [ "$registered_key" != "$endpoint_key" ]; then
    code="$(admin pair.create "$(jq -cn --arg url "$url" '{url: $url}')" | jq -r '.code')"
    endpoint pair "$code" --name "$name"
fi

admin pair.approve "$(jq -cn --arg machine "$name" '{machine: $machine}')" >/dev/null
echo "remote test setup: '$name' is registered and approved"
