# syntax=docker/dockerfile:1

# The bridge is a forge-server app; the forge framework lives in a SIBLING
# repo, wired in as a BuildKit named context (see docker-compose.yml
# `additional_contexts: forge: ../../forge`). Build stages replicate the
# on-disk layout — /work/aciddog + /work/forge — so the repo's relative
# path deps (Cargo `../../../forge`, pnpm `link:../../forge`) resolve as-is.

# ---- forge frontend packages ----
# The forge context ships no dist/ (its .dockerignore), so build the packages
# the SPA links against once, here.
FROM node:22-bookworm-slim AS forgepkgs
RUN corepack enable
COPY --from=forge . /work/forge
WORKDIR /work/forge
RUN pnpm install --filter "./packages/**" \
    && pnpm --filter "./packages/**" run build

# ---- build the SPA ----
# Build context is the aciddog repo root, so frontend sources are under
# aciddog-web/. The @forge/* deps are pnpm link:s into /work/forge.
FROM node:22-bookworm-slim AS web
RUN corepack enable
COPY --from=forgepkgs /work/forge /work/forge
WORKDIR /work/aciddog/aciddog-web
COPY aciddog-web/package.json aciddog-web/pnpm-lock.yaml ./
RUN pnpm install
COPY aciddog-web/tsconfig.json aciddog-web/vite.config.ts aciddog-web/index.html ./
COPY aciddog-web/src ./src
RUN pnpm build               # -> dist/ (embedded into the bridge below)

