#!/bin/sh
set -eu

# Named volumes are commonly created as root. Prepare the endpoint state while
# privileged, then ensure the remote process itself never runs as root.
mkdir -p /state
chown remote:remote /state
exec runuser -u remote -- "$@"
