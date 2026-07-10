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

# Auth must never be accidentally open in the container (a TryCloudflare tunnel
# publishes :8080): forge-server treats a missing FORGE_JWT_SECRET as
# auth-disabled, so mint an ephemeral one when unset. Logins then don't survive
# a container restart — set FORGE_JWT_SECRET in compose to keep sessions.
if [ -z "${FORGE_JWT_SECRET:-}" ]; then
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
chown -R overseer:overseer /home/overseer/.webui || true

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

exec supervisord -n -c /etc/supervisor/aciddog-web.conf
