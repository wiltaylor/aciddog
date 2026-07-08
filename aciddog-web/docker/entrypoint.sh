#!/bin/sh
set -e

# X server socket dir.
mkdir -p /tmp/.X11-unix && chmod 1777 /tmp/.X11-unix || true

# nginx runtime dirs.
mkdir -p /var/log/nginx /var/lib/nginx/body || true

exec /usr/bin/supervisord -n -c /etc/supervisor/supervisord.conf
