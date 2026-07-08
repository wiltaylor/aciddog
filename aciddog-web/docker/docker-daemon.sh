#!/bin/sh
# Docker daemon launcher, driven by DOCKER_MODE (set in docker-compose.yml). Runs
# as root under supervisord. In dind/sysbox it execs dockerd; in dood/off it
# exits cleanly (supervisord treats it as a completed one-shot — see the
# autorestart=unexpected + exitcodes=0 in supervisord.conf). Compose-level bits
# (privileged / runtime: sysbox-runc / the docker.sock mount) can't be toggled
# from here — match the stanza in docker-compose.yml to DOCKER_MODE.
set -u

mode="$(printf '%s' "${DOCKER_MODE:-off}" | tr '[:upper:]' '[:lower:]')"
case "$mode" in
    dind | sysbox)
        echo "dockerd: starting (DOCKER_MODE=$mode)"
        # /var/lib/docker is a real named volume (docker-data), so overlay2 works
        # under privileged DinD; fuse-overlayfs is installed as a fallback.
        exec dockerd --host=unix:///var/run/docker.sock
        ;;
    dood)
        echo "dockerd: DOCKER_MODE=dood — using the host's docker socket, no daemon"
        exit 0
        ;;
    off | "")
        echo "dockerd: docker disabled (DOCKER_MODE=off)"
        exit 0
        ;;
    *)
        echo "dockerd: unknown DOCKER_MODE='$mode' — not starting"
        exit 0
        ;;
esac
