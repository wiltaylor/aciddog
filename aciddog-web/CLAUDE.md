# CLAUDE.md

Project context for Claude Code.

## What this is

**Terrarium** is a browser UI for **herdr** — the terminal-native agent
multiplexer (`herdr` binary; home `https://herdr.dev`). The goal is to view and
drive herdr's workspaces, tabs, panes, and agents from a web page.

This repo was scaffolded from the **meta** manager instance. The app is now
connected to herdr through a Rust bridge, behind JWT login.

## Architecture (built)

- **`bridge/`** — Rust (axum + tokio) process that speaks the herdr NDJSON
  unix-socket API and exposes it as authenticated HTTP/JSON + SSE on
  `127.0.0.1:8787`. It is the security boundary (herdr's socket has no auth).
  - `POST /api/auth/login` → HS256 JWT (single user; `HERDR_WEB_USER` +
    bcrypt `HERDR_WEB_PASS_HASH`, secret `HERDR_WEB_JWT_SECRET`).
  - `POST /api/rpc {method, params}` → allowlisted passthrough to a herdr socket
    method. One short-lived socket connection per call (an invalid request
    resets the whole herdr connection, so calls are isolated).
  - `GET|POST /api/events` (SSE wire format) → one herdr `events.subscribe`
    connection per client; herdr replays current state on subscribe, so it
    doubles as a bootstrap. The web client uses **POST + fetch-stream** (not
    EventSource): Cloudflare quick tunnels buffer GET streams indefinitely but
    stream POST responses (`src/api/events.ts` parses the frames + reconnects).
    Auth: Bearer header or `?token=`.
  - `GET /api/health` → herdr connected/down, feature flags, `tunnelUrl`.
  - On startup `ensure_session()` connects; if the socket is missing it runs
    `HERDR_WEB_BOOTSTRAP_CMD` (default `herdr server`, headless) and retries.
  - Config from env only (see `.env.example`). Helper bins: `hash`, `mockherdr`.
- **Frontend** — `src/api/` (client + SSE + types), `src/auth/AuthProvider.tsx`
  (JWT context), `src/state/session.ts` (live store; debounced refresh on every
  SSE event), `src/components/` (Login + workspace/tab/pane/agent views).
  `App.tsx` gates on the token and renders the live dashboard.

### Container (`Dockerfile`, `docker-compose.yml`, `docker/`)

`just demo` builds one image (fedora, for current dev-tool versions) running the
whole stack under supervisord (self-contained config, PID1 via compose
`init: true`), behind nginx on **:8080** (only exposed port). The SPA/bridge
build stages stay on node/rust bookworm; the Rust binaries run on Fedora's newer
glibc fine. `just demo-reset` wipes the home volume.

- SPA + `/api`→bridge + `/websockify`→websockify + `/preview/`→preview proxy.
- OS user **`overseer`**; `/home/overseer` is a **named volume** (persists the
  herdr session + user files). Dev tools (dnf): `git gh ripgrep nodejs npm golang
  rust cargo fastfetch`; standalone installers to `/usr/local/bin`: `just`, `uv`,
  `starship`. starship + fastfetch are wired into `/etc/bashrc`.
- **AI harnesses:** `docker/install-harnesses.sh` (a supervisord one-shot, runs
  as overseer each start) installs the tools whose `HARNESS_*` env var is set,
  into `$HOME/.local` (so on PATH via Fedora's skel `.bashrc`, and persistent);
  already-present ones are skipped. Covers claude-code/codex/copilot/pi (npm),
  omp (Oh My Pi — prebuilt binary via `omp.sh/install`), + `HARNESS_EXTRA_NPM`
  for arbitrary extra npm globals. Env catalog is in `docker-compose.yml`.
- herdr installed via `install.sh` (`HERDR_INSTALL_DIR=/usr/local/bin`); its
  static binary needs no libs. `herdr server` runs **headless** (no desktop —
  the TUI is not shown). `seed-herdr.sh` creates one workspace on first run only
  (marker-guarded — later starts restore the volume).
- **herdr sizing:** herdr sizes panes to its attached client, so the bridge runs
  a **headless herdr client on a PTY** (`bridge/src/herdrclient.rs`) and resizes
  it to the **smallest** connected browser viewport — each PaneCanvas reports its
  cell size to `POST /api/terminal/viewport`; the min (+ chrome) drives the PTY.
- **Isolated per-workspace desktops:** each workspace gets its own X server —
  `desktop-up <N>` starts `Xvfb :N` + icewm (taskbar + start menu; dark
  IceAdwaita theme + applet prefs set via `docker/icewm/` → `/etc/icewm`) +
  `x11vnc :5900+N` (N = workspace number), spawned lazily by the bridge (`bridge/src/desktop.rs`) when the
  workspace is first used (a pane's shell runs `webui display`, which also sets
  the pane's `DISPLAY=:N` so GUI apps land there) or its Desktop tab opens. One
  websockify (TokenFile plugin, `~/.webui/vnc-tokens`) fans out to the right
  x11vnc by `?token=N`; the Desktop tab connects with the workspace's number.
  A `desktop-watch <N>` (`wmctrl` poll) makes the bridge broadcast
  `ui.open_desktop` when a window appears, so the frontend auto-opens the
  workspace's Desktop tab to reveal the app.
- **Preview proxy** = `bridge/src/bin/previewproxy.rs` (separate binary, port
  8788): `/preview/<abs target>` → fetch with target's Host (app unaware) →
  strip `X-Frame-Options`/CSP, rewrite `Location` + HTML/CSS urls so links stay
  under `/preview/`. Auth: iframe subresources can't carry a Bearer token, so
  login sets an `HttpOnly; SameSite=Strict; Path=/preview` JWT cookie and nginx
  `auth_request`s it against the bridge (`/internal/preview-auth`); `/websockify`
  is gated the same way via an `&auth=<jwt>` query param (`/internal/ws-auth`).
  SSRF guard: targets are DNS-resolved and pinned; link-local/metadata is always
  blocked, loopback/RFC1918 allowed unless `PREVIEW_ALLOW_PRIVATE=0`. The
  Web-page tab starts blank; clicking a URL in a terminal (xterm web-links
  addon) opens it in a web tab in the same workspace.
- Credentials come from compose env (`HERDR_WEB_USER`/`HERDR_WEB_PASS`);
  `HERDR_WEB_DESKTOP`/`HERDR_WEB_PREVIEW` toggle the Desktop/Web tab buttons via
  `/api/health`.
- **Cloudflare tunnel:** `TUNNEL_MODE` (compose env) — `temp` (default,
  TryCloudflare quick tunnel), `token` (permanent; `TUNNEL_TOKEN` persisted
  0600 to `~/.webui/cloudflared/token` so the env var can be removed later;
  optional `TUNNEL_HOSTNAME` for display), `off`. `[program:cloudflared]` runs
  `docker/cloudflared-tunnel.sh` (same one-shot-or-daemon shape as dockerd);
  it writes the public URL to `~/.webui/cloudflared/url`, which the bridge
  serves as `tunnelUrl` on `/api/health` (path override:
  `HERDR_WEB_TUNNEL_URL_FILE`) and `App.tsx` shows as a topbar globe link.
  nginx uses relative redirects (`absolute_redirect off`) so nothing pins
  `http://…:8080` behind the https edge.
- **Docker in the container:** the docker engine (`moby-engine` + Compose v2) is
  baked into the image; `docker-compose.yml`'s `DOCKER_MODE` env var selects how
  it runs — `dind` (default, `privileged: true`), `sysbox` (`runtime:
  sysbox-runc`, host-installed), `dood` (bind-mount host `docker.sock`), or `off`.
  A root supervisord one-shot/daemon `[program:dockerd]`
  (`docker/docker-daemon.sh`) reads `DOCKER_MODE` and either `exec dockerd` or
  exits cleanly (dood/off). The image adds overseer to a `docker` group so
  terminals use docker without sudo; for `dood` the entrypoint remaps that group
  to the mounted socket's gid. dind/sysbox data-root persists in the `docker-data`
  named volume. Note: compose-level bits (`privileged`/`runtime`/socket mount)
  can't be flipped by env — the user matches a commented compose stanza to
  `DOCKER_MODE`.
- **Files tab** (`src/components/FileBrowser.tsx`): fs/git endpoints on
  the bridge (`bridge/src/files.rs` → `/api/fs/{list,read,write}`, `/api/git/
  {status,diff}`; `git` shelled out) back a lazy tree + a CodeMirror viewer
  (languages lazy-loaded via `@codemirror/language-data`) with an All-files
  mode and a Git-diff mode (unified colored diff). The tab's `dir` is the
  workspace's pane cwd. Paths are canonicalised and confined to
  `HERDR_WEB_FS_ROOT` (default `$HOME`); anything outside is a 403. `fs/write`
  exists for the Settings editors (new files confine the deepest existing
  ancestor and reject `..`).
- **Settings** (`src/components/Settings.tsx`, topbar gear → full-screen
  `.view-layer` over the workspace view, which stays mounted): left nav lists
  installed agents (from `GET /api/plugins/agents` — binary detection + config
  dir + capabilities) plus Plugins/Marketplaces pages.
  - Agent pages: `ConfigEditor.tsx` — the FileBrowser tree (exported `TreeDir`)
    rooted at the agent's config dir + an **editable** CodeMirror with dirty
    tracking and Save (`fsWrite`); offers a starter file when the dir is
    missing.
  - Plugin manager: `bridge/src/plugins.rs` — dedicated authed routes
    (`/api/plugins/*`, NOT `/api/rpc`, which denies herdr's plugin methods)
    shell out to agent CLIs via validated `Command` args. Adapters: claude
    (full marketplace CLI; catalog read from
    `~/.claude/plugins/marketplaces/<name>/`), omp (Claude-compatible
    marketplaces; list read from `~/.omp/marketplaces.json`), pi (install by
    `npm:/git:` source, `-l` for project scope; catalog = `npm search
    keywords:pi-package`). Kebab-case name validation, source-format
    allowlists (no leading `-`), project dirs confined via `files::resolve`
    and passed as the CLI CWD, per-agent mutex, slow-op timeout
    `HERDR_WEB_PLUGIN_TIMEOUT_SECS` (default 120s). CLI output is passed
    through as JSON when parseable else `{raw}`; `src/components/plugindata.ts`
    normalizes the shapes for `PluginsPanel.tsx`/`MarketplacesPanel.tsx`.
- **web↔agent channel** (bridge is the daemon): `bridge/src/agent.rs` listens on
  a local unix socket (`~/.webui/agent.sock`); the **`webui` CLI**
  (`bridge/src/bin/webui.rs`, on PATH) sends commands — `webui open <url>` →
  `ui.open_url` broadcast, merged into `/api/events` SSE, which the frontend
  turns into a web tab in the agent's workspace (`HERDR_WORKSPACE_ID`). `webui`
  is also the **default browser** (`/usr/local/bin/xdg-open` shim + `$BROWSER`),
  so anything opening a URL lands in a tab. **Image paste:** the UI's global
  paste handler `POST`s the image to `/api/agent/image`, which writes it to
  `~/.webui/pastes/` and `pane.send_text`s the path into the active pane (the
  store's `activePaneId`) so a terminal agent can attach it.

### herdr socket reality (differs from the docs)

Verified against herdr 0.7 / protocol 14:
- **No `session.snapshot`.** State comes from `workspace.list` (carries
  `tab_count`/`pane_count`), `tab.list` (needs `workspace_id`), `pane.list`
  (all panes if no `workspace_id`), `agent.list`.
- **No raw pane-output event.** `PanesView` polls `pane.read` (~1.2s).
- Event envelope: `{"data":{...,"type":"workspace_created"},"event":"..."}`;
  `events.subscribe` replays a **historical event log** (not just current
  state) — including `*_created`/`*_closed` for entities that no longer exist.
- A **second `events.subscribe` on the same connection resets it** — to change
  subscriptions you must reconnect. The bridge reopens the stream when a pane
  it hasn't subscribed appears live in `pane.list` (dead replayed panes are
  ignored) — see `routes.rs::events`.
- `pane.agent_status_changed` subscriptions require a `pane_id` (the bridge adds
  one per live pane); lifecycle events take a type-only filter.
- Run `just dev-all` (bridge + Vite) or the two halves separately.

## Stack

- SolidJS + Vite + TypeScript. Entry `src/index.tsx` → `src/App.tsx`.
- **Forge design system** in `src/forge/` (`colors_and_type.css`, `console.css`,
  `ui.jsx`). These mirror the meta repo's `forge-design` skill — treat them as
  read-only and re-sync from that skill rather than editing in place. New CSS
  goes in a project-owned `src/forge/custom.css` imported after `console.css`;
  new components go in `src/components/`.
- Icons: `lucide-solid` (16px, 1.5px stroke, `currentColor`).
- Solid rules: never destructure props; `class`/`classList`; `<Show>`/`<For>`;
  inputs fire `onInput`. Dark by default; honor `prefers-color-scheme`.
- **Responsive:** below 768px a hamburger drawer replaces the `.fsidebar`
  (workspaces/agents; the topbar's refresh/theme/logout move into its footer) and
  `PaneCanvas` shows one pane at a time, chosen by a secondary `PaneTabs` row
  (`displayPaneId` in `state/session.ts`). Gate on `useIsMobile()`
  (`src/state/mobile.ts`); mobile CSS lives in `custom.css` under
  `@media (max-width: 768px)`.

## The herdr interface

herdr is controlled over a **local unix socket** via its CLI (`herdr workspace
list`, `herdr pane read`, …) and a **socket API**:
https://herdr.dev/docs/socket-api/ — but treat the "herdr socket reality" notes
above as authoritative where the two disagree (the published docs are partly
aspirational). Vite proxies `/api` → the bridge in `vite.config.ts`.

To extend the surface: add the method to the bridge allowlist
(`bridge/src/routes.rs::method_allowed`), a helper in `src/api/client.ts`, and
wire it into a view/store. Most reads need no bridge change (generic `/api/rpc`).

## Conventions

- **just** — command runner (`just dev`, `just build`). Add recipes to the
  `justfile`.
- Keep `README.md` user-facing and this file Claude-facing.
- Trunk-based: commit to `main`, no branches/PRs unless asked.
