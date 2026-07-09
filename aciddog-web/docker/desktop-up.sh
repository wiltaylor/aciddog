#!/bin/sh
# desktop-up <N> — ensure an isolated X desktop on display :N is fully up
# (TigerVNC Xvnc serving VNC on port 5900+N, with icewm on top). Idempotent AND
# self-healing: it checks that each component's actual PROCESS is running — not
# merely that a socket file exists — so a desktop whose server died (leaving a
# stale /tmp/.X11-unix socket behind, e.g. after a container/stack restart) is
# restarted rather than falsely reported as up. Called by the bridge when a
# workspace's desktop is first needed.
#
# Xvnc is both the X server and the VNC server in one process, and it accepts
# the client's SetDesktopSize (RandR resize) — noVNC's resizeSession uses that
# to keep the X session sized to its pane, like PTYs track their pane size.
set -u

N="${1:-}"
case "$N" in
    '' | *[!0-9]*) echo "usage: desktop-up <display-number>" >&2; exit 2 ;;
esac

disp=":$N"
vncport=$((5900 + N))
export HOME=/home/overseer

# Xvnc: (re)start if no server process is actually running for this display.
# A leftover socket/lock from a dead server would otherwise block a fresh start.
# The -geometry is only the pre-connect default; connected viewers resize it.
if ! pgrep -f "Xvnc $disp " >/dev/null 2>&1; then
    rm -f "/tmp/.X11-unix/X$N" "/tmp/.X$N-lock"
    Xvnc "$disp" -geometry 1600x900 -depth 24 -rfbport "$vncport" \
        -SecurityTypes None -AlwaysShared -AcceptSetDesktopSize \
        -localhost -desktop "terrarium:$N" >/dev/null 2>&1 &
    i=0
    while [ ! -S "/tmp/.X11-unix/X$N" ] && [ "$i" -lt 50 ]; do
        sleep 0.1
        i=$((i + 1))
    done
    [ -S "/tmp/.X11-unix/X$N" ] || { echo "desktop-up: Xvnc :$N did not start" >&2; exit 1; }
fi

# Window manager: start icewm (taskbar included; themed via /etc/icewm) if
# nothing is managing this display yet.
if ! DISPLAY="$disp" wmctrl -m >/dev/null 2>&1; then
    DISPLAY="$disp" icewm >/dev/null 2>&1 &
    DISPLAY="$disp" xsetroot -solid "#0B0D10" >/dev/null 2>&1 || true
fi

echo "desktop :$N up (vnc $vncport)"
