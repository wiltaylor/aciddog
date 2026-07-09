# CLAUDE.md

Project context for Claude Code.

## What this is

**aciddog-web** (the `aciddog-web/` subproject of the aciddog monorepo,
formerly the standalone Terrarium repo) is a browser workspace for
terminal-first work: PTY terminals, per-workspace Linux desktops, and web
previews arranged side by side in tabbed resizable grids. The Rust bridge
hosts everything itself — there is **no external multiplexer** (the project
began as a web UI for herdr; herdr has been removed, and the `HERDR_WEB_*`
env prefix is a legacy naming choice).

## Architecture (built)

- **`bridge/`** — Rust (axum + tokio) session host on `127.0.0.1:8787`, behind
  JWT login. It owns the model: **workspaces → tabs → typed panes**
  (`terminal | desktop | web | files`), with a per-tab **split tree** layout
  (`bridge/src/sessions/layout.rs`; split nodes carry stable numeric ids for
  ratio updates). All state is in-memory: boot bootstraps one workspace/tab/
  terminal; closing the last workspace recreates it; restart = fresh.
  - `bridge/src/sessions/mod.rs` — the `Sessions` store (std mutexes, never
    held across await; PTY spawn happens between two lock sections with
    re-validation). Every mutation emits `{type:"state_changed"}` on the one
    broadcast bus (`ui_tx`) that SSE forwards.
  - `bridge/src/sessions/pty.rs` — one `PtySession` per terminal pane
    (portable-pty): shell from `HERDR_WEB_SHELL`/`$SHELL`, env `TERM` +
    `HERDR_WORKSPACE_ID` (name kept so the container bashrc and `webui` CLI
    are untouched). A reader thread appends to a 256KiB ring buffer AND
    broadcasts **under one lock** — that makes `attach()` (snapshot +
    subscribe under the same lock) gap- and duplicate-free. A wait thread
    reaps the child and reports exits to a reaper task
    (`handle_pane_exit`, idempotent — explicit close races the reaper).
    PTY size = min cols × min rows across attached WS clients.
  - `bridge/src/term.rs` — `GET /api/term/:pane_id` WebSocket: binary =
    raw PTY bytes (scrollback replay first), text = JSON control
    (`{"type":"resize",cols,rows}`); server pings every 30s (Cloudflare idles
    quiet streams); Text `{"type":"exit"}` + Close on shell exit. Auth is
    checked in-handler via `?token=` so failures carry app close codes:
    **4401** unauthorized (client force-logs-out), **4404** no such pane.
    A lagging client is closed (it reconnects for a clean replay).
  - Routes (`bridge/src/routes.rs`): `GET /api/state` (flat snapshot:
    workspaces/tabs/panes/layouts keyed by tab), POST mutations
    `workspace|tab/create|close|rename`, `pane/open|close|rename|focus|
    set_url`, `layout/ratio`. `POST /api/auth/login` → JWT + preview cookie.
    `GET|POST /api/events` = SSE (POST + fetch-stream because Cloudflare
    buffers GET streams) forwarding the bus verbatim. `/api/agent/image`
    writes the paste then types its path into the pane's PTY. `/api/fs/*`,
    `/api/git/*`, `/api/plugins/*`, `/api/desktop/ensure`, `/internal/*`
    auth_request gates unchanged from before the rewrite.
  - Config from env only (`.env.example`): `HERDR_WEB_USER`/`PASS_HASH`/
    `JWT_SECRET`/`ADDR`/`FS_ROOT`/`SHELL`/`SCROLLBACK_BYTES`/… Helper bins:
    `hash`, `previewproxy`, `webui`.
