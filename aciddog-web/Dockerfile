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
RUN cargo build --release --bin web-herdr-bridge --bin previewproxy

# ---- runtime ----
FROM debian:bookworm-slim AS runtime
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update && apt-get install -y --no-install-recommends \
      nginx xvfb x11vnc websockify openbox xterm \
      x11-utils x11-xserver-utils fonts-dejavu-core \
      supervisor procps ca-certificates curl tini bash \
      git ripgrep nodejs npm \
    && rm -rf /var/lib/apt/lists/*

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

RUN useradd -m -s /bin/bash overseer

# artifacts
COPY --from=web /app/dist /var/www/web-herdr
COPY --from=bridge /app/bridge/target/release/web-herdr-bridge /usr/local/bin/
COPY --from=bridge /app/bridge/target/release/previewproxy /usr/local/bin/

# configs + scripts
COPY docker/nginx.conf /etc/nginx/nginx.conf
COPY docker/supervisord.conf /etc/supervisor/conf.d/web-herdr.conf
COPY docker/entrypoint.sh /usr/local/bin/entrypoint.sh
COPY docker/seed-herdr.sh /usr/local/bin/seed-herdr.sh

RUN chmod +x /usr/local/bin/entrypoint.sh /usr/local/bin/seed-herdr.sh \
    && chown -R overseer:overseer /home/overseer

EXPOSE 8080
ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["/usr/local/bin/entrypoint.sh"]
