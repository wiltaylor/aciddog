# aciddog-web

A browser workspace for terminal-first work: PTY terminals, isolated Linux
desktops, and web previews arranged side by side in tabbed, resizable grids —
built for driving AI coding agents from anywhere.

## How it works

A **Rust bridge** (in `bridge/`) owns the whole session model — workspaces,
tabs, and typed panes — and hosts a real PTY shell behind every terminal pane.
The SolidJS app talks to `/api` (Vite proxies it to the bridge in dev):

```
browser ──/api──▶ Vite proxy ──▶ Rust bridge :8787 ──▶ PTY shells (portable-pty)
  login → JWT                     (axum, jsonwebtoken, bcrypt)
  /api/term/<pane> WebSocket ◀──raw bytes──▶ xterm.js
```

- **Auth:** a single username/password (JWT). The bridge is the security
  boundary. In the container, the desktop websocket and the preview proxy are
  gated too (nginx `auth_request` against the bridge; the preview uses an
  HttpOnly cookie set at login).
- **Transport:** everything is plaintext HTTP on one port. There is no TLS —
  front it with a TLS proxy (Caddy/Traefik/nginx) or keep it on a trusted
  network/VPN; the login password and JWT ride that connection.
- **Terminals:** each terminal pane is a shell on its own PTY inside the
  bridge. Output streams over a per-pane WebSocket (with a scrollback replay on
  reconnect); keystrokes go back as raw bytes; each pane resizes to its own
  grid cell.
- **Session:** in-memory. The bridge starts with one workspace (one tab, one
  shell); closing everything recreates that default. Restarting the bridge
  starts fresh.
- **Live updates:** session changes broadcast over SSE; clients re-fetch one
  `/api/state` snapshot.

## The model

**Workspaces** hold **tabs**; each tab is a **resizable split grid** of typed
panes — any mix of:

