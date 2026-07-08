# syntax=docker/dockerfile:1

# ---- build the SPA ----
FROM node:22-bookworm-slim AS web
WORKDIR /app
COPY package.json package-lock.json ./
RUN npm ci
COPY tsconfig.json vite.config.ts index.html ./
COPY src ./src
RUN npm run build            # -> /app/dist

# ---- build the Rust bridge + preview proxy ----
FROM rust:1-bookworm AS bridge
WORKDIR /app/bridge
COPY bridge/ .
RUN cargo build --release --bin terrarium-bridge --bin previewproxy --bin webui

# ---- runtime ----
# Pinned by release (not :latest) so rebuilds are reproducible-ish. The
# `curl | sh` installers below (herdr, just, uv, starship, compose) are an
# accepted risk for this demo image: upstream endpoints are HTTPS but the
# scripts are unpinned/unchecksummed — pin versions if that matters to you.
FROM fedora:42 AS runtime
RUN dnf -y install \
      nginx xorg-x11-server-Xvfb x11vnc python3-websockify icewm xterm wmctrl \
      dejavu-sans-mono-fonts supervisor procps-ng ca-certificates \
      git gh ripgrep nodejs npm golang rust cargo fastfetch \
      gawk tar gzip xz findutils \
      moby-engine containerd runc fuse-overlayfs iptables-nft \
    && dnf clean all

# Docker Compose v2, from upstream (Fedora's docker-compose package is a broken
# switch shim). Install as the `docker compose` CLI plugin, plus a `docker-compose`
# shim so the hyphenated form works too.
RUN mkdir -p /usr/local/lib/docker/cli-plugins \
    && curl -fsSL "https://github.com/docker/compose/releases/latest/download/docker-compose-linux-$(uname -m)" \
         -o /usr/local/lib/docker/cli-plugins/docker-compose \
    && chmod +x /usr/local/lib/docker/cli-plugins/docker-compose \
    && printf '#!/bin/sh\nexec docker compose "$@"\n' > /usr/local/bin/docker-compose \
    && chmod +x /usr/local/bin/docker-compose \
    && docker compose version

# herdr (statically linked); install.sh honours HERDR_INSTALL_DIR.
RUN curl -fsSL https://herdr.dev/install.sh | HERDR_INSTALL_DIR=/usr/local/bin sh \
    && herdr --version

# just + uv, installed globally.
RUN curl --proto '=https' --tlsv1.2 -sSf https://just.systems/install.sh \
      | bash -s -- --to /usr/local/bin \
    && just --version
RUN curl -LsSf https://astral.sh/uv/install.sh \
      | env UV_INSTALL_DIR=/usr/local/bin INSTALLER_NO_MODIFY_PATH=1 sh \
    && uv --version

# cloudflared (Cloudflare tunnel connector; release assets use amd64/arm64).
RUN case "$(uname -m)" in aarch64) a=arm64 ;; *) a=amd64 ;; esac \
    && curl -fsSL "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-linux-$a" \
         -o /usr/local/bin/cloudflared \
    && chmod +x /usr/local/bin/cloudflared \
    && cloudflared --version

# starship prompt (binary + enable it for every interactive bash).
RUN curl -sS https://starship.rs/install.sh | sh -s -- -y -b /usr/local/bin \
    && starship --version
RUN printf '\n# starship prompt\nif command -v starship >/dev/null 2>&1; then eval "$(starship init bash)"; fi\n' \
      >> /etc/bashrc

# Show a system-info banner when an interactive terminal starts. Kept narrow —
# small logo stacked ON TOP of the info, not beside it: herdr panes are resized
# to the browser viewport AFTER the first shell has started, and herdr truncates
# already-printed lines when shrinking — so every banner line must stay narrower
# than any realistic pane (~45 cols).
RUN printf '\n# fastfetch banner on interactive shell start (kept narrow: see Dockerfile)\nif command -v fastfetch >/dev/null 2>&1; then fastfetch --logo fedora_small --logo-position top --structure title:separator:os:kernel:uptime:packages:memory:disk; fi\n' \
      >> /etc/bashrc

RUN useradd -m -s /bin/bash overseer

# Docker group + membership: with dockerd running inside (dind/sysbox) the socket
# is root:docker 0660, so overseer's terminals get docker without sudo. The dood
# case (host socket gid differs) is fixed up at runtime in entrypoint.sh.
RUN groupadd -f docker && usermod -aG docker overseer

# herdr picks the pane shell from $SHELL; without it, it falls back to /bin/sh
# (bash in POSIX mode), which ignores ~/.bashrc. Make bash the default.
ENV SHELL=/bin/bash

# artifacts
COPY --from=web /app/dist /var/www/terrarium
COPY --from=bridge /app/bridge/target/release/terrarium-bridge /usr/local/bin/
COPY --from=bridge /app/bridge/target/release/previewproxy /usr/local/bin/
COPY --from=bridge /app/bridge/target/release/webui /usr/local/bin/

# Make `webui open` the default browser: anything that shells out to xdg-open /
# $BROWSER / www-browser to open a URL lands in a web tab. /usr/local/bin is
# ahead of /usr/bin, so these shims shadow any real xdg-open.
RUN for n in xdg-open www-browser x-www-browser sensible-browser; do \
      printf '#!/bin/sh\nexec webui open "$@"\n' > "/usr/local/bin/$n"; \
      chmod +x "/usr/local/bin/$n"; \
    done
ENV BROWSER=/usr/local/bin/xdg-open

# configs + scripts
COPY docker/nginx.conf /etc/nginx/nginx.conf
COPY docker/supervisord.conf /etc/supervisor/terrarium.conf
COPY docker/entrypoint.sh /usr/local/bin/entrypoint.sh
COPY docker/seed-herdr.sh /usr/local/bin/seed-herdr.sh
COPY docker/install-harnesses.sh /usr/local/bin/install-harnesses.sh
COPY docker/docker-daemon.sh /usr/local/bin/docker-daemon
COPY docker/desktop-up.sh /usr/local/bin/desktop-up
COPY docker/desktop-watch.sh /usr/local/bin/desktop-watch
COPY docker/cloudflared-tunnel.sh /usr/local/bin/cloudflared-tunnel
# IceWM system-wide config: dark theme + minimal taskbar (users' $HOME is a
# persistent volume, so config must live outside it).
COPY docker/icewm/ /etc/icewm/

RUN chmod +x /usr/local/bin/entrypoint.sh /usr/local/bin/seed-herdr.sh \
      /usr/local/bin/install-harnesses.sh /usr/local/bin/docker-daemon \
      /usr/local/bin/desktop-up /usr/local/bin/desktop-watch \
      /usr/local/bin/cloudflared-tunnel \
    && chown -R overseer:overseer /home/overseer

# In a herdr pane, point the shell at its workspace's isolated X display (and
# spawn it) so GUI apps launched from that workspace's terminal land there.
RUN printf '\n# per-workspace isolated desktop\nif [ -n "$HERDR_WORKSPACE_ID" ] && command -v webui >/dev/null 2>&1; then\n  __d="$(webui display 2>/dev/null)"; [ -n "$__d" ] && export DISPLAY="$__d"\nfi\n' \
      >> /etc/bashrc

EXPOSE 8080
# Docker's built-in init (compose `init: true`) reaps zombies (replaces tini).
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]
