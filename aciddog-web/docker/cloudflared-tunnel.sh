#!/bin/sh
# Cloudflare tunnel launcher, driven by TUNNEL_MODE (set in docker-compose.yml).
# Runs as overseer under supervisord. temp runs a TryCloudflare quick tunnel
# (random public URL each start, no account); token runs a permanent named
# tunnel (connector token from the Cloudflare dashboard, persisted in the home
# volume so the env var can be removed after the first run); off/unknown exits
# cleanly (supervisord treats it as a completed one-shot — see the
# autorestart=unexpected + exitcodes=0 in supervisord.conf). The public URL is
# written to $HOME/.webui/cloudflared/url, which the bridge surfaces via
# /api/health for the UI's topbar link.
set -u

mode="$(printf '%s' "${TUNNEL_MODE:-temp}" | tr '[:upper:]' '[:lower:]')"
dir="$HOME/.webui/cloudflared"
mkdir -p "$dir"
rm -f "$dir/url"    # never leave a stale URL for the bridge to serve

wait_for_bridge() {
    until curl -sf http://localhost:8080/api/health >/dev/null 2>&1; do
        sleep 1
    done
}

case "$mode" in
    temp | quick)
        echo "cloudflared: starting temporary quick tunnel (TUNNEL_MODE=$mode)"
        wait_for_bridge
        # Pipe output so we can pick the random *.trycloudflare.com URL out of
        # the logs; every line is still echoed for `docker logs`. The while
        # loop ends only when cloudflared dies — exit 1 then, so supervisord
        # restarts it (a plain pipeline exit would read as a clean one-shot).
        cloudflared tunnel --no-autoupdate --url http://localhost:8080 2>&1 \
            | while IFS= read -r line; do
                echo "$line"
                if [ ! -s "$dir/url" ]; then
                    url=$(printf '%s' "$line" \
                        | grep -Eo 'https://[a-z0-9-]+\.trycloudflare\.com' | head -n1)
                    if [ -n "$url" ]; then
                        printf '%s\n' "$url" > "$dir/url"
                        echo "==> aciddog-web public URL: $url"
                    fi
                fi
              done
        echo "cloudflared: quick tunnel exited" >&2
        exit 1
        ;;
    token)
        token="${TUNNEL_TOKEN:-}"
        if [ -n "$token" ]; then
            # Persist so later runs work without the env var (home is a volume).
            umask 077
            printf '%s\n' "$token" > "$dir/token"
        elif [ -s "$dir/token" ]; then
            token="$(cat "$dir/token")"
            echo "cloudflared: using stored token from $dir/token"
        else
            echo "cloudflared: TUNNEL_MODE=token but no TUNNEL_TOKEN set and no stored token — not starting"
            exit 0
        fi
        # The tunnel's ingress (public hostname -> http://localhost:8080) is
        # configured on the Cloudflare dashboard side; TUNNEL_HOSTNAME is only
        # for showing the link in the UI.
        if [ -n "${TUNNEL_HOSTNAME:-}" ]; then
            printf 'https://%s\n' "$TUNNEL_HOSTNAME" > "$dir/url"
        fi
        echo "cloudflared: starting permanent tunnel (TUNNEL_MODE=token)"
        wait_for_bridge
        # --no-autoupdate is a `tunnel`-level flag: it must precede `run`.
        exec cloudflared tunnel --no-autoupdate run --token "$token"
        ;;
    off | "")
        echo "cloudflared: tunnel disabled (TUNNEL_MODE=off)"
        exit 0
        ;;
    *)
        echo "cloudflared: unknown TUNNEL_MODE='$mode' — not starting"
        exit 0
        ;;
esac
