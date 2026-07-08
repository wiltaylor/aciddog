#!/bin/sh
# desktop-up <N> — ensure an isolated X desktop on display :N (idempotent).
# Starts Xvfb :N + openbox + x11vnc on port 5900+N. Called by the bridge when a
# workspace's desktop is first needed. Processes are left running (reaped by the
# container init if orphaned).
set -u

N="${1:-}"
case "$N" in
    '' | *[!0-9]*) echo "usage: desktop-up <display-number>" >&2; exit 2 ;;
esac

disp=":$N"
vncport=$((5900 + N))
export HOME=/home/overseer

# Already up?
if [ -S "/tmp/.X11-unix/X$N" ]; then
    exit 0
fi

Xvfb "$disp" -screen 0 1600x900x24 -nolisten tcp -noreset >/dev/null 2>&1 &
i=0
while [ ! -S "/tmp/.X11-unix/X$N" ] && [ "$i" -lt 50 ]; do
    sleep 0.1
    i=$((i + 1))
done
[ -S "/tmp/.X11-unix/X$N" ] || { echo "desktop-up: Xvfb :$N did not start" >&2; exit 1; }

DISPLAY="$disp" openbox >/dev/null 2>&1 &
DISPLAY="$disp" xsetroot -solid "#0B0D10" >/dev/null 2>&1 || true
x11vnc -display "$disp" -forever -shared -nopw -rfbport "$vncport" -quiet -bg \
    -noxdamage >/dev/null 2>&1

echo "desktop :$N up (vnc $vncport)"
