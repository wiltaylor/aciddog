# web-herdr

A browser UI for [herdr](https://herdr.dev) — the terminal-native agent
multiplexer. View and control workspaces, tabs, panes, and agents from a web
page instead of (or alongside) the TUI.

## How it works

Browsers can't reach herdr's unix socket, so a small **Rust bridge** (in
`bridge/`) speaks the herdr socket API and re-exposes it as authenticated
HTTP/JSON + SSE. The SolidJS app talks to `/api`, which Vite proxies to the
bridge.

```
browser ──/api──▶ Vite proxy ──▶ Rust bridge :8787 ──NDJSON──▶ herdr.sock
  login → JWT                     (axum, jsonwebtoken, bcrypt)
```

- **Auth:** a single username/password (JWT). The bridge is the security
  boundary — herdr's own socket has no auth.
- **Session:** on startup the bridge connects to the herdr socket, and if it's
  not running, starts one (`herdr server`) before serving.
- **Live updates:** herdr events stream over SSE; pane output is polled.

## Container

A self-contained herdr environment — herdr, the bridge, the UI, a Linux desktop,
and a preview browser in one image:

```sh
just demo            # docker compose up --build  →  http://localhost:8080
```

Log in with the credentials from `docker-compose.yml` (default `overseer` /
`password`, from `HERDR_WEB_USER` / `HERDR_WEB_PASS`). You start with a **single
terminal** (a shell in the overseer home). In a workspace's tab strip, alongside
the `+` that adds a herdr tab, two more buttons open **client-side tabs**:

- **Desktop** (monitor icon) — a live [noVNC](https://novnc.com/) view of that
  workspace's **own isolated desktop** (its own Xvfb X server). GUI apps launched
  from a terminal in that workspace appear only on its desktop; other workspaces
  have separate ones. Launching an app auto-opens the Desktop tab so it's
  visible. (herdr itself runs headless and isn't shown; terminals auto-size to
  your browser.)
- **Web page** (globe icon) — an in-app browser (URL bar + back/forward/refresh)
  that previews web apps you run in the container through a transparent reverse
  proxy (the proxied app is unaware it's being framed). Starts blank — type any
  URL, e.g. a dev server you launch inside. Clicking a URL printed in a terminal
  also opens it in a web tab in the same workspace.
- **Files** (folder icon) — a file browser rooted at the workspace's directory:
  an expandable tree + a read-only code viewer (syntax-highlighted). Toggle
  between **All files** and **Git diff** (changed files + unified colored diff).

You can open multiple desktop/web tabs per workspace; they stay live in the
background while you switch tabs, and can be renamed (double-click) and closed.

On a phone (viewport ≤768px) the layout adapts: the workspaces/agents sidebar
collapses into a **hamburger menu** (top-left), and since split panes can't sit
side-by-side, a **secondary tab row** under the main tabs switches between the
current tab's panes one at a time (each fills the screen).

- **Agents ↔ UI:** inside the container, agents can drive the web UI with the
  `webui` CLI — `webui open <url>` opens the page as a web tab in the agent's
  workspace. It's also the default browser (`xdg-open`/`$BROWSER`), so anything
  opening a URL lands in a tab. Pasting an image over an active terminal sends it
  into that pane's agent (saved to `~/.webui/pastes/` and its path typed in).
- **Persistent home:** the `overseer` user's home (`/home/overseer`) is a named
  volume, so your files and herdr session survive restarts.
- **Tooling:** `git`, `gh`, `ripgrep` (`rg`), `node`/`npm`, `uv`, `just`, `go`,
  `rust`/`cargo`, `starship`, and `fastfetch` are installed for real work.
- **AI harnesses:** set `HARNESS_*` env vars in `docker-compose.yml` (e.g.
  `HARNESS_CLAUDE_CODE: "1"`, `HARNESS_CODEX`, `HARNESS_COPILOT`,
  `HARNESS_GEMINI`, `HARNESS_JULES`, `HARNESS_CURSOR`, `HARNESS_OPENCODE`,
  `HARNESS_AMP`, `HARNESS_DROID`, `HARNESS_PI`, … see the compose file for the
  full list) to auto-install those CLIs into the home on start. They install
  into the persistent home (`~/.local`), so it happens once for a new home and
  survives restarts.
- Everything is behind one published port (8080, nginx); the bridge, preview
  proxy, websockify, and X stack stay internal. `just demo-down` stops it.

## Stack

- [SolidJS](https://www.solidjs.com/) + [Vite](https://vite.dev/) + TypeScript
- [Forge design system](../meta/.claude/skills/forge-design) — assets in
  `src/forge/`
- `lucide-solid` icons
- Bridge: Rust ([axum](https://github.com/tokio-rs/axum) + tokio)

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

The committed `.env.example` defaults to `user` / `password` — change these.

## Run

```sh
just dev-all      # bridge (:8787) + frontend (:5175) together
```

Then open http://localhost:5175 and sign in. Run the two halves separately with
`just bridge` and `just dev` if you prefer.

### Without a real herdr

```sh
just mock /tmp/herdr-mock.sock                      # terminal 1
HERDR_SOCKET_PATH=/tmp/herdr-mock.sock just bridge  # terminal 2
just dev                                            # terminal 3
```

## Layout

```
src/
  index.tsx          app entry — imports Forge CSS, mounts App
  App.tsx            app shell + auth gate + live dashboard
  api/               bridge client (rpc, events, types)
  auth/              AuthProvider (JWT context)
  state/             live session store
  components/        Login + workspace/tab/pane/agent views
  forge/             Forge design system assets (do not edit; re-synced)
                     custom.css is project-owned
bridge/              Rust bridge (herdr socket ↔ HTTP/JWT/SSE)
```