- **Frontend** — `src/api/` (client + SSE + types mirroring the bridge model),
  `src/state/session.ts` (store; debounced `/api/state` refetch on every
  `state_changed`), `src/state/layout.ts` (pure split-tree → fractional rects,
  dividers, `withRatio`; unit-tested), `src/components/`.
  - `Terminal.tsx` — xterm.js attached to the pane WS: binary → `term.write`,
    `onData` → binary, `onResize` → resize frame; `term.reset()` on open makes
    the replay idempotent; reconnect with 500ms→8s backoff, stopping on
    4401/4404/1000 or an expired token.
  - `PaneGrid.tsx` — renders a tab's grid **flat**: stable-keyed `<For>` over
    leaf ids, absolute positioning from `paneRects` (tree refetches never
    remount xterm/VNC/iframe), body switches on pane kind → `Terminal` /
    `Desktop` / `Browser` / `FileBrowser`; drag `grid-divider`s → optimistic
    `previewRatio` + `commitRatio` on pointer-up. Empty tab = add-pane prompt.
  - `App.tsx` keeps one hidden/shown `<PaneGrid>` view-layer per tab of the
    active workspace (WS/VNC/iframe survive tab switches; switching workspaces
    unmounts). `TabStrip.tsx` = server tabs + add-tab + add-pane-of-kind
    buttons (desktop/web gated on `/api/health` features).
  - Selection (`activeWorkspaceId`/`activeTabId`/`activePaneId`) is
    client-side; the tab's `focused_pane_id` from the server is a hint.
    `ui.open_url`/`ui.open_desktop` SSE events are **server-side creations**
    (the bridge opened/reused the pane — `open_or_focus_web/desktop`) carrying
    `workspace_id/tab_id/pane_id`; clients only refetch + select. Agent-status
    UI was removed (may return later).

### Container (`Dockerfile`, `docker-compose.yml`, `docker/`)

`just demo` builds one image (fedora, for current dev-tool versions) running the
whole stack under supervisord (self-contained config, PID1 via compose
`init: true`), behind nginx on **:8080** (only exposed port). The SPA/bridge
build stages stay on node/rust bookworm.

- nginx: SPA + `/api`→bridge + **`/api/term/` in its own location with
  WebSocket upgrade headers** (the `/api/` block's `Connection ''` for SSE
  would kill upgrades) + `/websockify`→websockify + `/preview/`→preview proxy.
- OS user **`overseer`**; `/home/overseer` is a **named volume** (files +
  agent configs persist; pane layout is in-memory and resets). Dev tools
  (dnf): `git gh ripgrep nodejs npm golang rust cargo fastfetch`; standalone
  installers to `/usr/local/bin`: `just`, `uv`, `starship`.
- **AI harnesses:** `docker/install-harnesses.sh` (a supervisord one-shot, runs
  as overseer each start) installs the tools whose `HARNESS_*` env var is set,
  into `$HOME/.local`. Covers claude-code/codex/copilot/pi (npm), omp, +
  `HARNESS_EXTRA_NPM`. Env catalog is in `docker-compose.yml`.
