#!/bin/sh
# Seed a few demo workspaces once the herdr server socket is up, so the web UI
# and the TUI aren't empty on first load. Idempotent-ish: safe to skip on error.
set -u

sock="$HOME/.config/herdr/herdr.sock"
i=0
while [ ! -S "$sock" ] && [ "$i" -lt 120 ]; do
    sleep 0.5
    i=$((i + 1))
done
[ -S "$sock" ] || { echo "seed: herdr socket never appeared"; exit 0; }

# Only seed once.
marker="$HOME/.config/herdr/.demo-seeded"
[ -f "$marker" ] && exit 0

herdr workspace create --label demo  --cwd "$HOME"       --no-focus || true
herdr workspace create --label build --cwd /var/www      --no-focus || true
herdr workspace create --label logs  --cwd /var/log      --no-focus || true

touch "$marker" || true
echo "seed: demo workspaces created"
