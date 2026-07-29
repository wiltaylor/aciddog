#!/bin/sh
set -e

# A fresh named volume mounts empty over the home dir; seed it from the user
# skeleton so a new home always has a profile (.bashrc etc). Docker's own
# image→volume population doesn't happen on every runtime (podman/rootless/…),
# so don't rely on it.
if [ -z "$(ls -A /home/overseer 2>/dev/null)" ]; then
    cp -a /etc/skel/. /home/overseer/ 2>/dev/null || true
    chown -R overseer:overseer /home/overseer
    echo "entrypoint: seeded /home/overseer from /etc/skel"
fi

# Auth must never be *accidentally* open in the container (a TryCloudflare
# tunnel publishes :8080): forge-server treats a missing FORGE_JWT_SECRET as
# auth-disabled, so mint an ephemeral one when unset. Logins then don't survive
# a container restart — set FORGE_JWT_SECRET in compose to keep sessions.
# AUTH_DISABLE=1 opts into open mode explicitly (local use: skips the login
# screen), but only with the tunnel off — never publish an open UI.
auth_disable=0
case "$(printf '%s' "${AUTH_DISABLE:-}" | tr '[:upper:]' '[:lower:]')" in
    1|true|yes|on) auth_disable=1 ;;
esac
if [ "$auth_disable" = 1 ]; then
    # Mirror cloudflared-tunnel.sh: TUNNEL_MODE unset defaults to temp.
    tunnel_mode="$(printf '%s' "${TUNNEL_MODE:-temp}" | tr '[:upper:]' '[:lower:]')"
    if [ "$tunnel_mode" != "off" ]; then
        echo "entrypoint: refusing AUTH_DISABLE=1 with TUNNEL_MODE=$tunnel_mode — the tunnel would publish an unauthenticated UI. Set TUNNEL_MODE=off or drop AUTH_DISABLE." >&2
        exit 1
    fi
    unset FORGE_JWT_SECRET
    echo "entrypoint: AUTH_DISABLE=1 — auth is disabled, every route is open (localhost only)"
elif [ -z "${FORGE_JWT_SECRET:-}" ]; then
    FORGE_JWT_SECRET="$(head -c 32 /dev/urandom | base64)"
    export FORGE_JWT_SECRET
    echo "entrypoint: FORGE_JWT_SECRET not set — using an ephemeral secret (logins reset on restart)"
fi

# Give the overseer OS account the same password as the web login: take the
# first FORGE_AUTH_USERS entry, if its secret is a plaintext password (an
# argon2 hash can't be replayed into chpasswd — set the OS password yourself).
first_secret="$(printf '%s' "${FORGE_AUTH_USERS:-}" | cut -d, -f1 | cut -d: -f2-)"
case "$first_secret" in
    ''|\$argon2*) ;;
    *) echo "overseer:${first_secret}" | chpasswd ;;
esac

# web↔agent control channel + paste scratch dir (owned by overseer).
mkdir -p /home/overseer/.webui/pastes || true
mkdir -p /run/aciddog-remote || true
mkdir -p /home/overseer/.config/aciddog-remote-control \
    /home/overseer/.local/share/aciddog-remote-control \
    /home/overseer/.local/state/aciddog-remote-control || true
chown -R overseer:overseer /home/overseer/.webui || true
chown overseer:overseer /run/aciddog-remote || true
chown -R overseer:overseer /home/overseer/.config/aciddog-remote-control \
    /home/overseer/.local/share/aciddog-remote-control \
    /home/overseer/.local/state/aciddog-remote-control || true
# The mkdir -p above runs as root, so on a fresh home volume it creates the
# INTERMEDIATE dirs (~/.config, ~/.local, ~/.local/{share,state}) root-owned —
# then taskd/memoryd can't mkdir their own subdirs and npm/harness installers
# can't write the ~/.local prefix. Hand the intermediates to overseer
# (non-recursive: never touch what's inside on an existing volume).
chown overseer:overseer /home/overseer/.config /home/overseer/.local \
    /home/overseer/.local/share /home/overseer/.local/state || true

# Docker-outside-of-Docker: the bind-mounted host socket carries the host's
# docker gid, which usually won't match the image's `docker` group. Make overseer
# a member of whatever group owns the socket so its terminals can use docker.
if [ "$(printf '%s' "${DOCKER_MODE:-}" | tr '[:upper:]' '[:lower:]')" = "dood" ] \
   && [ -S /var/run/docker.sock ]; then
    sockgid="$(stat -c %g /var/run/docker.sock)"
    getent group "$sockgid" >/dev/null || groupadd -g "$sockgid" hostdocker
    usermod -aG "$(getent group "$sockgid" | cut -d: -f1)" overseer || true
fi

# X server socket dir.
mkdir -p /tmp/.X11-unix && chmod 1777 /tmp/.X11-unix || true

# supervisord's control socket lives here. supervisord binds the socket but
# never creates its parent directory, and without the socket `supervisorctl`
# has no server — which is the only channel the self-update flow has to
# restart bridge/taskd in place.
mkdir -p /run/supervisor || true

# Self-update shadow bin dir (volume-backed, so a hot-swapped binary set
# survives a container restart). `current` is a symlink to the installed set;
# putting it FIRST on PATH shadows the image's /usr/local/bin for every
# supervisord program, every agent session (they inherit the bridge's env) and
# every interactive shell — one export instead of six `environment=PATH=…`
# lines that would still miss agent sessions.
#
# Deliberately NOT ~/.local/bin: that is the npm/harness install prefix owned
# by `aciddog-pkg harness install`, and mixing the two makes "which binary set
# am I running" unanswerable.
selfupdate_bin=/home/overseer/.local/share/aciddog/bin
mkdir -p "$selfupdate_bin/sets" || true
chown -R overseer:overseer /home/overseer/.local/share/aciddog 2>/dev/null || true
PATH="$selfupdate_bin/current:$PATH"
export PATH

exec supervisord -n -c /etc/supervisor/aciddog-web.conf