- **Isolated per-workspace desktops:** each workspace gets its own X server —
  `desktop-up <N>` starts TigerVNC `Xvnc :N` (X server + VNC on 5900+N in one
  process; `-AcceptSetDesktopSize` + noVNC `resizeSession` keep the X session
  sized to its pane) + icewm (dark IceAdwaita; config via `docker/icewm/` →
  `/etc/icewm`) (N = the workspace's server-assigned number, smallest free),
  spawned lazily by the bridge
  (`bridge/src/desktop.rs`) when first used. A pane's shell runs
  `webui display` from `/etc/bashrc` (keyed on `HERDR_WORKSPACE_ID`, which the
  bridge sets in the PTY env) to set `DISPLAY`. One websockify (TokenFile
  plugin, `~/.webui/vnc-tokens`) fans out by `?token=N`. `desktop-watch <N>`
  (`wmctrl` poll) makes the bridge create-or-focus a desktop pane and
  broadcast `ui.open_desktop` when a window appears.
- **Preview proxy** = `bridge/src/bin/previewproxy.rs` (separate binary, port
  8788): `/preview/<abs target>` → fetch with target's Host → strip
  `X-Frame-Options`/CSP, rewrite URLs. Auth: iframe subresources can't carry a
  Bearer token, so login sets an `HttpOnly; Path=/preview` JWT cookie and nginx
  `auth_request`s it (`/internal/preview-auth`); `/websockify` is gated via
  `&auth=<jwt>` (`/internal/ws-auth`). SSRF guard: DNS-resolved + pinned;
  link-local/metadata always blocked; loopback/RFC1918 allowed unless
  `PREVIEW_ALLOW_PRIVATE=0`.
- Credentials from compose env (`HERDR_WEB_USER`/`HERDR_WEB_PASS`);
  `HERDR_WEB_DESKTOP`/`HERDR_WEB_PREVIEW` toggle the desktop/web pane buttons
  via `/api/health`.
- **Cloudflare tunnel:** `TUNNEL_MODE` — `temp` (default, TryCloudflare),
  `token` (permanent; `TUNNEL_TOKEN` persisted 0600 to
  `~/.webui/cloudflared/token`; optional `TUNNEL_HOSTNAME`), `off`.
  `docker/cloudflared-tunnel.sh` writes the public URL to
  `~/.webui/cloudflared/url`, served as `tunnelUrl` on `/api/health` and shown
  as a topbar globe link. nginx uses relative redirects. Terminal + VNC
  WebSockets and the POST-stream SSE all work through the tunnel.
- **Docker in the container:** engine baked in; `DOCKER_MODE` = `dind`
  (default, `privileged: true`) | `sysbox` | `dood` | `off`, via
  `docker/docker-daemon.sh`. overseer is in the `docker` group; dood remaps
  the socket gid in the entrypoint. Compose-level bits can't be flipped by
  env — match the commented compose stanza to `DOCKER_MODE`.
- **Files panes** (`src/components/FileBrowser.tsx`): fs/git endpoints on the
  bridge (`bridge/src/files.rs` → `/api/fs/{list,read,write}`,
  `/api/git/{status,diff}`; `git` shelled out) back a lazy tree + CodeMirror
  viewer with All-files and Git-diff modes. Paths are canonicalised and
  confined to `HERDR_WEB_FS_ROOT` (default `$HOME`). `fs/write` exists for
  the Settings editors.
- **Settings** (`src/components/Settings.tsx`, topbar gear → full-screen
  `.view-layer` over the workspace view, which stays mounted): per-agent
  config editors (`ConfigEditor.tsx`) + plugin/marketplace manager
  (`bridge/src/plugins.rs` → `/api/plugins/*`; adapters for claude/omp/pi;
  kebab-case name validation, source allowlists, per-agent mutex, timeout
  `HERDR_WEB_PLUGIN_TIMEOUT_SECS`).
- **web↔agent channel** (bridge is the daemon): `bridge/src/agent.rs` listens
  on `~/.webui/agent.sock`; the **`webui` CLI** (`bridge/src/bin/webui.rs`)
  sends commands — `webui open <url>` → the bridge opens/reuses a web pane in
  the caller's workspace (`HERDR_WORKSPACE_ID`) and broadcasts a `ui.open_url`
  focus hint; `webui display` ensures the workspace desktop and prints `:N`.
  `webui` is also the default browser (`xdg-open` shim + `$BROWSER`).
  **Image paste:** the UI's global paste handler `POST`s the image to
  `/api/agent/image` targeting the active terminal pane.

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
- xterm.js (`@xterm/xterm` + fit + web-links addons) for terminals;
  `@novnc/novnc` for desktop panes.
- **Responsive:** below 768px a hamburger drawer replaces the `.fsidebar`
  and `PaneGrid` shows one pane at a time, chosen by a secondary `PaneTabs`
  row (`displayPaneId` in `state/session.ts`; hidden panes stay mounted so
  terminal WSs stay attached). Gate on `useIsMobile()` (`src/state/mobile.ts`);
  mobile CSS lives in `custom.css` under `@media (max-width: 768px)`.

## Extending the API surface

Add a `Sessions` method (`bridge/src/sessions/mod.rs`) emitting
`state_changed`, a route + handler in `bridge/src/routes.rs`, a helper in
`src/api/client.ts`, and a store action in `src/state/session.ts`. The wire
contract (snake_case JSON) is documented by `StateSnapshot`/`LayoutNode` in
Rust and mirrored in `src/api/types.ts`.

## Conventions

- **just** — command runner (`just dev-all`, `just check`). Add recipes to the
  `justfile`.
- Keep `README.md` user-facing and this file Claude-facing.
- Trunk-based: commit to `main`, no branches/PRs unless asked.
