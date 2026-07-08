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

# Give the overseer OS account the same password as the web login (from
# compose), so you can su/login as overseer with the same credentials.
if [ -n "${HERDR_WEB_PASS:-}" ]; then
    echo "overseer:${HERDR_WEB_PASS}" | chpasswd
fi

# web↔agent control channel + paste scratch dir + websockify token file
# (owned by overseer). The token file maps ?token=N → per-workspace x11vnc.
mkdir -p /home/overseer/.webui/pastes || true
touch /home/overseer/.webui/vnc-tokens || true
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

# nginx runtime dirs (workers run as the nginx user; see nginx.conf).
mkdir -p /var/log/nginx /var/lib/nginx/tmp /run || true
chown -R nginx:nginx /var/log/nginx /var/lib/nginx 2>/dev/null || true

exec supervisord -n -c /etc/supervisor/terrarium.conf
