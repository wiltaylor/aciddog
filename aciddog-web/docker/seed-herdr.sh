#!/bin/sh
# Ensure a single workspace exists on first run, so the web UI starts with one
# terminal. Guarded by a marker in the (persistent) home, so on later starts the
# user's restored session is left untouched.
set -u

sock="$HOME/.config/herdr/herdr.sock"
i=0
while [ ! -S "$sock" ] && [ "$i" -lt 120 ]; do
    sleep 0.5
    i=$((i + 1))
done
[ -S "$sock" ] || { echo "seed: herdr socket never appeared"; exit 0; }

marker="$HOME/.config/herdr/.seeded"
[ -f "$marker" ] && exit 0

herdr workspace create --cwd "$HOME" || true

touch "$marker" || true
echo "seed: initial workspace created"