# ---- build the Rust bridge (forge-server app) ----
# The bridge is a Cargo workspace member, so it can't build standalone: copy the
# workspace root + members and build scoped to the bridge (`-p aciddog-bridge`).
# The release build embeds the SPA (rust-embed reads ../dist) — one binary
# serves the UI, the API, the event socket, terminals, VNC and /preview.
# FastEmbed's prebuilt ONNX Runtime uses glibc's C23 strto* symbols. Trixie's
# glibc provides them; Bookworm's does not, causing aciddog-memory to fail at
# the final link step. The Fedora runtime is newer still and remains compatible.
FROM rust:1-trixie AS bridge
# cargo-zigbuild (pinned; the PyPI wheel bundles the zig toolchain) cross-builds
# the static musl endpoint binaries for both x86_64 and aarch64 below.
RUN apt-get update && apt-get install -y --no-install-recommends python3-pip \
    && rm -rf /var/lib/apt/lists/* \
    && pip3 install --break-system-packages cargo-zigbuild==0.23.0 \
    && rustup target add x86_64-unknown-linux-musl aarch64-unknown-linux-musl \
         x86_64-pc-windows-gnu
COPY --from=forge . /work/forge
WORKDIR /work/aciddog
COPY Cargo.toml Cargo.lock ./
COPY aciddog-run/ ./aciddog-run/
COPY aciddog-common/ ./aciddog-common/
COPY aciddog-merge/ ./aciddog-merge/
COPY aciddog-pkg/ ./aciddog-pkg/
COPY aciddog-subman/ ./aciddog-subman/
COPY aciddog-task/ ./aciddog-task/
COPY aciddog-memory/ ./aciddog-memory/
COPY aciddog-remote-control/ ./aciddog-remote-control/
COPY aciddog-cli/ ./aciddog-cli/
COPY aciddog-web/bridge/ ./aciddog-web/bridge/
COPY --from=web /work/aciddog/aciddog-web/dist ./aciddog-web/dist
# aciddog-run (agent PTY runner), aciddog-pkg (package/harness manager),
# aciddog-subman (subscription manager) and aciddog-task (task manager daemon
# behind the Tasks section) ship in the image too: the bridge spawns/proxies
# them for agent panes and the Settings/Tasks UI. aciddog (the umbrella CLI)
# ships so in-container agents can drive the bridge.
# `--bin aciddog-run` keeps the fake test harnesses out.
RUN cargo build --release -p aciddog-bridge --bin aciddog-bridge --bin webui \
    && cargo build --release -p aciddog-run --bin aciddog-run \
    && cargo build --release -p aciddog-pkg --bin aciddog-pkg \
    && cargo build --release -p aciddog-subman --bin aciddog-subman \
    && cargo build --release -p aciddog-task --bin aciddog-task \
    && cargo build --release -p aciddog-memory --bin aciddog-memory \
    && cargo build --release -p aciddog-remote-control --bin aciddog-remote-control \
    && cargo build --release -p aciddog-cli --bin aciddog
# Static musl endpoint binaries for both arches, served by the bridge's
# pairing-code-gated download route (cross artifacts land in
# target/<triple>/release/ — no clash with the native build above).
RUN cargo zigbuild --release -p aciddog-remote-control --bin aciddog-remote-control \
      --target x86_64-unknown-linux-musl --target aarch64-unknown-linux-musl
# Windows endpoint exe (same pairing-code-gated route, arch `windows-x86_64`)
# so a Windows host next to a deployed container can onboard itself.
RUN cargo zigbuild --release -p aciddog-remote-control --bin aciddog-remote-control \
      --target x86_64-pc-windows-gnu

# ---- playwright-cli skill (vendored from Microsoft's upstream) ----
# Pulled fresh at image build so the read-only builtin package repo always
# ships the latest skill. The ADD of the GitHub HEAD ref busts the layer
# cache whenever upstream moves; the `test -f` fails the build loudly if the
# upstream layout ever changes (never ship an empty package).
FROM fedora:42 AS pwskill
RUN dnf -y install git-core && dnf clean all
ADD https://api.github.com/repos/microsoft/playwright-cli/commits/main /work/upstream-head.json
RUN git clone --depth 1 https://github.com/microsoft/playwright-cli.git /work/playwright-cli \
    && git -C /work/playwright-cli rev-parse --short HEAD > /work/skill-rev \
    && test -f /work/playwright-cli/skills/playwright-cli/SKILL.md

# ---- runtime ----
# Pinned by release (not :latest) so rebuilds are reproducible-ish. The
# `curl | sh` installers below (just, uv, starship, compose) are an
# accepted risk for this demo image: upstream endpoints are HTTPS but the
# scripts are unpinned/unchecksummed — pin versions if that matters to you.
# No nginx and no websockify: the bridge serves everything on :8080 itself,
# and forge's VNC widget talks straight to the per-workspace Xvnc.
FROM fedora:42 AS runtime
RUN dnf -y install \
      tigervnc-server-minimal icewm xterm wmctrl xsetroot \
      dejavu-sans-mono-fonts supervisor procps-ng ca-certificates \
      git gh ripgrep sqlite nodejs npm golang rust cargo fastfetch openssh-clients sudo \
      gawk tar gzip xz findutils unzip \
      moby-engine containerd runc fuse-overlayfs iptables-nft \
    && dnf clean all

# Shared libraries for playwright's downloaded Chromium + Firefox builds
# (headless and headed under the per-workspace Xvnc desktops). WebKit is
# deliberately not covered. Curated for Fedora 42; fonts so pages render
# text. If a future browser bump needs another lib, `ldd
# ~/.cache/ms-playwright/chromium-*/chrome-linux/chrome | grep "not found"`
# names it.
RUN dnf -y install \
      nss nss-util nspr atk at-spi2-atk at-spi2-core cups-libs \
      libdrm mesa-libgbm mesa-libEGL mesa-libGL libxkbcommon \
      libX11 libX11-xcb libxcb libXext libXcomposite libXdamage \
      libXfixes libXrandr libXtst libXcursor libXi libXrender \
      libXScrnSaver libXt alsa-lib pango cairo cairo-gobject \
      gtk3 gdk-pixbuf2 dbus-libs expat glib2 \
      liberation-fonts google-noto-emoji-fonts \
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

# just + uv, installed globally.
RUN curl --proto '=https' --tlsv1.2 -sSf https://just.systems/install.sh \
      | bash -s -- --to /usr/local/bin \
    && just --version
RUN curl -LsSf https://astral.sh/uv/install.sh \
      | env UV_INSTALL_DIR=/usr/local/bin INSTALLER_NO_MODIFY_PATH=1 sh \
    && uv --version

# bun (JS runtime + package manager). BUN_INSTALL=/usr/local lands the
# binary (+ bunx symlink) in /usr/local/bin; needs unzip from dnf above.
RUN curl -fsSL https://bun.sh/install \
      | env BUN_INSTALL=/usr/local bash \
    && bun --version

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
# small logo stacked ON TOP of the info, not beside it: a pane's PTY is resized
# to its grid cell AFTER the first shell output, and xterm reflow of a wide
# banner across a shrink looks bad — so every banner line stays narrower than
# any realistic pane (~45 cols).
RUN printf '\n# fastfetch banner on interactive shell start (kept narrow: see Dockerfile)\nif command -v fastfetch >/dev/null 2>&1; then fastfetch --logo fedora_small --logo-position top --structure title:separator:os:kernel:uptime:packages:memory:disk; fi\n' \
      >> /etc/bashrc

RUN useradd -m -s /bin/bash overseer
RUN mkdir -p /home/overseer/workspaces

# Docker group + membership: with dockerd running inside (dind/sysbox) the socket
# is root:docker 0660, so overseer's terminals get docker without sudo. The dood
# case (host socket gid differs) is fixed up at runtime in entrypoint.sh.
RUN groupadd -f docker && usermod -aG docker overseer

# The bridge picks the pane shell from $SHELL; without it, it falls back to
# /bin/bash anyway, but be explicit so ~/.bashrc (banner, PATH) always runs.
ENV SHELL=/bin/bash

# artifacts (the SPA is embedded inside aciddog-bridge)
COPY --from=bridge /work/aciddog/target/release/aciddog-bridge /usr/local/bin/
COPY --from=bridge /work/aciddog/target/release/webui /usr/local/bin/
COPY --from=bridge /work/aciddog/target/release/aciddog-run /usr/local/bin/
COPY --from=bridge /work/aciddog/target/release/aciddog-pkg /usr/local/bin/
COPY --from=bridge /work/aciddog/target/release/aciddog-subman /usr/local/bin/
COPY --from=bridge /work/aciddog/target/release/aciddog-task /usr/local/bin/
COPY --from=bridge /work/aciddog/target/release/aciddog-memory /usr/local/bin/
COPY --from=bridge /work/aciddog/target/release/aciddog-remote-control /usr/local/bin/
COPY --from=bridge /work/aciddog/target/release/aciddog /usr/local/bin/

# Per-arch static endpoint binaries for onboarding remote machines, served by
# GET /api/remote-control/endpoint-binary/{arch} (HERDR_WEB_ENDPOINT_BIN_DIR).
COPY --from=bridge /work/aciddog/target/x86_64-unknown-linux-musl/release/aciddog-remote-control \
      /usr/local/share/aciddog/endpoint/x86_64/aciddog-remote-control
COPY --from=bridge /work/aciddog/target/aarch64-unknown-linux-musl/release/aciddog-remote-control \
      /usr/local/share/aciddog/endpoint/aarch64/aciddog-remote-control
COPY --from=bridge /work/aciddog/target/x86_64-pc-windows-gnu/release/aciddog-remote-control.exe \
      /usr/local/share/aciddog/endpoint/windows-x86_64/aciddog-remote-control.exe

# Built-in package repository: the aciddog control skill packaged for
# aciddog-pkg. Assembled here (manifest skeleton + the skill source) and
# committed, because `aciddog-pkg repo add` clones — it needs a real git repo
# with a HEAD. No version tag on purpose: resolution floats to HEAD, so only
# package.wcl's version needs bumping. Stays root-owned so overseer can never
# modify it (registered read-only by install-builtin-repo.sh); the
# safe.directory entry lets overseer's git clone/fetch read it regardless of
# the ownership mismatch.
COPY aciddog-web/docker/builtin-pkgs/ /usr/local/share/aciddog/pkg-repo/
COPY aciddog-cli/skills/aciddog/ /usr/local/share/aciddog/pkg-repo/packages/aciddog/skills/aciddog/
COPY --from=pwskill /work/playwright-cli/skills/playwright-cli/ \
      /usr/local/share/aciddog/pkg-repo/packages/playwright-cli/skills/playwright-cli/
COPY --from=pwskill /work/skill-rev /tmp/pwskill-rev
RUN sed -i "s/__PW_SKILL_REV__/$(cat /tmp/pwskill-rev)/" \
      /usr/local/share/aciddog/pkg-repo/packages/playwright-cli/package.wcl \
    && rm /tmp/pwskill-rev \
    && cd /usr/local/share/aciddog/pkg-repo \
    && git init -q -b main \
    && git add -A \
    && git -c user.name=Aciddog -c user.email=aciddog@localhost \
         commit -qm "Built-in aciddog package repository" \
    && git config --system --add safe.directory /usr/local/share/aciddog/pkg-repo

# Make `webui open` the default browser: anything that shells out to xdg-open /
# $BROWSER / www-browser to open a URL lands in a web tab. /usr/local/bin is
# ahead of /usr/bin, so these shims shadow any real xdg-open. Claude OAuth
# authorize URLs are special-cased in webui: rewritten to the paste-code flow
# and reported as a failed launch (exit 1, propagated by exec) so Claude falls
# back to code entry — its localhost callback can't reach the container.
RUN for n in xdg-open www-browser x-www-browser sensible-browser; do \
      printf '#!/bin/sh\nexec webui open "$@"\n' > "/usr/local/bin/$n"; \
      chmod +x "/usr/local/bin/$n"; \
    done
ENV BROWSER=/usr/local/bin/xdg-open

# configs + scripts
COPY aciddog-web/docker/supervisord.conf /etc/supervisor/aciddog-web.conf
COPY aciddog-web/docker/entrypoint.sh /usr/local/bin/entrypoint.sh
COPY aciddog-web/docker/install-harnesses.sh /usr/local/bin/install-harnesses.sh
COPY aciddog-web/docker/install-builtin-repo.sh /usr/local/bin/install-builtin-repo.sh
COPY aciddog-web/docker/docker-daemon.sh /usr/local/bin/docker-daemon
COPY aciddog-web/docker/desktop-up.sh /usr/local/bin/desktop-up
COPY aciddog-web/docker/desktop-watch.sh /usr/local/bin/desktop-watch
COPY aciddog-web/docker/cloudflared-tunnel.sh /usr/local/bin/cloudflared-tunnel
# IceWM system-wide config: dark theme + minimal taskbar (users' $HOME is a
# persistent volume, so config must live outside it).
COPY aciddog-web/docker/icewm/ /etc/icewm/

RUN chmod +x /usr/local/bin/entrypoint.sh \
      /usr/local/bin/install-harnesses.sh /usr/local/bin/install-builtin-repo.sh \
      /usr/local/bin/docker-daemon \
      /usr/local/bin/desktop-up /usr/local/bin/desktop-watch \
      /usr/local/bin/cloudflared-tunnel \
    && chown -R overseer:overseer /home/overseer

# In a terminal pane (the bridge sets HERDR_WORKSPACE_ID in its PTY env), point
# the shell at its workspace's isolated X display (and spawn it) so GUI apps
# launched from that workspace's terminal land there.
RUN printf '\n# per-workspace isolated desktop\nif [ -n "$HERDR_WORKSPACE_ID" ] && command -v webui >/dev/null 2>&1; then\n  __d="$(webui display 2>/dev/null)"; [ -n "$__d" ] && export DISPLAY="$__d"\nfi\n' \
      >> /etc/bashrc

EXPOSE 8080
# Docker's built-in init (compose `init: true`) reaps zombies (replaces tini).
ENTRYPOINT ["/usr/local/bin/entrypoint.sh"]

# ---- native Linux test endpoint ----
# A deliberately small runtime for the Compose demo machine. It contains the
# same statically self-contained remote-control binary, a normal shell, sudo,
# and jq for the one-shot registration helper.
FROM fedora:42 AS remote-endpoint
RUN dnf -y install bash coreutils ca-certificates jq procps-ng iproute hostname sudo util-linux \
    && dnf clean all \
    && useradd --uid 1000 --create-home --shell /bin/bash remote \
    && printf 'remote ALL=(ALL) NOPASSWD: ALL\n' >/etc/sudoers.d/aciddog-remote-test \
    && chmod 0440 /etc/sudoers.d/aciddog-remote-test \
    && mkdir -p /state \
    && chown remote:remote /state
COPY --from=bridge /work/aciddog/target/release/aciddog-remote-control /usr/local/bin/
COPY aciddog-web/docker/remote-endpoint-entrypoint.sh /usr/local/bin/
COPY aciddog-web/docker/remote-test-bootstrap.sh /usr/local/bin/remote-test-bootstrap
RUN chmod +x /usr/local/bin/remote-endpoint-entrypoint.sh \
      /usr/local/bin/remote-test-bootstrap
ENV HOME=/home/remote SHELL=/bin/bash
ENTRYPOINT ["/usr/local/bin/remote-endpoint-entrypoint.sh"]
CMD ["aciddog-remote-control", "endpoint", "connect"]

# Keep an un-targeted `docker build` producing the main web image.
FROM runtime AS final
