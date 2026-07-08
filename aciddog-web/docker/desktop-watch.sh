#!/bin/sh
# desktop-watch <N> — watch display :N for new managed windows; print a line
# each time the window count rises. The bridge reads this and opens the Desktop
# tab for the workspace so the app becomes visible.
set -u

N="${1:-}"
export DISPLAY=":$N"
prev=0
while :; do
    cur=$(wmctrl -l 2>/dev/null | wc -l)
    if [ "$cur" -gt "$prev" ]; then
        echo "window"
    fi
    prev=$cur
    sleep 1
done