- **Terminal** — a live shell (xterm.js over the PTY WebSocket).
- **Desktop** — a live [noVNC](https://novnc.com/) view of the workspace's
  **own isolated desktop** (its own TigerVNC Xvnc X server running
  [IceWM](https://ice-wm.org/), dark-themed, with a taskbar). The desktop
  resolution follows the pane's size, and GUI apps launched from a terminal in
  that workspace appear only on its desktop; launching one auto-reveals a
  desktop pane.
- **Web** — an in-app browser (URL bar + back/forward/refresh) that previews
  web apps through a transparent reverse proxy. Clicking a URL printed in a
  terminal opens it in a web pane in the same workspace.
- **Files** — a file browser rooted at the pane's directory: expandable tree +
  read-only syntax-highlighted viewer, with All-files and Git-diff modes.

Split any pane right/down from its header, drag the dividers to resize, rename
things by double-clicking. Desktop and web panes sit **next to** terminals in
the same grid.

On a phone (viewport ≤768px) the sidebar collapses into a hamburger menu, and
since split panes can't sit side-by-side, a secondary tab row switches between
the current tab's panes one at a time.

## Container

A self-contained environment — the bridge, the UI, a Linux desktop, and a
preview browser in one image:

```sh
just demo            # docker compose up --build  →  http://localhost:8080
```

Log in with the credentials from `docker-compose.yml` (default `overseer` /
`password`, from `HERDR_WEB_USER` / `HERDR_WEB_PASS` — **change them**; the same
password is also the `overseer` OS account's, and the bridge logs a warning on
the shipped default). Local dev via `.env` uses its own credentials
(`.env.example` suggests `user`); the two are independent.

- **Agents ↔ UI:** inside the container, agents can drive the web UI with the
  `webui` CLI — `webui open <url>` opens the page in a web pane in the agent's
  workspace. It's also the default browser (`xdg-open`/`$BROWSER`), so anything
  opening a URL lands in a pane. Pasting an image over an active terminal sends
  it into that pane's agent (saved to `~/.webui/pastes/` and its path typed in).
- **Persistent home:** the `overseer` user's home (`/home/overseer`) is a named
  volume, so your files and agent configs survive restarts. (Pane layout is
  in-memory and resets with the container.)
- **Tooling:** `git`, `gh`, `ripgrep` (`rg`), `node`/`npm`, `uv`, `just`, `go`,
  `rust`/`cargo`, `starship`, and `fastfetch` are installed for real work.
- **AI harnesses:** set `HARNESS_*` env vars in `docker-compose.yml`
  (`HARNESS_CLAUDE_CODE: "1"`, `HARNESS_CODEX`, `HARNESS_COPILOT`, `HARNESS_PI`,
  `HARNESS_OMP`, or `HARNESS_EXTRA_NPM` for arbitrary npm globals) to
  auto-install those CLIs into the home on start. They install into the
  persistent home (`~/.local`), so it happens once for a new home and survives
  restarts.
- **Docker inside the container:** agents can build and run containers. The
  docker engine is baked into the image; the `DOCKER_MODE` env var in
  `docker-compose.yml` selects how it runs — match the commented compose stanza
  to your choice:
  - `dind` (**default**) — a full docker daemon inside the container. Needs
    `privileged: true` (shipped active). Works on most hosts.
  - `sysbox` — unprivileged docker-in-docker via the [Sysbox](https://github.com/nestybox/sysbox)
    runtime. Stronger isolation, but requires Sysbox installed on the **host**;
    comment out `privileged: true` and uncomment `runtime: sysbox-runc`.
  - `dood` — share the host's docker daemon (containers are host siblings).
    Comment out `privileged: true` and uncomment the `/var/run/docker.sock`
    mount.
  - `off` — no docker (the `docker` CLI is still present).

  In a workspace terminal, `docker` and `docker compose` work without `sudo`
  (overseer is in the `docker` group). Images/containers persist in the
  `docker-data` volume (dind/sysbox); `just demo-reset` wipes it.
- **Settings (gear icon in the topbar):** manage the AI agents from the
  browser.
  - **Per-agent config editors** — every installed agent gets a file editor
    rooted at its user-level config folder (`~/.claude`, `~/.codex`,
    `~/.copilot`, `~/.pi`, `~/.omp`): browse the tree, edit with syntax
    highlighting, Save. If an agent hasn't run yet, one click creates a
    starter config file.
  - **Plugins** — install plugins into Claude Code / Oh My Pi from their
    marketplaces (browse + filter the catalog), or into Pi by package source
    (`npm:…`, `git:…`); Pi's catalog is an npm search for `pi-package`.
    Installs target **User** (default) or a **Project** directory picked from
    the open panes' working directories (or typed). Enable/disable/uninstall
    from the same screen.
  - **Marketplaces** — add (GitHub `owner/repo`, https URL, or local path),
    update, and remove plugin marketplaces for Claude Code and Oh My Pi.
- **Cloudflare tunnel (public access):** by default the container opens a
  **temporary** [TryCloudflare](https://try.cloudflare.com/) quick tunnel — a
  new random `https://….trycloudflare.com` URL each start, no account needed.
  The URL shows up in `docker logs aciddog-web` and as a globe link in the UI
  topbar (with a copy button). Everything behind it still requires the web
  login, and the terminal, desktop (both WebSockets), and preview panes work
  through it. Controlled by env vars in `docker-compose.yml`:
  - `TUNNEL_MODE` — `temp` (default) | `token` | `off`.
  - `token` — a **permanent** named tunnel: create it in the
    [Cloudflare Zero Trust dashboard](https://one.dash.cloudflare.com/)
    (Networks → Tunnels), point its public hostname at
    `http://localhost:8080`, and set `TUNNEL_TOKEN` to the connector token.
    The token is saved into the home volume (mode 0600) on first run, so you
    can remove it from the compose file afterwards. Optionally set
    `TUNNEL_HOSTNAME` to your public hostname so the topbar link shows it.
- Everything is behind one published port (8080, nginx); the bridge, preview
  proxy, websockify, and X stack stay internal. `just demo-down` stops it.

## Stack

- [SolidJS](https://www.solidjs.com/) + [Vite](https://vite.dev/) + TypeScript
- [xterm.js](https://xtermjs.org/) terminals over per-pane WebSockets
- Forge design system (synced from the in-repo `.claude/skills/forge-design`
  skill) — assets in `src/forge/`
- `lucide-solid` icons
- Bridge: Rust ([axum](https://github.com/tokio-rs/axum) + tokio +
  [portable-pty](https://crates.io/crates/portable-pty))

## Setup

Requires Node and a Rust toolchain (`cargo`).

```sh
just install                      # frontend deps

cp .env.example .env              # then edit .env:
just hash 'your password'         # → paste into HERDR_WEB_PASS_HASH
#   set HERDR_WEB_USER and HERDR_WEB_JWT_SECRET too
```

Minimal `.env` (single-quote the hash — it contains `$`):

```sh
HERDR_WEB_USER=user
HERDR_WEB_PASS_HASH='$2b$12$...'   # from `just hash 'password'`, in single quotes
HERDR_WEB_JWT_SECRET=some-long-random-string
```

The committed `.env.example` defaults to `user` with a placeholder hash — set
your own. `HERDR_WEB_JWT_SECRET` must be at least 32 characters (leave it unset
to get a random ephemeral secret; logins then reset on every restart).

## Run

```sh
just dev-all      # bridge (:8787) + frontend (:5175) together
```

Then open http://localhost:5175 and sign in. Run the two halves separately with
`just bridge` and `just dev` if you prefer. No external services are needed —
the bridge hosts the shells itself.

## Tests & checks

```sh
just check        # tsc + eslint + prettier + vitest + cargo fmt/clippy/test
just test         # vitest + cargo test only
just fmt          # prettier + rustfmt, in place
```

CI (GitHub Actions) runs the same set on every push/PR.

## Layout

```
src/
  index.tsx          app entry — imports Forge CSS, mounts App
  App.tsx            app shell + auth gate + live dashboard
  api/               bridge client (state API, terminal WS URL, events, types)
  auth/              AuthProvider (JWT context)
  state/             live session store + split-tree layout helpers
  components/        Login + workspace/tab/pane views (PaneGrid, Terminal, …)
  forge/             Forge design system assets (do not edit; re-synced)
                     custom.css is project-owned
bridge/              Rust session host (PTYs ↔ HTTP/JWT/WS/SSE)
```
