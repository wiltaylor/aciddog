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

- **`bridge/`** — Rust session host on `127.0.0.1:8787`, built as a
  **forge-server app** (the Forge framework is the sibling repo `../../forge`,
  consumed as a Cargo path dep with the `vnc` feature; axum 0.8). forge
  provides login/JWT (`FORGE_JWT_SECRET`/`FORGE_AUTH_USERS`, argon2), the event
  bus (`/api/events` SSE + `/api/ws`), the VNC widget, the doc store and
  single-binary SPA embedding (rust-embed, release builds); the bridge's own
  routes are `merge()`d into forge's router in `main.rs`. It owns the model:
  **workspaces → tabs → typed panes**
  (`terminal | desktop | web | files`), with a per-tab **split tree** layout
  (`bridge/src/sessions/layout.rs`; split nodes carry stable numeric ids for
  ratio updates). Workspaces are immediate children of the configured
  `workspaces_dir` (`~/workspaces` by default), and each root contains a
  `workspace.wcl`. Identity/name persist; tabs, layouts and panes are live
  session state rebuilt after bridge restart.
  - `bridge/src/sessions/mod.rs` — the `Sessions` store (std mutexes, never
    held across await; PTY spawn happens between two lock sections with
    re-validation). It holds the forge `EventBus`; every mutation publishes on
    topic `state_changed` (plus `pane_exited`, `agent_state`, `ui.open_url`,
    `ui.open_desktop`), fanned out by forge over `/api/ws` and SSE. **Agent
    panes**: `pane/open` with `agent: <harness>` (allowlisted:
    claude/codex/copilot/pi/omp) spawns `aciddog-run run <harness>`
    instead of the shell, cwd = the workspace root.
  - `bridge/src/agentmon.rs` — per-agent-pane monitor task: poll-connects to
    aciddog-run's NDJSON JSON-RPC unix socket (`$XDG_RUNTIME_DIR/aciddog-run/
    <child-pid>.sock` — path mirrored from aciddog-run/src/dirs.rs; never read
    the registry json, it's written before the socket binds), subscribes to
    `state.changed`, and mirrors states (idle|working|blocked|
    waiting_subagents|error|auth) into `Pane.agent_state` + `agent_state` bus
    events via `Sessions::set_agent_state`. Task lifetime is tied to the
    PTY's exit watch — no JoinHandle bookkeeping.
  - `bridge/src/sessions/pty.rs` — one `PtySession` per terminal pane
    (portable-pty): spawns `program + args` (the shell from
    `HERDR_WEB_SHELL`/`$SHELL`, or `aciddog-run run <harness>` from
    `HERDR_WEB_ACIDDOG_RUN_BIN`), env `TERM` + `HERDR_WORKSPACE_ID` (name kept
    so the container bashrc and `webui` CLI are untouched) + `DISPLAY=:N`
    (the workspace's isolated X display, container only); `child_pid()`
    feeds agentmon. A reader thread appends to a 256KiB ring buffer AND
    broadcasts **under one lock** — that makes `attach()` (snapshot +
    subscribe under the same lock) gap- and duplicate-free. A wait thread
    reaps the child and reports exits to a reaper task
    (`handle_pane_exit`, idempotent — explicit close races the reaper).
    PTY size = min cols × min rows across attached WS clients.
  - `bridge/src/term.rs` — `GET /api/term/{pane_id}` WebSocket speaking the
    **forge widget wire protocol** (docs/widgets-protocol.md in the forge repo)
    so `@forge/term`'s `<Terminal>` drives it unmodified — but backed by the
    persistent per-pane PTY: first frame `{"type":"start",cols,rows}` →
    `{"type":"ready"}` → one binary frame of ANSI reset (`\x1bc`) + scrollback
    (reset makes replay idempotent; the widget doesn't clear on connect) → raw
    byte streaming. `{"type":"resize"}` control; `{"type":"exit"}` + Close on
    shell exit; server pings every 30s (Cloudflare idles quiet streams). Auth
    in-handler via `?token=` (forge JWT) with app close codes **4401**/**4404**.
    A lagging client is closed (it reconnects for a clean replay).
  - Routes (`bridge/src/routes.rs`, merged into forge's router — custom routes
    sit OUTSIDE forge's auth middleware, so every handler extracts `AuthUser`,
    which validates forge JWTs via forge's own `decode_token`): `GET /api/state`
    (flat snapshot), POST mutations `workspace|tab/create|close|rename`,
    `pane/open|close|rename|focus|set_url`, `layout/ratio`, `/api/agent/image`,
    `GET /api/overview` (the dashboard's cross-workspace snapshot),
    `/api/fs/*`, `/api/git/*`, `/api/pkg/*`, `/api/desktop/ensure`,
    `GET /api/bridge/info` (features/tunnel URL — forge owns `/api/health`),
    `POST /api/preview/session` (mints the preview cookie from the caller's
    JWT), and `/preview/{*target}` (`bridge/src/preview.rs`, the folded-in
    proxy, gated on that cookie). Login/`/api/ws`/`/api/events`/
    `/api/desktop/vnc` are forge's.
    `POST /api/webhook/{workspace}/{hook}` (`bridge/src/webhook.rs`) is the
    one deliberate `AuthUser` exception: external senders can't carry a forge
    JWT, so each hook is authenticated by its own secret (GitHub
    `X-Hub-Signature-256` HMAC, or Bearer/`X-Webhook-Token`), enforced even in
    open mode. Hooks are `webhook "<name>" { to secret_file event? filters?
    enabled? }` blocks in workspace.wcl (`workspace_store::WebhookDef`,
    alongside the `agent`/`script`/`repo`/`package`/`vault` blocks); a
    verified, filtered delivery becomes task-daemon mail (`from: "system"`) to
    the `to` mailbox — the definition name is resolved to its agent id via
    `agent.list {workspace}` at delivery time, and the existing mail
    machinery (idle injection, mail-worker spawn, mailbox scripts) responds.
    `GET /api/remote-control/endpoint-binary/{arch}?code=` is the other
    deliberate exception: it streams the per-arch static endpoint binary
    (from `HERDR_WEB_ENDPOINT_BIN_DIR`, default
    `/usr/local/share/aciddog/endpoint`) to machines being onboarded, gated
    on a live pairing code (`pair.check`, non-consuming) instead of a JWT. Error responses use the forge envelope
    (`{ok:false, error}`); success bodies are plain JSON with no `ok` key
    (`@forge/client` returns them raw).
    **Agent API grants** (`bridge/src/apigrant.rs` + `bridge/src/routes/policy.rs`):
    an agent definition may carry `api { scope = "workspace"|"global" }` in
    workspace.wcl (`workspace_store::ApiGrant`, third capability grant beside
    vaults and remotes). `spawn_agent_definition` mints an opaque, revocable
    capability (`aciddog_agt_…`, /dev/urandom, no TTL) and exports it as
    `ACIDDOG_TOKEN` + `ACIDDOG_URL` (`cfg.self_url`) so the `aciddog` CLI works
    inside the instance with no login. `routes/policy.rs` is one
    `from_fn` layer over the bridge router: it resolves the caller into
    `auth::Caller::{User,Agent}` (the extension is set **only** for agents —
    a `Caller::User` marker would tell `AuthUser` the request is already
    authenticated) and, for a workspace-scoped grant, resolves each request to
    a workspace (`workspace_id`/`workspace`/board/task/column+tag/chat/agent
    ids, tab/pane ids, or an fs path confined to the workspace root) and 403s
    anything else. The rule table is **fail-closed**: an unclassified path is
    installation-wide. `GET /api/state` is the one filtered-not-refused route.
    `agent_def_save` refuses an agent caller adding or widening an `api` grant
    past its own scope; the store persists 0600 at
    `HERDR_WEB_API_TOKENS_FILE` and `reconcile_agents` prunes capabilities
    whose instance pid is gone (they have no TTL to expire). In open mode
    grants are still issued, with a boot warning and
    `apiGrantsEnforced: false` on `/api/bridge/info`. Not a sandbox — a
    granted agent has a shell and can edit workspace.wcl directly.
    **A def save revokes only what actually narrowed** (`Revocations` in
    `routes/agents.rs`, over the def's vaults / remotes / api): all three
    credential families are delivered once, as env vars at spawn, so revoking
    disarms every *running* instance, and a pinned definition has no next spawn
    to re-issue at. An unchanged or widened grant is therefore left alone — the
    live instance keeps its current, narrower access and picks the wider grant
    up at its next spawn — while a removed or narrowed one still revokes, as
    does every family under the old name of a rename or a delete. Each drop is
    logged with the agent, the count and the cause, because the holder is never
    told (t-2da26a892357).
  - Config from env only (`.env.example`): forge's `FORGE_JWT_SECRET`/
    `AUTH_USERS`/`HOST`/`PORT`/`VNC_ENABLE`/`DESKTOP_ALLOW_HOSTS` + app-specific
    `HERDR_WEB_FS_ROOT`/`SHELL`/`SCROLLBACK_BYTES`/…. **Unset FORGE_JWT_SECRET
    = open mode** (no auth; login screen skipped — the container entrypoint
    mints an ephemeral secret so the demo never runs open). Helper bin:
    `webui` (hash → forge's `forge-hash`; previewproxy folded into the bridge).
- **Frontend** — `src/api/client.ts` is a façade over **`@forge/client`**'s
  `createClient()` (exported as `api`): `api.auth.login` (+ auto-mints the
  preview cookie), `api.request` for the bridge routes, `api.wsUrl(...)` for
  widget sockets, `api.ws.connect()` for events. `src/state/session.ts` (store;
  subscribes `state_changed`/`pane_exited`/`ui.*` topics on the auto-reconnecting
  forge socket; debounced `/api/state` refetch), `src/state/layout.ts` (pure
  split-tree → fractional rects, dividers, `withRatio`; unit-tested),
  `src/components/`.
  - `Terminal.tsx` — thin wrapper around **`@forge/term`**'s `<Terminal
    url={termSocketUrl(paneId)} mode="local" toolbar={false}>`; adds the
    500ms→8s reconnect backoff via the `ref` API (the widget has none),
    stopping after shell exit or an expired token (server-side reset+replay
    keeps reconnects idempotent).
  - `Desktop.tsx` — **`@forge/desktop`**'s `<VncViewer url={vncSocketUrl()}
    host="127.0.0.1" port={5900+N}>` after `POST /api/desktop/ensure` → N; the
    bridge decodes RFB server-side and streams RGBA rects (no noVNC, no
    websockify).
  - `PaneGrid.tsx` — renders a tab's grid **flat**: stable-keyed `<For>` over
    leaf ids, absolute positioning from `paneRects` (tree refetches never
    remount xterm/VNC/iframe), body switches on pane kind → `Terminal` /
    `Desktop` / `Browser` / `FileBrowser`; drag `grid-divider`s → optimistic
    `previewRatio` + `commitRatio` on pointer-up. Empty tab = add-pane prompt.
  - `App.tsx` keeps one hidden/shown `<PaneGrid>` view-layer per tab of the
    active workspace (WS/VNC/iframe survive tab switches; switching workspaces
    unmounts). `TabStrip.tsx` = server tabs + add-tab + add-pane-of-kind
    buttons (desktop/web gated on `/api/health` features). Agents launch
    through workspace agent definitions (WorkspaceAgents / task pickup),
    not from the tab strip.
  - **Agent badges**: `session.ts` keeps `agentStates` (pane id → state), fed
    by `agent_state` events and seeded from the snapshot's
    `pane.agent_state`; `agentBadge()` maps states to `@forge/ui` Badge tones
    rendered in the pane header by `PaneGrid.tsx`.
  - Selection (`activeWorkspaceId`/`activeTabId`/`activePaneId`) is
    client-side; the tab's `focused_pane_id` from the server is a hint.
    `ui.open_url`/`ui.open_desktop` SSE events are **server-side creations**
    (the bridge opened/reused the pane — `open_or_focus_web/desktop`) carrying
    `workspace_id/tab_id/pane_id`; clients only refetch + select.

### Container (`Dockerfile`, `docker-compose.yml`, `docker/`)

`just demo` builds one image (fedora, for current dev-tool versions) running the
stack under supervisord (self-contained config, PID1 via compose `init: true`).
**No nginx, no websockify**: the bridge (release build, SPA embedded) binds
**0.0.0.0:8080** and serves everything itself. The forge repo is wired into the
build as a BuildKit named context (compose `additional_contexts: forge:
../../forge`); build stages replicate the on-disk layout (`/work/aciddog` +
`/work/forge`) so the relative path/link deps resolve, and the forge frontend
packages are built in a dedicated stage (forge's .dockerignore ships no dist).
- OS user **`overseer`**; `/home/overseer` is a **named volume** (files +
  agent configs persist; pane layout is in-memory and resets). Dev tools
  (dnf): `git gh ripgrep nodejs npm golang rust cargo rustfmt clippy gcc-c++
  fastfetch` (rustfmt/clippy are separate Fedora packages — every crate's
  `just check` opens with `cargo fmt --check` / `cargo clippy`, so leaving
  them out means agents cannot run the Rust linters at all); standalone
  installers to `/usr/local/bin`: `just`, `uv`, `bun`, `starship`, `vmlab` +
  `vmlab-web`. The rust version fedora:42 ships is **mirrored in `.rust-rev`**
  and is the version CI installs, so the clippy an agent runs here is the
  clippy that judges the PR — see "The Rust toolchain pin" below. A build-time
  assert next to the rustfmt/clippy smoke test fails the image when Fedora
  moves rust off the pin.
  `gcc-c++` is there for the **linker**, not to compile C++: `aciddog-memory`
  → `fastembed` → `ort` links a prebuilt ONNX Runtime with `-lstdc++`, so
  without it that crate cannot build *in here* at all — every `just check` dies
  at `cannot find -lstdc++` and self-update phase 1, which runs
  `cargo build --release` in this container, cannot complete (t-17c69955ac1d).
  `libstdc++-devel` is **not** a substitute on Fedora x86_64: it ships headers
  only, and `gcc-c++` is what owns `/usr/lib/gcc/*/libstdc++.so`. The builder
  stage is Debian, so the image build never links C++ on Fedora by itself —
  hence a third build-time assert beside the other two, and it performs a real
  link rather than an `rpm -q`, which would have passed on the wrong package.
- **Built-in package repo:** `docker/builtin-pkgs/` (repo.wcl + package.wcl
  skeleton) is assembled into a git repo at `/usr/local/share/aciddog/
  pkg-repo` during the image build (the skill source is copied in from
  `aciddog-cli/skills/aciddog`) and registered as repo `builtin` each boot by
  `docker/install-builtin-repo.sh` (supervisord one-shot, idempotent upsert,
  `--readonly`). Read-only repos (`readonly` in repos.wcl) can't be removed/
  repointed (aciddog-pkg ops guards), promoted to, or authored (bridge
  pkgdraft `repo_url` refuses + the draft repos list hides them); the baked
  dir stays root-owned (system-gitconfig safe.directory lets overseer clone
  it). Packages `builtin/aciddog` (control skill), `builtin/playwright-cli`
  (vendored from microsoft/playwright-cli by the Dockerfile `pwskill` stage,
  version stamped `0.1.0+<upstream sha>`) and `builtin/vmlab` (vendored from
  VMLabDev/vmlab by the `vmlab` stage, version stamped with the release
  version) deploy on demand — nothing auto-installs.
- **Playwright:** `bridge/src/playwright.rs` → `/api/playwright/*` (status =
  cached CLI version probe + `~/.cache/ms-playwright` dir scan; cli/browser
  installs run as shared pkg jobs — `pkg::start_job`, polled via
  `/api/playwright/job` alias of `/api/pkg/harness/job`; browser remove =
  validated dir deletion). UI `src/components/pkg/PlaywrightPanel.tsx`
  (Settings → Playwright). `@playwright/cli` boot-installs into `~/.local`
  via install-harnesses.sh (`PLAYWRIGHT_CLI` env, default on); Chromium +
  Firefox runtime libs are a dedicated Dockerfile dnf layer (WebKit
  unsupported).
- **vmlab:** the Dockerfile `vmlab` stage resolves the newest entry of
  `api.github.com/repos/VMLabDev/vmlab/releases` (**pre-releases included** —
  `/releases/latest` skips them and vmlab only ships alphas), downloads the
  `vmlab`/`vmlab-web` x86_64 assets into `/usr/local/bin` (same dir on
  purpose: vmlab-web spawns vmlab as a sibling) and clones the repo at that
  same tag for `.claude/skills/vmlab` → the `builtin/vmlab` package, so skill
  and binary never drift. Its QEMU/KVM dependency set is a dedicated dnf layer
  (Fedora equivalents of vmlab's own Containerfile list; vmlab's firmware
  probe already knows `/usr/share/edk2/...`). Compose passes `/dev/kvm` +
  `/dev/net/tun` and adds `CAP_BPF`/`CAP_NET_ADMIN`, `VMLAB_FASTPATH` (default
  `auto`) picks the eBPF fast path. Not shipped (built from source in vmlab's
  own image): the micro-VM guest asset (`/usr/share/vmlab/guest/`) and the
  config-weave guest binaries — so container blocks and `playbook {}` blocks
  don't work here.
- **AI harnesses:** `docker/install-harnesses.sh` (a supervisord one-shot, runs
  as overseer each start) runs `aciddog-pkg harness install <name>` for each
  set `HARNESS_*` env var (claude/codex/copilot/pi/omp), installing
  into `$HOME/.local` (it writes `prefix=$HOME/.local` to `~/.npmrc` so
  UI-triggered installs land there too). `HARNESS_AUTO_UPDATE=1` also updates
  detected harnesses at boot; `HARNESS_EXTRA_NPM` is the npm escape hatch. Env
  catalog is in `docker-compose.yml`. The `aciddog-run` and `aciddog-pkg`
  binaries are built in the bridge stage and shipped at `/usr/local/bin`.
- **Isolated per-workspace desktops:** each workspace gets its own X server —
  `desktop-up <N>` starts TigerVNC `Xvnc :N` (X server + VNC on 5900+N in one
  process) + icewm (dark IceAdwaita; config via `docker/icewm/` → `/etc/icewm`)
  (N = the workspace's server-assigned number, smallest free), spawned lazily
  by the bridge (`bridge/src/desktop.rs`) when first used. The bridge injects
  `DISPLAY=:N` into every workspace-scoped spawn — PTY panes (pty.rs), headless
  agents (`spawn_agent_definition`, which also ensures the desktop is up),
  mailbox/column scripts, test runs and cron scripts — via
  `Sessions::display_number`, which returns None unless `HERDR_WEB_DESKTOP` is
  set (dev outside the container keeps the host DISPLAY). Interactive shells
  additionally run `webui display` from `/etc/bashrc` (keyed on
  `HERDR_WORKSPACE_ID`), which re-exports the same value and self-heals the
  desktop; agent panes trigger the same ensure detached on pane open.
  forge's VNC widget
  (`WS /api/desktop/vnc`, `FORGE_DESKTOP_ALLOW_HOSTS=127.0.0.1`) connects
  straight to `127.0.0.1:5900+N` — the viewer scales the desktop to the pane
  (`scale="fit"`); client-driven X resizing (SetDesktopSize) is not part of
  forge's protocol v1. `desktop-watch <N>` (`wmctrl` poll) makes the bridge
  create-or-focus a desktop pane and publish `ui.open_desktop` when a window
  appears.
- **Preview proxy** = `bridge/src/preview.rs`, mounted at `/preview/{*target}`
  on the bridge itself: fetch with target's Host → strip `X-Frame-Options`/CSP,
  rewrite URLs. Auth: iframe subresources can't carry a Bearer token, so the
  frontend `POST`s `/api/preview/session` right after login, which mints an
  `HttpOnly; Path=/preview` cookie the handler validates in-line. SSRF guard:
  DNS-resolved + pinned; link-local/metadata always blocked; loopback/RFC1918
  allowed unless `PREVIEW_ALLOW_PRIVATE=0`.
- Credentials from compose env (`FORGE_AUTH_USERS`; the entrypoint mints an
  ephemeral `FORGE_JWT_SECRET` when unset so the container never runs open,
  and syncs a plaintext first secret to the overseer OS password);
  `HERDR_WEB_DESKTOP`/`HERDR_WEB_PREVIEW` toggle the desktop/web pane buttons
  via `/api/bridge/info`.
- **Cloudflare tunnel:** `TUNNEL_MODE` — `temp` (default, TryCloudflare),
  `token` (permanent; `TUNNEL_TOKEN` persisted 0600 to
  `~/.webui/cloudflared/token`; optional `TUNNEL_HOSTNAME`), `off`.
  `docker/cloudflared-tunnel.sh` writes the public URL to
  `~/.webui/cloudflared/url`, served as `tunnelUrl` on `/api/bridge/info` and
  shown as a topbar globe link. Terminal + VNC WebSockets and the `/api/ws`
  event socket all work through the tunnel (WS chosen over GET-SSE because
  quick tunnels buffer GET streams).
- **Docker in the container:** engine baked in; `DOCKER_MODE` = `dind`
  (default, `privileged: true`) | `sysbox` | `dood` | `off`, via
  `docker/docker-daemon.sh`. overseer is in the `docker` group; dood remaps
  the socket gid in the entrypoint. Compose-level bits can't be flipped by
  env — match the commented compose stanza to `DOCKER_MODE`.
- **Production deploy** (`deploy/`, justfile `deploy-*` recipes): prebuilt
  image from GHCR (the `build-push` jobs at the bottom of
  `.github/workflows/ci.yml` — they check forge out as a second build context
  and only run once every gate job in that file is green) run from an
  install dir (default `~/.local/share/aciddog/deploy`) holding the prod compose +
  secrets `.env` + a standalone justfile; `deploy/deploy.py` (uv, stdlib)
  does scaffold/validate/compose and, on the host machine,
  `remote-install` (endpoint download + pair + startup). The endpoint bin
  dir also ships a Windows exe (`windows-x86_64/`, zigbuilt) served by the
  same pairing-code-gated route.
- **Self-update** (`bridge/src/selfupdate/`, Settings → Update, `aciddog
  update`, the sibling `aciddog-updater` crate): aciddog updating the aciddog
  it is running as. Two mechanisms, one run model
  (`UpdateRuns`, testrunner-shaped: cursor output on `update_output`, history
  in `cfg.update.dir/runs.json`) and one audit trail (actor = a logged-in user
  or a Global-scoped agent capability; summary mailed to the user inbox).
  - **Phase 1, binary hot-swap** (`selfupdate/binaries.rs`): `just forge-sync`
    → forge packages → `pnpm build` (the SPA is *embedded* in the bridge, so
    this is not optional) → `cargo build --release` for the nine binaries the
    Dockerfile ships → stage into
    `~/.local/share/aciddog/bin/sets/<run>/` → smoke each → flip the `current`
    symlink. That dir is prepended to `PATH` by `docker/entrypoint.sh`, so it
    shadows the image's `/usr/local/bin` for supervisord, agents and shells
    alike — deliberately NOT `~/.local/bin`, which is the npm/harness prefix.
    Builds run from a clean checkout (`ACIDDOG_SELFUPDATE_SOURCE`, default
    `<workspaces>/aciddog/aciddog`); a dirty tree is refused, and
    `just forge-check` runs *last* so a shared forge checkout moving under a
    concurrent build is reported rather than shipped.
  - **The restart is not the bridge's to do.** `supervisorctl restart bridge`
    kills the process serving the call, so the bridge persists a handoff
    record and execs `docker/selfupdate-helper.sh` detached; the helper
    restarts `taskd` + `bridge` over supervisord's control socket, waits for
    `/api/health`, and on a deadline miss flips `current` back to `previous`
    and restarts again. The helper is shipped by the image and never
    hot-swapped — it is what recovers from a bad hot-swap. `supervisord.conf`
    gained `[unix_http_server]`/`[rpcinterface]`/`[supervisorctl]` for this;
    without them `supervisorctl` had no server at all.
  - **Phase 2, container swap** (`selfupdate/updater.rs` + the
    `aciddog-updater` crate): the host docker socket is **never** mounted into
    this container (agents run here with `--dangerously-skip-permissions` and
    that socket is root on the host — asserted by a test over
    `deploy/docker-compose.yml`). A tiny sidecar in the same compose project
    holds it and exposes exactly `status/stage/swap/confirm/rollback` over a
    shared unix socket, gated on an `admin.token` **and** a repository
    allowlist (`aciddog-updater/src/refs.rs` — running an arbitrary image as
    root on the host *is* root on the host). The bridge preflights a candidate
    in the **inner** docker daemon (boot it, `/api/health`, supervisord lists
    taskd RUNNING, `aciddog task info` through its own bridge), the updater
    refuses to swap anything that did not pass, writes the pin into the deploy
    `.env` (`<tag>@sha256:…`, a legal reference the existing
    `${ACIDDOG_IMAGE}:${ACIDDOG_IMAGE_TAG}` template composes correctly) and
    recreates **only** `aciddog-web` (`--no-deps`, or it would recreate itself
    mid-swap). The new bridge self-verifies on boot and confirms; no
    confirmation inside the persisted deadline and the updater restores the
    previous pin unattended.
  - **Drain**: a swap pauses ticket pickup (`UpdateRuns::is_draining`) and
    parks dispatches on disk, replayed by the next bridge
    (`selfupdate::defer_dispatch`/`replay_deferred`) — the daemon emits each
    entry event once, so anything dropped in the swap window is dropped for
    good.
  - Routes `/api/update/{status,runs,output,run,stage,confirm,rollback}` are
    classified `Global` in `routes/policy.rs`: a workspace-scoped agent token
    gets 403, a Global-scoped one drives an update end-to-end.
- **Files panes** (`src/components/FileBrowser.tsx`): fs/git endpoints on the
  bridge (`bridge/src/files.rs` → `/api/fs/{list,read,write}`,
  `/api/git/{status,diff}`; `git` shelled out) back a lazy tree + CodeMirror
  viewer with All-files and Git-diff modes. Paths are canonicalised and
  confined to `HERDR_WEB_FS_ROOT` (default `$HOME`); workspace roots and
  workspace-scope deploys use the same confinement (`files::resolve`).
  The same component is the sidebar's **Files** subnav entry (above the repo
  entries), rendered by App.tsx as a `.main-body.is-index` sub-page rooted at
  `Workspace.root` — `keyed` on the root *string*, whose value equality keeps
  a background `state_changed` refetch from re-rooting the tree and dropping
  the open file. Read-only, and the tree
  shows the root as it is on disk (nested repo checkouts and `.tree/`
  worktrees included); repo concepts — checkout selector, branch strip,
  worktree/fetch/pull actions, code review — stay in `RepoView.tsx`.
- **Dashboard** (`src/components/Dashboard.tsx`): the app-global landing
  screen — `App.tsx`'s `appView` signal (`'dashboard' | 'workspace'`, default
  `'dashboard'`) is the first *scope* above `workspaceView`, and `selectView()`
  is the single place that leaves it, so no navigation call site can miss it.
  Both scopes stay mounted (the tab strip and per-tab PaneGrids hide with
  `display:none`, so terminal WebSockets / VNC / iframes survive the visit —
  the Settings-overlay trick). The sidebar entry sits above the Workspaces head
  and does **not** change `activeWorkspaceId`; `session.ts`'s
  default-workspace selection is untouched, the dashboard just renders over it.
  Cards: **Agents** (live `aciddog-run` sessions, not daemon-registered agents:
  registration misses chat/mail-worker/unregistered ones), **Tasks**,
  **Resources** (below) and one
  per subscription usage report. The kanban model has no status enum, so
  "running tasks" is modelled as *active* = not in the board's done column,
  with mutually exclusive blocked/queued/working/waiting chips (that priority
  order, so they sum to active) and a separate done count. Read-only; rows
  click through into the workspace surface that owns the detail.
  Backend `bridge/src/overview.rs` → `GET /api/overview`: one
  `runner_sessions_all()` shell-out mapped to workspaces by canonicalised cwd
  prefix (longest root wins — `<ws>/<repo>/.tree/<wt>` belongs to `<ws>`), plus
  `board.list`/`column.list`/`task.list`/`agent.list` bucketed in Rust (no
  daemon change; all four accept the unscoped form). taskd down =
  `{"available": false, "boards": []}` and **HTTP 200** — the dashboard must
  render when the daemon is off. **No read on this route returns an error**, so
  a `?` in `overview.rs` is a bug by construction: each block degrades on its
  own. The agents block is one too (`{"available", "sessions", "unavailable"}`,
  not a bare list) — a missing or wedged `aciddog-run` used to `?` out and take
  the Tasks, Resources and subscription cards with it, and an empty list is a
  real answer that the card must not confuse with "we could not ask".
  Frontend state is `src/state/overview.ts`
  (module singleton, pure derivations unit-tested); it rides the **existing**
  event socket (session.ts forwards `state_changed`/`agent_state`/
  `task_changed`) plus a 30 s interval, and only while the component is
  mounted — `start()`/`stop()` from its `onMount`/`onCleanup`, so the shell-out
  never runs for users who stay in a workspace. Subscription usage reuses the
  shared `src/state/subman.ts` store (no new backend, same 5-minute cadence as
  the topbar pill). Agent-state → badge tone lives in `src/state/agentBadge.ts`,
  shared by session.ts, taskman.ts and the dashboard (it can't live in either
  store — session.ts imports taskman.ts).
  - **Machine resources** (`bridge/src/overview/resources.rs`, the `resources`
    block of the same `/api/overview` — deliberately not a new route, which
    would force a fresh fail-closed classification in `routes/policy.rs` for
    the same data). CPU / memory / one bar per **filesystem**, instantaneous
    only (there is no metrics store, so no history and no sparklines). Four
    things make the numbers wrong and each is load-bearing:
    - **A CPU percentage is a delta.** `/proc/stat` and cgroup `cpu.stat` are
      monotonic counters, so the predecessor sample is cached in `AppState`
      (`CpuTracker`, `Arc<Mutex<…>>`) rather than slept for in the handler or
      taken by a background sampler — a sampler would poll for users sitting
      in a workspace, which is exactly the discipline `start()`/`stop()`
      buys. First poll reports CPU **unavailable**, never 0 % (an idle machine
      and an unmeasured one are different claims); a predecessor older than
      10 min re-baselines, one younger than 1 s replays the last percentage.
    - **The basis is chosen and published.** No cgroup limit (`memory.max` /
      `cpu.max` = `max`, this deployment) → the host figures, `MemTotal -
      MemAvailable` over `MemTotal`; limit set → the cgroup's own
      `memory.current - inactive_file` over the limit. The two differ ~3x
      here, so `scope: "host" | "container"` rides on the wire and is rendered
      per bar. `memory.current / MemTotal` is the plausible wrong answer this
      avoids.
    - **Mount points are not filesystems.** `/proc/self/mountinfo` +
      `statvfs(2)` directly (no `df` shell-out — GNU df's kept representative
      here is the bind-mounted *file* `/usr/bin/docker-init`). Dedupe on the
      statvfs fingerprint `(f_blocks, f_frsize, f_files)`, **not** the device
      id: `/` is an overlay with a device id of its own whose upperdir sits on
      the same btrfs as `/home/overseer`, so a device-id dedupe still emits
      `/` as a second full-size row. Label preference is the mount that
      *contains* `cfg.workspaces_dir` (most specific ancestor — the config
      path is itself almost never a mount point) > `/` > shortest path.
    - **No `?` on any resource read.** Every read degrades to that one metric
      absent with a reason string; an unreadable `/proc`, cgroup v1 or a
      non-Linux host must not 500 the route or blank the Agents and Tasks
      cards. Parsers and the delta maths take text/numbers as parameters and
      are unit-tested without touching the real filesystem.
    Frontend derivations (`resourceBars`/`resourceScopeBadge`/`resourceHints`,
    byte and core formatting) live in `src/state/overview.ts` with the others;
    the card has no `Stat` headline because the obvious candidate is already
    its first bar.
- **Settings** (`src/components/Settings.tsx`, topbar gear → full-screen
  `.view-layer` over the workspace view, which stays mounted): the package
  manager, backed by `aciddog-pkg` (`bridge/src/pkg.rs` → `/api/pkg/*`; read
  commands use the CLI's `--json` mode and pass output through, mutations
  return a sanitized text tail — except harness install/update, which run as
  background jobs: POST returns `{job}` and clients poll
  `/api/pkg/harness/job?id=` until done/error, so no response outlives a
  fronting proxy like the Cloudflare tunnel edge ~100s cut). Panels: Packages
  (`src/components/pkg/PackagesPanel.tsx`), Harnesses (install/update the
  agent CLIs), Repositories, and Subscriptions. **Package targets** (settings
  precedence Global < Subscription < Workspace):
  - Global = `--scope user`;
  - Subscription = `--scope sub --harness <claude|codex> --account <a>`
    (`pkg::SUB_HARNESSES` — only the subman-isolatable harnesses; the pair's
    overlay dir is a fake $HOME that `subman materialize` unions into that
    account's sessions; `resolve_target` 400s unknown accounts via
    `subman::account_exists`; `GET /api/pkg/subs` lists pairs);
  - Workspace = `--scope project` with cwd = the deploy root (workspace
    root, a repo checkout, or a worktree). **Workspace installs are
    declarative**: `package "<name>" { repo? version? into? worktrees?
    git_exclude? }` blocks in workspace.wcl (`workspace_store::PackageDecl`,
    on the snapshot as `Workspace.packages`), converged by
    `bridge/src/pkg_sync.rs` running `aciddog-pkg sync` per deploy root
    (`into` targets a repo checkout; `worktrees = true` also covers each of
    its worktrees, incl. fire-and-forget on worktree creation) — at boot
    (detached reconcile; kill-switch `HERDR_WEB_PKG_AUTOSYNC=0`), inline on
    `POST /api/workspace/package/add|remove`, and on
    `POST /api/workspace/packages/sync`; outcomes ride on the snapshot's
    `Workspace.pkg_sync`. Project-scope deploys inside a git checkout add
    their paths to the repo's common-dir `info/exclude` (opt out per decl
    with `git_exclude = false`).
  **Package authoring** (`bridge/src/pkgdraft.rs` → `/api/pkg/draft/*`;
  UI `pkg/PackageAuthoring.tsx` + `DraftNewModal`/`DraftPushModal`, the
  editable `CodeEdit` CodeMirror variant in `FileBrowser.tsx`): one
  bridge-managed writable checkout per configured package repo
  (`cfg.pkg_drafts_dir`, default `~/.local/share/aciddog-web/pkg-drafts`,
  override `HERDR_WEB_PKG_DRAFTS_DIR`), cloned/fetched with the repo's
  pkgcred credential. Routes: repos (status: cloned/dirty/ahead/behind/
  url_mismatch), ensure, reset, tree (`aciddog-pkg repo inspect` + root),
  file GET/POST (draft-confined — NEVER `/api/fs/*`, fs_root may exclude
  drafts; manifest saves lint), delete, package/new + item/add (the
  authoring CLI: `repo add-package`, `package add <kind>`), and push:
  `package publish` (lint, per-package version bumps + repo tag when the
  repo uses semver tags, commit, push) followed by an update fan-out to
  user scope, every sub pair, declarative workspaces (sync_workspace —
  never under pkg_lock) and imperative project lockfiles, reported as
  per-target rows. Draft mutations serialize on `git_locks.repo(draft)`;
  behind drafts 400 on push (reset is the escape hatch — no merge flow).
  **Drift + promote**: `GET /api/pkg/status` (read, per target) reports
  locally modified/added/deleted deployed files with package-source
  mappings; `POST /api/pkg/promote` pushes them back to the package's
  source repo (commit + version bump + tag + push + re-lock; optional
  gitcred `credential` injected env-only via `CredEnv::as_env_pairs`). UI:
  "modified · N" badges + `pkg/PromoteModal.tsx`.
  **Private package repos**: the Repositories add form takes an optional
  gitcred credential; `bridge/src/pkgcred.rs` persists the repo→credential
  assignment (`<gitcred_dir>/pkg-repos.json`, names/urls only, no secrets)
  and every network-touching pkg invocation injects per-URL command-scope
  `credential.<url>.helper` git config via env (multiple credentials
  coexist; unassigned repos keep ambient auth; https only — the CLI runs
  with GIT_TERMINAL_PROMPT=0 so nothing ever prompts). Safety: allowlisted
  harness names, kebab-case/spec regexes (no leading `-`), https-only or
  fs_root-confined repo urls, one global `pkg_lock` mutex serializing
  mutations, timeout `HERDR_WEB_PKG_TIMEOUT_SECS` (default 300s).
- **Workspace git repos + worktrees**: repos persist as `repo "<name>" { url
  credential }` blocks in `workspace.wcl` (`workspace_store::RepoDef`, ride in
  the state snapshot on `Workspace.repos`) with the checkout at
  `<workspace root>/<name>` and worktrees at `<name>/.tree/<wt>` (excluded via
  the git common-dir's `info/exclude`, branched off the detected default
  branch). `bridge/src/gitrepo.rs` → `/api/repo/*` (list/add/remove/info/
  fetch/pull/worktree create+delete/worktree sweep): git shelled out with
  per-repo async locks; deletes refuse while agent sessions run
  inside (cwd-prefix check). The wcl-rewrite lock that used to live beside
  them is gone — #39 moved that serialization into
  `workspace_store::mutate`, where it is per workspace root and covers
  **every** writer of `workspace.wcl` (all eight kinds' saves *and*
  `write_identity`) instead of the three handlers in this file that
  remembered to take it.
  **The orphan sweep** (`gitrepo::sweep_orphan_worktrees`, exposed as
  `POST /api/repo/worktree/sweep` + `aciddog repo worktree sweep --repo <n>
  [--dry-run]`, and converged automatically by `spawn_orphan_sweeper` every
  10 min) is the floor under the reviewer's "clean up the worktree" prose:
  nothing else in the bridge has ever removed a ticket worktree, and deleting
  a card cannot repair it either — `task.deleted` carries `{task_id}` only,
  and the record holding `repository`/`worktree` is already gone, so a
  delete-time hook provably cannot find the checkout. Hence a *reconciling*
  sweep. It reaps only what is provably safe — name matches
  `^t-[0-9a-f]{12}$`, **no** task anywhere claims it (the task list is
  unscoped on purpose: a sibling board's live card would look orphaned to a
  board-scoped one, and Done cards still own their worktrees), branch is an
  ancestor of the default branch, tree clean — plus a liveness guard
  (`sessions_under` + the bridge's own cwd). Anything failing merged/clean is
  left completely alone and reported as **one** board card in `Backlog`
  (never Ready — it binds triage), deduped by re-deriving from the board every
  tick against the marker title `orphan worktree <name> needs manual cleanup
  (<repo>)` — no local state, no timestamp in the marker, or a 10-minute loop
  files 144 cards a day. Two traps the name rule exists for: `.tree/forge` is
  a *separate clone of another repo* living inside `.tree/` and invisible to
  `git worktree list`, and hand-made worktrees take any kebab-case slug. A
  task list that cannot be fetched means **reap nothing**, never reap
  everything — and so does a session list that cannot be fetched, since an
  empty busy set reads as "nobody is working anywhere"; ticks are skipped
  while `updates.is_draining()` or the taskd connection is down, and a no-op
  tick logs nothing.
  `bridge/src/gitcred.rs` → `/api/gitcred/*`:
  named credentials (ssh_key | user_pass | github_token) stored subman-style
  (0700 dirs, 0600 `meta.json`+`secret`, flock); repos reference one by name
  and auth is injected per git invocation via env only — `GIT_SSH_COMMAND -i
  <store path>` or `GIT_ASKPASS`+`ACIDDOG_GIT_{USERNAME,PASSWORD}` with
  `-c credential.helper=`; no credential = ambient agent/helpers;
  `GIT_TERMINAL_PROMPT=0` everywhere; secrets never in argv/URLs/WCL/logs.
  **The sessions get them too**: `gitrepo::workspace_cred_env` turns the
  workspace's repo blocks into env (from the cached `Workspace.repos` plus
  `Sessions.gitcred_dir`, behind `Sessions::workspace_git_env`) injected by
  *every* workspace-scoped spawn path — `spawn_agent_definition` (headless
  agents), `PtySession::spawn` via `Sessions::open_pane` (agent panes and
  plain terminals), and the four `/bin/sh -c` script paths:
  `taskman::run_script_on_task` (column scripts),
  `routes::agents::run_script_mailbox` (mailbox scripts), `cron::run_script`
  (which takes the pairs as a parameter built by `cron::execute`, keeping its
  AppState-free test seam) and `testrunner::host_command` (test runs, injected
  before the definition's own `env` so an explicit pair still wins) — so the
  `git fetch/pull/push` an agent, a human, a cron job or a suite runs *inside*
  a workspace authenticates like the bridge's own clone does. The script and
  cron paths run in the workspace root rather than a checkout, but env is
  inherited, so `cd <repo> && git push` is covered. Shape: per-URL
  `credential.<url>.helper` command config as
  `GIT_CONFIG_COUNT`/`_KEY_n`/`_VALUE_n` (the shared builder is
  `gitcred::git_config_env`, also behind `pkgcred::git_env` — each caller
  passes its own var prefix, `ACIDDOG_WS_GIT_*` here, because
  `GIT_CONFIG_COUNT` is one global slot per process and two sets must never
  meet in one child).
  **The count and its pairs are one atomic unit, and the guard that keeps them
  so is `aciddog_common::gitconfig`** (shared with aciddog-run, which needs the
  same rule when the bridge is not the harness's parent). git refuses *every*
  invocation — `error: missing config key GIT_CONFIG_KEY_1`, before doing any
  work — when `GIT_CONFIG_COUNT` names a pair that is not there, so a truncated
  set is strictly worse than no set: with none the child falls back to ambient
  auth and git still works. An **over**-count is fatal, an **under**-count is
  harmless (measured, git 2.54.0 — the table is in the module header), so the
  guard clamps `COUNT` down to the largest contiguous `KEY_n`+`VALUE_n` prefix,
  and wipes the count/pair vars entirely when that prefix is empty. A
  well-formed set — and a harmless tail past the count — is passed through
  byte-for-byte.
  It runs over the **effective** child env (inherited ∪ applied), never over
  the vector the builder returned: that vector is provably atomic, and it was
  an *inherited fragment* that cost one session every git command
  (t-51e53d5a3f64). Every spawner therefore guards last, after the pairs are
  on the command — and since #40 "last" is the **type's** job, not a comment's:
  the guard *consumes* the builder and hands back an
  `aciddog_common::gitconfig::Sealed`, which has no `env` left to call, so a
  pair applied after the guard is a compile error. The bridge's binding of that
  rule to its own two builders is `gitcred::seal` over `gitcred::GuardEnv` —
  a **local** trait, because both `gitconfig::CommandEnv` and the two builders
  are foreign here and the orphan rule forbids the direct impl (aciddog-run met
  the same wall in #38 and answered it with a newtype; with two builders a
  local trait plus one generic adapter is cheaper, and it leaves every caller
  naming the builder it actually holds). `portable_pty::CommandBuilder`'s
  `iter_full_env_as_str` **is** the effective env; a tokio `Command` carries
  only deltas, so `Command::get_envs` is overlaid on `std::env::vars`
  (`gitcred::effective_git_config`). `workspace_spawn::ChildCommand` takes
  `GuardEnv` as a supertrait and adds only a working directory, so the six
  workspace children describe their environment once for the module and the
  guard both. **#41 deleted the un-sealed entry points**
  (`gitcred::guard_pty_env`/`guard_command_env`, which took a `&mut` builder and
  left it mutable afterwards), so `gitcred::seal` is the only guard there is —
  and `aciddog_common::gitconfig` now exposes only the *read* half: `inspect`,
  `protocol_vars` and `Repair`'s `declared`/`kept`/`keys` answer "would git
  refuse this env?", while `Repair`'s `set`/`remove` are private, so the six
  lines that *apply* a repair cannot be hand-copied a fourth time. The two
  streamed spawners — `workspace_spawn::run_process` and its self-update alias
  `testrunner::run_host_process` — take
  `gitcred::Sealed<tokio::process::Command>` in their signatures, which is what
  makes "a new spawn site cannot be written that spawns without sealing" true of
  the streamed path and not only the collected one: handing either a bare
  builder is `E0308: expected Sealed<Command>, found Command`, and the
  `spawn_with` that opens the seal lives one line above the `spawn` itself.
  Naming the pairs a site injected is now the *injection*'s business —
  `gitconfig::log_injection` is called where the pairs go on
  (`WorkspaceEnv::child`, `pkg::run_bin_env`, `aciddog-run`'s
  `runner::pty::spawn`) rather than dragged to the guard as a log-only argument.
  **And so does every place the bridge runs git itself**, which is the half
  that inheritance hits hardest — and there are now **three** of them, not
  six. `bridge/src/git.rs` is the runner every bridge-run git goes through:
  callers name an `Op`, never an argv, and `git::build` applies the one
  baseline (prompt-disable, askpass removal, null stdin, timeout,
  `kill_on_drop`) and guards last. The four hand-built `Command`s it replaced
  — `gitrepo::git_repo` (clone/fetch/pull/push/status/worktree),
  `files::git` (the Files tab's status and branch diffs),
  `pkgdraft::repo::draft_git` and `selfupdate::binaries`' checkout probe —
  are gone, each having been missing a *different* setting; #14 built the
  module and #26/#27/#28 folded the rest in. Read git.rs's header before
  adding a git call anywhere: there is deliberately no escape hatch, and a
  new capability is a new `Op` plus its two lines in the exhaustive-match
  tripwire test. The other two are not git and cannot move here:
  `selfupdate::shell` (every build/install step of an update run — `just
  forge-sync` and `just forge-check` both fetch, but it runs `just`; it was
  the one site that went unguarded, and being inheritance-only is exactly why
  nothing on a clean machine ever showed it) and
  `pkg::run_bin_env` (the choke point for every aciddog-pkg/aciddog-subman/
  playwright/npm child — those CLIs run git of their own; subman reached it
  by way of #18, which deleted the forked runner in subman.rs that had
  silently omitted this call). None of them clears the set, and `CredEnv`'s
  own vars carry no `GIT_CONFIG_*`, so before the guard a malformed set in the
  bridge's environment would have cost the bridge every git operation it
  performs — and the bridge's `/proc/PID/environ` is root-only, so that is
  precisely the risk the triage could never rule out. The test fixtures'
  `sh_git` helpers guard too: a truncated set in the *test runner's* env used
  to redden 18 suites and read as a code regression.
  A repair logs one `warn` with both counts and the config
  **key names only** — a `GIT_CONFIG_VALUE_n` for a helper expands the secret
  vars — and each injection logs one `debug` line, because a recurrence with no
  log line is why that ticket had no root cause. `CredEnv::as_env_pairs` builds
  a second, independent set and warns when it lands on a **longer** inherited
  one — the only case where entries are actually lost, since `COUNT` is one
  global slot and the inherited indices from the new count onwards stop being
  read. A silently ignored per-URL credential looks exactly like one that was
  never assigned; a warning on every ordinary spawn would just cry wolf.
  ssh keys can't ride there (`GIT_SSH_COMMAND` is one
  process-global var with no per-URL scoping), so they get a **generated
  per-workspace ssh_config** instead — `gitcred::ensure_workspace_ssh_config`
  writes `<gitcred_dir>/ssh/<workspace id>.config` (0600, dir 0700, the same
  atomic `write_private` as the secrets, key **paths** only) with one `Host`
  block per repo host naming its own `IdentityFile`, and
  `GIT_SSH_COMMAND = ssh -F <that file>`. Any number of keys therefore
  coexist, and a host no repo names keeps the human's *and the system's* own
  ssh config instead of being forced onto a workspace key. The file ends with
  `Host *` + `Include ~/.ssh/config` + `Include /etc/ssh/ssh_config` —
  **last** (ssh keeps the first value it obtains, so our blocks win) and
  **inside a `Host *` block** (a bare `Include` is scoped to the preceding
  `Host` and skipped for the rest) — because `-F` otherwise discards *both*
  the user and the system-wide config wholesale, and on this distro the
  system one is where crypto-policies and GSSAPI settings live. Block
  identity is the **hostname alone**, because that is what an ssh_config
  `Host` pattern matches and ssh *merges* two same-named blocks (first value
  wins per keyword, except `IdentityFile`, which is a list and appends). Repos
  agreeing on `(user, host, port)` *and* key share a block; when a hostname
  ends up carrying more than one, **every** repo on it moves to a
  `Host aciddog-<ws>-<repo>` alias with a `url.<alias url>.insteadOf` rewrite
  riding in the same `GIT_CONFIG_*` set. Leaving one block on the bare
  hostname is *not* safe: a system config using `Match final` (the Red Hat
  family ships one, and this project's own container is Fedora) makes ssh
  parse the whole file a **second** time with `HostName` resolved, so that
  block re-matches a connection that began at an alias and appends its key —
  key isolation silently lost, own key first so auth still succeeds and
  nothing looks wrong. With nothing named after the real host the second pass
  matches nothing; a hostname with a *single* block is fine, since it merely
  re-matches itself and ssh dedupes. Aliases are therefore confined to
  genuinely contested hostnames — the common one-repo-per-host case keeps its
  literal name and no rewrite (`gitrepo::ssh_blocks` owns all of this).
  Regenerated on every env
  build, so the file always matches the env pointing at it — nothing else
  reads it. Credentials are fixed at spawn: a
  rotated credential reaches a session on its next spawn. Repos an agent
  clones itself, and repos with no `credential`, keep ambient auth — on an
  uncontested host such a clone still picks up that host's block, but on a
  contested one nothing is named after the real host, so it falls through to
  ambient auth rather than silently getting one of the two keys.
  Branch review diffs live in files.rs: `/api/git/branch_status` +
  `/api/git/branch_diff` (working tree vs merge-base with the default branch,
  untracked included). Headless agent spawns take `repo`/`worktree`/
  `new_worktree` (`routes.rs` → `gitrepo::resolve_spawn_dir`, cwd = the
  checkout). Frontend: sidebar subnav lists `workspace.repos` + an inline
  clone form; `RepoView.tsx` (checkout selector, All files/Diff toggle, diff
  base vs HEAD / vs default, branch strip, worktree + fetch/pull actions)
  reuses FileBrowser's exported `TreeDir`/`CodeView`/`GitList`/`DiffView`;
  Settings → Accounts → Git credentials (`gitcred/GitCredentialsPanel.tsx`);
  WorkspaceAgents' spawn picker targets root/main/worktree/new-worktree and
  instance rows carry a cwd-derived location chip. Repository task cards
  reserve `worktree = <task id>` in daemon state; pickup lazily creates/reuses
  `<repo>/.tree/<worktree>`. Agent definitions default `task_worktree = true`;
  merge/review definitions can set it false to ensure the task worktree exists
  but launch from the repo's main checkout instead.
- **Subscriptions** (Settings → Accounts): AI subscription accounts, backed by
  `aciddog-subman` (`bridge/src/subman.rs` → `/api/subman/*`; same
  shell-out/validator/lock pattern as pkg.rs, `HERDR_WEB_SUBMAN_BIN`
  override, own `subman_lock`). Providers claude/copilot/openai/zai;
  switching swaps the harness's credential files in place. **Multi-harness:**
  a subscription can be enabled for every harness that supports its
  provider's OAuth (`HARNESSES_FOR_PROVIDER` in bridge subman.rs + types.ts,
  mirroring subman's capability map; per-account toggle chips in the panel →
  `POST /api/subman/harnesses`); agent-def subscription refs are
  provider-qualified (`claude/work`, legacy bare names still accepted when
  unambiguous) and running harnesses keep tokens in sync via aciddog-run's
  file watcher + `subman sync` (freshest wins). Interactive OAuth
  logins open a terminal pane running `aciddog-subman login <provider>`
  (`OpenPane.subman_login`; the panel refetches when a `login: <provider>`
  pane exits); zai's API key goes over `POST /api/subman/login_key`, piped to
  the CLI's stdin. Usage (per-window used-% from the providers' unofficial
  endpoints) renders as bars in the panel and as the topbar **usage pill**
  (`src/components/subman/UsagePill.tsx`, fed by the shared
  `src/state/subman.ts` store — one fetch, 5-minute client-side interval).
- **Per-workspace task boards** (`src/components/taskman/`): each workspace
  gets kanban **Boards** and a **Mail** sub-page (sidebar subnav; no
  top-level Tasks entry), backed by the **aciddog-task daemon** (sibling
  crate) through `bridge/src/taskman.rs` → `/api/task/*` (`?workspace=` on
  board/column/create calls; an explicit `board` id wins, else the bridge
  maps workspace → the daemon's `board` param). **Multi-board:** a workspace
  has one *default* board (id == workspace id, lazily created, named "Main")
  plus extra boards (`b-…` ids; `/api/task/boards` + `board/create|rename|
  delete`; created/renamed/deleted in workspace settings → Boards). Extra
  boards appear as `.subnav-child` items under the Board subnav entry;
  `taskman.setBoard` switches the store's active board. Columns are per-board;
  **the column a card sits in IS its status** and the *rightmost* column
  (highest `order`) is the done column — no status enum. Each column carries a
  `description` (rendered into agent prompts) and optional `transitions`
  (allowed destination column ids; null = the adjacent columns) enforced by
  the daemon for every move — the UI greys illegal drop targets during drag
  (`allowedTransitions`/`doneColumnId` helpers in `state/taskman.ts`). A card
  entering a column launches its mutually-exclusive **agent or script
  binding** (`Column.agent` / `Column.script`): the daemon clears the assignee
  and stamps `column_agent` / `column_script` on `task.moved`/`task.created`/
  `task.dequeued`; the bridge dispatch worker launches agents or runs workspace
  `script "name" { command timeout? }` definitions via `/bin/sh -c` in the
  ticket worktree. Scripts receive `ACIDDOG_TASK_WORKSPACE`/`TASK`/`SOCKET`,
  must move/queue/block the card, and otherwise append output then block it.
  The same worker **reaps ticket agents**: a `task.moved` into the board's
  rightmost column stops every online instance whose daemon-side
  `Agent.task` names that ticket (`taskman::reap_ticket_agents` →
  `aciddog-run stop`). `Agent.task` is stamped once at registration for
  `AgentSpawnPurpose::Ticket` spawns only, so a definition's long-lived
  mailbox agent is never touched; nothing else stops per-ticket instances, so
  without this they linger at a permission prompt and the topbar notification
  bell reports finished tickets forever. A done column that *binds* an agent
  is skipped — the same move is about to spawn that instance.
  The **WIP limit**
  (`Column.max_tasks`) queues overflow entries instead of rejecting:
  `Task.queued_at` set, no dispatch, dequeued FIFO when a slot frees. Cards
  expose their stable short `t-<12 hex>` task id and optional repository
  worktree assignment. Tasks also carry `blocked` (+reason) and `questions`
  (agent-asked, answered in
  `QuestionsModal.tsx` via `POST /api/task/questions/answer`; asking
  auto-blocks, answering the last question unblocks + system-mails the
  assigned agent; `POST /api/task/unblock` clears reason-only blocks).
  `POST /api/task/reassign`
  moves a task (+subtasks) to another board's first column, unassigned —
  target `board` id or `workspace` (its default board); agents are
  workspace-scoped, so any sibling board shares them. Workspace close
  cascades `workspace.delete` (all boards); boards are lazily created from the
  **default columns** (`/api/task/defaults`, edited in Settings → Tasks →
  `TaskDefaultsPanel`). Workspace agents spawned headless register with the
  daemon as (name, workspace) via `--task-agent` + `ACIDDOG_TASK_WORKSPACE`
  and are assignable from `TaskDetail` (board-scoped agent list). The bridge
  is a socket *client*: short-lived NDJSON JSON-RPC connection per HTTP call
  (`HERDR_WEB_TASKD_SOCK`, default the daemon's own socket convention), plus a
  long-lived subscriber re-publishing daemon change events on the bus as
  `task_changed {kind, seq}` (`{kind:"daemon", available}` on connect/drop).
  Daemon not running = 503 `taskd_unavailable`; the UI shows an offline hint,
  never an error banner. Frontend: `src/state/taskman.ts` (module singleton
  like subman.ts; `setWorkspace` driven by an App.tsx effect on
  `activeWorkspaceId`; debounced kind-scoped refetch; `agentsFor`/
  `unreadForWorkspace` derive per-workspace agents and the sidebar Mail
  badge from `/api/task/agents` + the user inbox), `src/state/taskDrag.ts`
  (card drag, paneDrag.ts pattern; **no optimistic move** — POST
  `/api/task/move`, events reconcile). The **workspace settings page**
  (sidebar cog → `WorkspaceSettings.tsx`) holds rename, the board-columns
  editor, repos and agent-definition CRUD; `WorkspaceAgents.tsx` keeps
  instance spawn/attach/stop. Mutations POST through `client.ts` task
  helpers; the bridge stamps `from`/`author` = `user` on mail/worklog writes.
  The topbar **notification bell** (`components/NotificationBell.tsx`) derives
  its entries live from that same store — unread user mail, blocked/error
  agents, cards asking questions or assigned to the user — so there is no
  server-side "read" state to clear for most of them. Its `×`/Clear all
  therefore hide locally, by entry key, in `state/notifDismiss.ts`
  (localStorage, capped); a key is dropped again once its condition stops
  holding, so the same condition recurring notifies afresh, and a key whose
  subject isn't currently loaded is kept rather than judged (that is what
  makes a dismissal survive a reload or a board switch). Mail is the
  exception: dismissing it also `ackUser`s, so the sidebar badge agrees.
- **Workspace test runner** (sidebar → Tests): long-running suites (e2e/UI
  runs) not tied to a task, declared as `test "<name>" { command repo? dir?
  timeout? env? }` blocks in
  workspace.wcl (`workspace_store::TestDef`, on the snapshot as
  `Workspace.tests`; CRUD `POST /api/workspace/test_def/save|delete` +
  settings section `workspace-settings/TestDefsSection.tsx`). The engine is
  `bridge/src/testrunner.rs` (`AppState.tests`): `POST /api/test/run` (one
  active run per definition, 409 otherwise; distinct tests run concurrently),
  `/api/test/cancel`, `GET /api/test/runs`, and cursor-based
  `GET /api/test/output` replay. Runs execute `/bin/sh -c <command>` in
  the repo's *main checkout* (`gitrepo::resolve_spawn_dir`; `dir` confined
  below it), own process group (cancel/timeout SIGKILLs the whole recipe
  tree), `ACIDDOG_TEST_{WORKSPACE,NAME,RUN}` + `env` pairs exported.
  Output streams as `test_output` bus events (byte-cursor
  chunks, ~100 ms flush) with `test_changed` on status transitions; run
  history (status, duration, bounded 32k-char tail) persists as atomic JSON
  per workspace under `cfg.test_runs_dir` (default
  `~/.local/share/aciddog-web/test-runs`, override
  `HERDR_WEB_TEST_RUNS_DIR`) — a run in flight at bridge shutdown surfaces as
  `error` on boot. Frontend: `src/state/tests.ts` (taskman-pattern singleton;
  contiguous-append with gap-refetch, 512 KiB client buffer, ANSI stripped),
  `src/components/tests/WorkspaceTests.tsx` (chatlogs-style two-pane: suite
  list, run-history strip, live log with pinned auto-scroll + 2 s cursor-poll
  belt-and-braces while running).
- **Workspace cron jobs** (`bridge/src/cron.rs`): scheduled automation
  declared as `cron "<name>" { schedule|every … script|mail{}|ticket{}
  enabled? }` blocks in workspace.wcl (`workspace_store::CronDef`, on the
  snapshot as `Workspace.crons`; CRUD `POST /api/workspace/cron_def/save|
  delete` + settings section `workspace-settings/CronDefsSection.tsx`).
  Exactly one trigger — `schedule` (in-house 5-field cron matcher, local
  time, numeric only, dom/dow OR rule) or `every` (`<n>m|h|d`) — and one
  action: **script** (a workspace ScriptDef run standalone in the workspace
  root, the mailbox-script model — `ACIDDOG_TASK_{WORKSPACE,SOCKET}` +
  `ACIDDOG_CRON_NAME`, exit 0 = success), **mail** (`webhook::
  send_system_mail`, `from: "system"`, `to` = `user` or a definition name
  resolved at fire time) or **ticket** (`task.create`; `board` defaults to
  the workspace's default board). The scheduler (`spawn_scheduler` in
  main.rs) ticks each wall-clock minute and re-reads every workspace.wcl, so
  WCL edits apply live; missed minutes skip (no catch-up), `every` anchors
  when first seen and resets on restart, and `AppState.crons`
  (`CronRuntime`) guards double-fires/overlap — `POST /api/cron/run` (CLI
  `aciddog cron run`, UI Run button) fires synchronously, ignoring
  `enabled`, 409 while running. Last-run outcomes are live snapshot state
  (`Workspace.cron_runs`, the pkg_sync pattern; reset on restart).
- **web↔agent channel** (bridge is the daemon): `bridge/src/agent.rs` listens
  on `~/.webui/agent.sock`; the **`webui` CLI** (`bridge/src/bin/webui.rs`)
  sends commands — `webui open <url>` → loopback-hosted urls (localhost/
  127/8/::1/0.0.0.0) open/reuse a web pane in the caller's workspace
  (`HERDR_WORKSPACE_ID`) with a `ui.open_url` focus hint; **anything else
  broadcasts `ui.open_external`** and the user's own browser opens it in a
  new tab (`window.open`; popup-blocked → clickable `.main-external` banner
  in App.tsx) — the preview proxy breaks OAuth/frame-hostile sites;
  `webui display` ensures the workspace desktop and prints `:N`.
  `webui` is also the default browser (`xdg-open` shim + `$BROWSER`).
  Claude OAuth authorize URLs with a localhost `redirect_uri` are rewritten
  to the paste-code callback and `webui open` exits 1 (`rewrite_claude_oauth`
  in webui.rs) — the "failed" launch pushes Claude Code into its manual
  paste-code login flow, which reuses the same PKCE state as the opened tab.
  **Image paste:** the UI's global paste handler `POST`s the image to
  `/api/agent/image` targeting the active terminal pane.

## Stack

- SolidJS + Vite + TypeScript + **pnpm** (the `@forge/*` deps are pnpm `link:`s
  into the sibling repo `../../forge` — it must be checked out next to this
  repo, **at the revision pinned in `../.forge-rev`**). Entry `src/index.tsx` →
  `src/App.tsx`.
- **Forge framework packages**: `@forge/tokens` (CSS tokens + `applyTheme`),
  `@forge/ui` (primitives — Button/Card/Input/… and the `.app-shell`/`.ftopbar`/
  `.fsidebar` class layer), `@forge/client` (auth/REST/WS), `@forge/term`
  (`<Terminal>`), `@forge/desktop` (`<VncViewer>`). Entry CSS order:
  fonts → tokens → base → ui → term → desktop → project `src/forge/custom.css`
  (the only file left in `src/forge/` — app-specific CSS lives there).
- Icons: `lucide-solid` (16px, 1.5px stroke, `currentColor`).
- Solid rules: never destructure props; `class`/`classList`; `<Show>`/`<For>`;
  inputs fire `onInput`. Dark by default; honor `prefers-color-scheme`.
- **Responsive — three tiers, not one**, two of them with a JS query
  (`src/state/mobile.ts`, whose header is the long version) and the widest
  CSS-only. **Compact, `useIsCompact()` / `@media (max-width: 1024px)`:
  a hamburger drawer replaces the `.fsidebar`, over an `.app-backdrop` that is
  what dismisses it on a tap outside.** That width is not aciddog's choice —
  forge's `console.css:811` takes `.fsidebar` out of the `.app-shell` grid
  there whether or not aciddog agrees, and it opens the drawer on
  `.app-shell.is-sidebar-open`, a hook nothing in `src/` has ever set (aciddog
  uses `.fsidebar.is-open`). While aciddog's drawer rules waited for 768px,
  769–1024 had an off-canvas sidebar and a `display: none` hamburger and no way
  to navigate at all (t-c5a6a6a215f9). **Phone, `useIsMobile()` /
  `@media (max-width: 768px)`:** additionally `PaneGrid` shows one pane at a
  time, chosen by a secondary `PaneTabs` row (`displayPaneId` in
  `state/session.ts`; hidden panes stay mounted so terminal WSs stay attached),
  dividers stop dragging, and the topbar sheds its buttons into
  `.fsidebar-footer`. Do not raise `MOBILE_QUERY` to 1024 to close a drawer
  bug — that takes side-by-side terminals off a 1024px laptop. Keep the drawer
  rules in the 1024 block and the phone-only rules in the 768 one; a second
  `(min-width: 769px)` copy of the drawer is the shape to avoid, because two
  definitions drift.
  **The third tier sits above both and is CSS-only — medium,
  `@media (max-width: 1200px)`:** the topbar sheds `.tunnel-host` and
  `.usage-pill-seg`, because with a tunnel link, the usage pill and two capped
  crumb names the bar's content minimum is 1191px and the *document*
  horizontally scrolled from 1025px to 1174px (t-39aca3f1ff06). It has **no JS
  query** — nothing renders differently, two labels are hidden — so do not add
  one, and do not fold the block into the 1024 or 768 ones. Both labels keep
  their text in a `title`; because `.usage-pill-seg` carried the only near-cap
  colour signal, `UsagePill.tsx` puts that tone on the pill (`is-warning` /
  `is-danger` from the tightest segment) and the band's CSS paints the
  surviving Gauge icon with it. Container clamps (`.ftopbar { min-width: 0 }`,
  grid-track knobs) are measured dead ends here — only the bar's *content*
  minimum moves the number.

## The forge revision pin (`.forge-rev`)

forge is reached by relative path only (pnpm `link:../../forge/packages/*`,
Cargo `path = "../../../forge/…"`, the Dockerfile's `forge` build context), so
**no dependency carries a revision**. `.forge-rev` at the monorepo root is the
single source of truth: the CI and Docker workflows check `wiltaylor/forge` out
at exactly that SHA instead of floating on its `main`, and because the file is
versioned, an old aciddog commit still names the forge tree that built it.

- `just forge-check` — fails if the sibling checkout is off the pin **or
  unguarded** (see below). It is the **first** step of `just check`, so the skew
  shows up here with the fix in the message rather than as `tsc` errors in an
  aciddog file (which is how t-8ed44f614cbb wasted a long triage). It reports
  the *shape* of the drift, not two bare SHAs: whether the checked-out commit
  was ever published (an unpushed commit made *in* the shared checkout, where
  `forge-bump` is not a legal move) or is simply not the pinned one, plus any
  local branch ahead of its upstream and any dirt in the working tree.
- `just forge-sync` — moves the sibling onto the pin, fetching it first (both
  real checkouts are shallow). **In the worktree pool every worktree shares one
  `.tree/forge`**, so this moves forge for everything running against it. forge
  gitignores `dist/`, so rebuild after: `pnpm install --filter "./packages/**"
  && pnpm --filter "./packages/**" run build` in forge. It also installs the
  guard if the checkout has none, which is how a fresh clone gets one.
- `just forge-bump [rev]` — repoint the pin (default `main`) and commit
  `.forge-rev`. It **refuses a commit that is not reachable from a branch on
  `wiltaylor/forge`**, which is what stops the "green locally, red on main"
  class of failure: an unpushed forge commit can never be pinned. It asks
  `wiltaylor/forge` itself, not the sibling checkout's `origin` — on a fork
  those differ, and "pushed to my fork" is not a pin CI can fetch.
- `just forge-pin-audit` — fails if **any** step in **any**
  `.github/workflows/*.yml` checks `wiltaylor/forge` out without
  `ref: ${{ needs.forge-rev.outputs.rev }}`, or whose job omits
  `needs: forge-rev`. It runs in `just check` and in ci.yml's `forge-rev` job,
  so a PR adding a job that floats on forge@main is red before it merges.
  Every forge checkout is hand-written and git sees no conflict when a new one
  lands beside a branch that pinned the rest — which is exactly how five jobs
  once came out unpinned after a clean rebase (t-06828b0bd0b8).

### The commit guard on the shared checkout

`.forge-rev` says which forge tree to build; nothing used to stop an agent
**committing into the checkout itself**. On 2026-07-29 one did — the commit
(37229df) was a patch already published as 9f6bf79, so it added *nothing* — and
because one checkout is shared by every worktree, `just check` went red for
every agent on the machine and three tickets in a row burned time on it
(t-0a78c9e3f24a).

- `just forge-guard-install` — copies `scripts/forge-guard-hook.sh` into the
  sibling's `.git/hooks/reference-transaction`. Idempotent, per clone, and there
  are **two live clones** (`../forge` for the main tree, `.tree/forge` for the
  pool) which drift independently. `just forge-sync` installs it too.
- The invariant: that checkout may only point `HEAD` or a local branch at a
  commit **a remote has served us**. So `git commit` (`--no-verify` and
  `--amend` included), `cherry-pick`, `revert`, `merge` and `am` are all
  refused, while `fetch`, checking out a published commit, `stash` and ref
  *deletion* still work — the last of those is how a stale local branch gets
  cleaned up with the guard live.
- It is a `reference-transaction` hook, not `pre-commit`, because `pre-commit`
  is leaky by design: `--no-verify` skips it and the sequencer (`cherry-pick`,
  `revert`) never invokes it. Ref transactions have no such bypass.
- `forge-rev.sh` records every revision it proves published as
  `refs/forge-guard/pinned`, and the hook accepts that namespace. Without it the
  guard would refuse `forge-sync` itself: the pin is fetched **by object id**,
  which updates no remote-tracking ref and only writes the ephemeral
  `FETCH_HEAD`.
- `just forge-guard-check` (and `just forge-check`) fails when the hook is
  missing, is not the versioned copy, is not executable, or when
  `core.hooksPath` is set in that clone — a hooksPath aimed at a directory that
  no longer exists makes git run **no hooks at all, silently**, which is also
  why the guard is installed by copy rather than by pointing hooksPath at
  `scripts/`.
- **What it is not: a lock.** `refs/forge-guard/*` is writable and the hook can
  be deleted; `.git/hooks` is unversioned per-clone state, so a clone made
  tomorrow has none and drift still propagates between clones by fetch. It stops
  the accident, and `forge-check` — versioned, and in every `just check` — is
  what notices when it is gone.

Never write a forge SHA anywhere else — the pin is only useful while it is the
only copy. Implementation: `scripts/forge-rev.sh` and
`scripts/forge-guard-hook.sh`, tested by `scripts/forge-rev.test.sh`
(`just forge-rev-test`, no network — it drives real `git commit` /
`cherry-pick` / `am` against throwaway clones). The audit is
`bash`+`awk` because it has to run on a bare runner, so it refuses to report a
workflow clean once it stops recognising its shape rather than passing it by
default.

`.rust-rev` (below) is the sibling pin, same shape and same reasoning. The two
are unrelated in subject and identical in mechanism; read them together.

## The Rust toolchain pin (`.rust-rev`)

The agent image installs **Fedora's** `rust`/`cargo`/`rustfmt`/`clippy`, so
agents lint at whatever fedora:42 ships (1.95.0 today). CI installed
`dtolnay/rust-toolchain@stable`, which floats on the newest release (1.97.1
today). clippy gains lints every release, so a crate an agent had proved clean
with `cargo clippy -- -D warnings` could still redden CI — the local gate was
an improvement, not a guarantee (t-95fc90ae89bf shipped the linters,
t-3ad6065f176f closed this skew).

`.rust-rev` at the monorepo root names the one toolchain version CI installs,
mirroring the image. It is verified parity, not an assumption: Fedora's patched
clippy 1.95.0-5.fc42 and upstream clippy 1.95.0 have **identical lint tables**
(1046 lints, same names, same default levels), so an agent's clean clippy now
means CI's clippy is clean.

- `just rust-rev` — print the pin. ci.yml's `rust-rev` job runs this and
  publishes it as an output; all ten Rust jobs take `needs: [forge-rev,
  rust-rev]` and `uses: dtolnay/rust-toolchain@master` with
  `toolchain: ${{ needs.rust-rev.outputs.version }}`. **`@master` is required**
  — the version-taking input only exists there.
- `just rust-check` — fails when the local `rustc` is off the pin. It runs in
  the root `just check`, ahead of every crate's fmt/clippy, because those
  results stop predicting CI the moment it drifts.
- `just rust-bump [version]` — repoint the pin, defaulting to the local
  `rustc`. That default is the intended workflow: Fedora moves, an agent bumps,
  the commit records it.
- `just rust-pin-audit` — fails if any workflow's `dtolnay/rust-toolchain` step
  is not `@master` with the version from the `rust-rev` output. Same rebase
  hazard as the forge audit: a job added on `main` while a branch is in flight
  merges cleanly and silently reintroduces `@stable`. A hardcoded version is
  refused **even when it is currently correct** — a second copy of the pin is
  the thing the file exists to prevent.

What keeps the two sides in step is deliberately two guards, because Fedora
will move rust inside fedora:42 on its own. `rust-check` catches it on an
agent's own machine; the Dockerfile repeats the same comparison at build time
(next to the rustfmt/clippy smoke test) so the image build fails with the new
version in the message rather than silently reopening the gap. The Dockerfile
one alone would be too late — the image build only runs on push to main.

**Accepted trade-off, recorded rather than absorbed.** Pinning to 1.95.0 gives
up the 9 lints that are warn/deny-by-default in 1.97.1 and did not exist in
1.95 (`clippy::manual_clear`, `manual_noop_waker`, `manual_option_zip`,
`manual_pop_if`, `some_filter`, `useless_borrows_in_formatting`, rustc's
`duplicate_features`, `float_literal_f32_fallback`, `tail_call_track_caller`);
none fire on the tree today. Two lints go the other way, so CI enforces two
checks upstream has since dropped. Structurally: `Dockerfile`'s build stage is
`FROM rust:1-trixie`, floating on latest stable, so CI now lints and tests
*below* the compiler that produces the release artifacts, and 1.95.0 becomes
the de-facto MSRV CI enforces. A feature stabilised in 1.96/1.97 compiles in
the release image and fails CI — noisy, but safe, because CI is the stricter
side there. Pinning the build stage is deliberately **not** done: it only
compiles, never lints, so it cannot produce a lint surprise.

Implementation: `scripts/rust-rev.sh`, tested by `scripts/rust-rev.test.sh`
(`just rust-rev-test`, no network, no toolchain install — `ACIDDOG_RUSTC`
stands in a fake `rustc`). The workflow audit is the same `bash`+`awk` scanner
shape as the forge one, and refuses to report a workflow clean once it stops
recognising its shape.

## The container publish gate (`scripts/publish-gate.sh`)

The two images (`ghcr.io/wiltaylor/aciddog-web` and `…/aciddog-updater`) used to
be built by a `docker-image.yml` of their own, triggered by the same push as
`ci.yml` and depending on nothing in it. So a commit whose CI run was **red**
still published `latest` and its sha tag — which happened for **11 of the last
97 pushes to `main`** before t-35aafb2f7366. That is not a bad tag someone might
pin by hand: `latest` is the *default* in `deploy/env.template`,
`deploy/docker-compose.yml` and `deploy/deploy.py`, so a fresh install took it.

Both publish jobs now live at the bottom of **`ci.yml`**, with `needs:` on
**every other job in that file**. `needs:` is the entire gate, and the policy it
implements is the strict one: a red gate publishes **nothing** — no `latest`, no
sha tag, no semver tag. Publishing the sha tag while withholding `latest` (to
keep bisect material) was considered and rejected, so do not "refine" it back
in with an `if: always()` or a conditional `docker/metadata-action` tag list.

- **`workflow_dispatch` is deliberately exempt**, and that exemption is
  load-bearing rather than a convenience: with the automatic path fully blocked
  on red, a manual run is the only way to get an image out while `main` is red
  — which is exactly when someone needs one to roll forward. The publish jobs'
  `if:` says so directly; `!cancelled()` is there only so the condition is
  evaluated at all after a failed `needs:` (without a status function GitHub
  implies `success()` and skips the job before reading it). Do not close this.
  `just aciddog-web image-push` / `updater-image-push` are the same kind of
  hatch from a laptop and are equally out of the gate's reach — the audit reads
  workflows, so "no second path to GHCR" means no second *automatic* one.
- **`v*` tag pushes go through the same gate.** `ci.yml` gained `tags: ['v*']`
  in the same change. Before it, `branches:` did not match tags, so CI never ran
  on a tag while docker-image.yml happily published the semver one.
- **`pull_request` never publishes** — the other half of the same `if:`. PRs run
  every gate and stop there.
- **`concurrency`/`cancel-in-progress` is on the two publish jobs, never on the
  workflow.** Up top it would start cancelling the *gate* jobs on back-to-back
  pushes, so a run could end without having judged the commit at all. The two
  jobs use *different* groups (`docker-image-web-*`, `docker-image-updater-*`):
  one shared group would have the updater build cancel the web build.
- `just publish-gate-audit` — fails if any job that pushes an image is outside
  `ci.yml`, is missing any of that file's jobs from its `needs:`, has no
  `github.event_name != 'pull_request'` guard, or if a workflow-level
  `concurrency:` has appeared. Same rebase hazard as the two pin audits above: a
  gate job added six months from now would otherwise sit outside the gate with
  git seeing no conflict. It runs in `just check`/`just test` and in ci.yml's
  `forge-rev` job.

Accepted costs, recorded rather than worked around: the image build now waits
for the slowest gate (the `remote-control` Windows leg and the musl
cross-build), `:buildcache` stops refreshing while `main` is red so the first
green build after a red streak is slower, and a red commit has no published
image to bisect against. None of the three is to be solved with a partial or
cache-only publish path.

Note what the gate does **not** claim. "CI green" is a real gate, but it is
still not the same thing as "the local gate passed": the root `just check` also
runs `forge-pin-audit`, `rust-pin-audit`, `rust-check` and every crate's own
chain, which `ci.yml` splits across separate jobs. The specific gap this
paragraph used to name — `web-css-check` and `web-favicon-check` not enumerated
in `ci.yml` at all — was closed by t-c60f75315cdb, which is the separate ticket
it pointed at; the next section records exactly what is left.

Implementation: `scripts/publish-gate.sh`, tested by
`scripts/publish-gate.test.sh` (`just publish-gate-test`, no network — synthetic
workflow files, because pointing the cases at the real ones would pass
vacuously). Third of the same `bash`+`awk` scanner shape as the two pin audits,
for the same reason: it has to run on a bare runner, and it refuses to report a
workflow clean once it stops recognising its shape.

## What CI runs of this subproject's `check` chain

Since t-c60f75315cdb, every recipe in `aciddog-web/justfile`'s `check` chain has
a counterpart in `.github/workflows/ci.yml` except **`forge-check`**, whose CI
equivalent is the pinned forge checkout plus `forge-rev.sh audit-workflows` in
the `forge-rev` job. The five that had none — `web-css-check`,
`web-css-check-test`, `web-favicon-check`, `web-favicon-check-test` (in the
`web` job, in local order after `Install`) and `bridge-dist-test` (in the
`bridge` job) — are now steps there, invoked directly rather than through
`just`, which is what the repo already did for `selfupdate-helper.test.sh` and
`forge-rev.test.sh`. **`web-deps-test`** joined the chain and the `bridge` job
in the same commit (t-04934dfc7a06), under the rule below; it sits beside
`bridge-dist-test` because both test recipe *text* and so both need that job's
pinned `just`, which the `web` job has no reason to install.

Two things this does **not** license saying:

- **"CI green now equals the local gate" is still false.** The root
  `just check` also runs `forge-pin-audit`, `rust-pin-audit`, `rust-check` and
  ten other crates' gates, which CI splits across separate jobs; and the
  asymmetry runs the other way too — CI's `Build` (`vite build`) has no
  counterpart in this subproject's chain, so a green local run does not prove
  the bundle builds.
- **Nothing enforces the correspondence going forward.** Both sides are
  hand-written, git sees no conflict when a recipe lands beside a branch that
  did not add a CI step, and that is exactly how these five accumulated
  (`bridge-dist-test` joined the chain in 997a935 and CI never noticed). A
  checker for it is carded as **t-71128bff6f2b**, sequenced after
  t-35aafb2f7366's ci.yml restructure so one script owns the property. Until it
  exists, adding a recipe to `check` means adding the CI step in the same
  commit.

## The CSS orphan check (`scripts/css-orphan-check.mjs`)

`just aciddog-web web-css-check` fails if a class the markup emits is defined
by **no** stylesheet `src/index.tsx` imports. `tsc` and `vitest` are blind to
this — the class is still emitted, it is just unstyled — which is how ecc6575
deleted three CSS blocks and shipped green, one of them undetected for eight
days. It runs in the `check` chain after `web-lint` — and, since
t-c60f75315cdb, in ci.yml's `web` job in that same position, because the whole
failure mode is "passed every gate" and a gate only a local run reaches is one
a PR never runs.

- Emitters: `aciddog-web/src` only, deliberately **not** the `@forge/*` sources
  — forge is a pinned sibling, so a `forge-bump` must not be able to turn this
  repo red for a defect that has to be fixed in another one.
- Definitions: the sheets `index.tsx` imports, **derived from that file**.
  Globbing forge's `styles/` instead would count six sheets this app never
  loads, and a class defined only there would score styled and render unstyled.
- `scripts/css-orphan-baseline.txt` lists the classes that are already
  unstyled today (born orphaned, not regressions). It is **ratcheted both
  ways**: baselining a token that later becomes styled — or stops being
  emitted — fails, so the file cannot silently grow.
- **It does not catch a lost override.** A deleted `.a .b` rule scores clean
  while `.b` still has a base definition somewhere; that is how
  `.remote-machine-row .fbadge` survived the sweep. Read the script header
  before treating a green run as "no CSS regressions".
  `src/css-cascade.test.tsx` covers that shape for a fixture list — below.

Tested by `scripts/css-orphan-check.test.sh` (`just aciddog-web
web-css-check-test`, throwaway fixtures, no network) — also a CI step, because
a gate whose own test never runs in CI can be refactored into a silent no-op
that CI calls green. That is what `expect_config_error` pins: exit **2** is
"could not run" and is distinct from exit 1, so the check in CI cannot degrade
into "passed because node_modules was not there".

The sheet list both gates read is `scripts/loaded-sheets.mjs`, derived from
`src/index.tsx`. **Never hardcode a second copy** — a sheet one gate reads and
the other does not is a rule the second gate silently believes does not exist.

## The cascade witness (`src/css-cascade.test.tsx`)

A plain vitest suite — it rides `pnpm test`, so it needs no gate of its own on
either side — that catches the regression the orphan check cannot: a deleted
**override** of a class that keeps its base definition.

It renders **real forge components** into happy-dom against the real loaded
sheets, then snapshots the **decided set** for a curated list of elements —
every property some matching rule declares, resolved to its winning value and
`by`, the selector that won it. Rendering is the load-bearing part: `fbadge` is
emitted by forge's `<Badge>` and never appears literally in `aciddog-web/src`,
so no static scan of this repo can see `.remote-machine-row .fbadge` at all.

- Fixtures are witnessed at **1400px, 900px and 500px** — one width per
  responsive tier. 6 of the 9 covered overrides live inside a `@media` block
  (5 at 768px, one at 1024px), and a desktop-only witness covers exactly none
  of them. The 900px witness exists because 1400/500 alone leave the whole
  769–1024 compact band unobserved, which is where t-c5a6a6a215f9 lived; the
  app-shell drawer fixture is the one that reads it, and its assertion is the
  **value flip across widths** (`.ftopbar-hamburger` `none` → `inline-flex`),
  not `TARGET_OVERRIDES` — that rule's base and reveal share one selector text.
  Widths are **per-fixture**, so a rule whose defect is one pixel wide can be
  witnessed at its own edge instead, without churning any existing snapshot:
  the breadcrumb-trail fixture takes the pair `1025 / 1024` (t-e4951133548b),
  where the three tier widths all record the same value either side of the bug
  and only the flip between the pair distinguishes them. The medium-tier
  fixture takes `1201 / 1200` for the same reason (t-39aca3f1ff06):
  `.tunnel-host` and `.usage-pill-seg` flip to `display: none` and the usage
  pill picks up the near-cap tone the hidden digits used to carry. Its flip is
  asserted **outside the snapshot** as well (`sheds the topbar informational
  labels at the medium tier edge`), so `-u` cannot rubber-stamp a revert.
- `pnpm test -u` updates the snapshot. The guard against rubber-stamping a
  regression that way is `still lets every targeted override win something`,
  which asserts each selector in `TARGET_OVERRIDES` still wins **some**
  property somewhere. `-u` cannot silence it; only restoring the rule can.
- **Coverage is the fixture list and nothing else** — 22 elements, 9 rules. Read
  the file header before quoting a green run as "CSS regressions are caught":
  ~53 override-shaped rules in custom.css and ~36 in the forge sheets are
  witnessed by neither gate.
- Three of those elements — the topbar header, `.notif-panel` and
  `.task-detail` — pin the **z-index** trio the stacking-context fix for
  t-3218e9738f8f turns on (45 / 70 / 40). They are witnesses, not
  `TARGET_OVERRIDES` members (that list is forge-emitted classes only, and
  `.app-topbar` is aciddog's own), so `-u` *can* rubber-stamp a change to them;
  the ratchet that cannot be silenced is the orphan check, which fails if
  `.app-topbar` stops being defined while App.tsx still emits it. And neither
  gate models stacking contexts at all — happy-dom has no paint order, so a
  green run records the numbers and proves nothing about what is on top.

## The favicon (`public/`, `scripts/favicon-check.sh`)

The browser-tab icon is `public/favicon.svg` — hand-authored art, a geometric
dog head knocked out of a rounded-square plate in the accent blue. Two things
about it are load-bearing:

- **The plate is why there is one asset and no `prefers-color-scheme`
  variant.** It is what keeps the mark legible on a white tab strip *and* a
  dark one. Colours are literal sRGB (`#2389E2` = the dark theme's accent,
  `oklch(0.62 0.16 250)`): favicon rasterisers and OS icon caches do not run
  the page's CSS, so `oklch()`/`var(--accent)` cannot be used here.
- **Geometry is snapped to the 16px pixel lattice** (4 user units = 1 device
  px). 16×16 is the size that actually gates the design — judge any change to
  the mark by rendering it at 16px and looking, never at the 64px master.

`public/favicon.png` (32×32) and `public/apple-touch-icon.png` (180×180, full
bleed — iOS applies its own corner mask) are checked-in artefacts, not build
output. Regenerate with `just aciddog-web web-favicon-render`
(`scripts/favicon-render.sh`; it drives Playwright's bundled Chromium, since
this image has no rsvg/ImageMagick/cairosvg and `playwright-cli` looks for a
Chrome that isn't installed). Deliberately not a build step — nothing in
`pnpm build` depends on a rasteriser.

`just aciddog-web web-favicon-check` guards three failure modes that all ship
green, which is why it is a gate — in the local `check` chain and, since
t-c60f75315cdb, in ci.yml's `web` job — and not a code review item:

1. **A missing icon does not 404.** forge-server's SPA fallback answers any
   unknown non-`/api` path with `index.html`, so a deleted `favicon.svg` is
   served as 200 `text/html` and the tab silently reverts to the browser's
   blank-page glyph. Assert content type and bytes, never the status code.
2. **A malformed SVG does not fail rasterisation.** Chromium renders its XML
   error page, which screenshots to a valid PNG of exactly the right size — so
   the check decodes the PNGs and asserts *pixels* (plate colour, white glyph,
   corner treatment). A double hyphen in an XML comment is illegal and is how
   this bit us once; keep `--` out of `favicon.svg`.
3. **`Dockerfile` copies an explicit file allowlist into the `web` stage**, so
   `COPY aciddog-web/public ./public` has to be there or the production image
   ships no icons and failure mode 1 takes over inside the container.

Tested by `scripts/favicon-check.test.sh` (`just aciddog-web
web-favicon-check-test`, throwaway fixtures, no network), which is a CI step
beside the check for the same reason the CSS self-test is.

### The `web` stage allowlist has to cover what `tsc` reads, not just what ships

Failure mode 3 above is the *bundling* limb of that allowlist. There is a
second, load-bearing limb: `pnpm build` is `tsc --noEmit && vite build`, and
`tsconfig.json` is `allowJs` + `include: ["src"]`, so `tsc`'s root set is every
file under `src/` — **tests included** — and it follows their relative imports
*out* of `src/`. So the allowlist must copy everything `tsc` can reach from
`src/`, not only what the SPA bundles. `COPY aciddog-web/scripts ./scripts` is
there for exactly that reason: `src/css-cascade.test.tsx` imports
`../scripts/loaded-sheets.mjs`, and without the copy the image build dies on
TS2307 (plus a knock-on TS7006) having bundled nothing.

**Nothing catches this before merge.** Every local gate and PR CI run against
the whole tree, so they cannot see the gap; `.github/workflows/ci.yml`'s `web`
job also runs typecheck and build as two separate steps and never invokes
`pnpm run build`. The image build is the only place that conflates the two, and
the only one that does so against a partial tree — and it runs only on push to
`main`. Discovery is therefore always post-merge, with `latest`
already unpublishable (this is `t-6436e27f00fc`). When a test file grows an
import that leaves `src/`, add the `COPY` in the same commit.

## `dist/` is a compile-time dependency of the Rust bridge

`bridge/src/main.rs` embeds the SPA with `#[derive(rust_embed::RustEmbed)]`
`#[folder = "../dist"]`, and rust-embed resolves that folder **when the crate is
compiled**, refusing a missing one. `dist/` is gitignored `pnpm build` output,
so in a fresh checkout or a new `.tree/` worktree the bridge does not compile at
all: `cargo test` dies before a single test runs, and the error an agent reads
first is "the trait bound `Assets: Embed` is not satisfied", which names neither
`dist` nor a frontend build and reads exactly like forge/rust-embed version
skew. That misread cost two sessions on t-305eb9ef3cfb before t-5df8457c0a47
closed it.

- Every recipe that **compiles** the bridge depends on the private
  `bridge-ensure-dist` (a `mkdir -p` and nothing else): `bridge-test`,
  `bridge-lint`, `bridge` and `dev-all`. `bridge-fmt-check`/`bridge-fmt` do
  not — rustfmt is syntactic and never compiles.
- **An empty directory is enough**, and it is what CI already does
  (`.github/workflows/ci.yml`, the `bridge` job's `mkdir -p ../dist`, same
  reasoning — the local gate was simply missing the step). No Rust test asserts
  on the embedded SPA: `Assets` is referenced only at its declaration and its
  `frontend_embedded::<Assets>()` registration, so the stub cannot weaken the
  suite.
- **`bridge-build` deliberately does NOT get the stub.** A release build embeds
  the folder for real, so stubbing it would trade a loud compile error for a
  binary that serves a blank page. It guards on `dist/index.html` instead and
  fails naming `just aciddog-web::build`. The shipped image is unaffected
  either way — the Dockerfile builds the SPA in its own `web` stage and copies
  that `dist/` in, so a local stub can never reach a release image.
- Tested by `scripts/bridge-dist.test.sh` (`just aciddog-web bridge-dist-test`):
  throwaway fixtures over the **real** justfile with stub `cargo`/`pnpm` on
  PATH, so no build runs and a case can assert that cargo was never reached.
  It runs in ci.yml's `bridge` job beside `selfupdate-helper.test.sh`, which is
  why that job installs `just` at a pinned version: its subject is recipe
  *text*, so it copies the real justfile and needs a `just` new enough for
  `source_directory()` and `[group]` — `ubuntu-latest` ships none at all, and
  Ubuntu 24.04's apt `just` (1.16) would fail for the wrong reason.

## `node_modules/` is a run-time dependency of every pnpm-backed recipe

The frontend half of the same "a fresh worktree cannot run the gate" family
(t-04934dfc7a06). `node_modules/` is gitignored install output, so it is absent
from every fresh checkout and every new `.tree/` worktree — and `web-typecheck`
was bare `pnpm exec tsc --noEmit` with no prerequisite, so it died as
`ERR_PNPM_RECURSIVE_EXEC_FIRST_FAIL  Command "tsc" not found` (a partially
installed tree reads as `TS2688: Cannot find type definition file for 'node'`
instead). Neither message names `pnpm install` or `node_modules`, and
`web-typecheck` is the first pnpm-backed step of `check`, so the whole gate —
frontend *and* Rust — was unsatisfiable in a fresh worktree. Under load the
failure is not even fast: the failing `pnpm exec` was measured at ~11 minutes.

- Every recipe that needs the installed tree depends on the private
  `web-ensure-deps`: `web-typecheck`, `web-lint`, `web-fmt-check`, `web-fmt`,
  `web-test`, `build`, `dev`, `preview`, `dev-all` and `web-css-check`.
  `web-favicon-check` and the three `-test` recipes (`web-css-check-test`,
  `web-favicon-check-test`, `web-deps-test`) deliberately do **not**.
- **The discriminator is whether the tooling READS `node_modules` at run time,
  not what it imports.** That distinction is not academic: `web-css-check` was
  first excluded because `scripts/loaded-sheets.mjs` imports only `node:`
  builtins — which is true, and irrelevant, because it is a module *resolver*.
  `packageDirOf` walks `node_modules` to resolve the eight bare specifiers
  `src/index.tsx` imports, so with no install the gate dies as
  `"devicon/devicon.min.css" is imported by … but devicon is not installed` —
  the very failure shape this section exists to eliminate. `web-favicon-check`
  reads only files in the repo and is the genuine exclusion.
- **The sentinel never shells into pnpm.** It is two `test` calls on
  `node_modules/.modules.yaml`, pnpm's own install-state file: reinstall only if
  it is missing *or older than `pnpm-lock.yaml`*. `pnpm -v` alone was measured at
  22s on a loaded machine, so the already-installed path must not pay for a pnpm
  process; the mtime half catches the worktree rebased onto a main that bumped a
  dependency, which a bare existence check gets silently wrong.
- **The install is `--frozen-lockfile`**, matching the `web` job in
  `.github/workflows/ci.yml`, which installs immediately before
  `pnpm exec tsc` — the local gate was simply missing the step CI has. Frozen is
  load-bearing twice over: it cannot rewrite `pnpm-lock.yaml` mid-gate, and a
  lockfile that has genuinely diverged from `package.json` fails naming its own
  fix. `install` itself stays non-frozen and is *not* wrapped in the preflight.
- It is cheap enough that auto-installing beats guarding: measured at **741ms**,
  311/311 packages reused from the warm store, zero downloads. That is the
  measurement that settled "install or fail fast?" — see the ticket.
- **When the install cannot succeed** (cold store with no network, outdated
  lockfile) the preflight fails naming `just aciddog-web::install` and the
  sibling forge checkout, rather than falling through to `pnpm exec` and
  reproducing the original confusing error.
- **It does not detect a partial or corrupted install** — an interrupted or
  `--filter`ed install leaves `.modules.yaml` present and new while the tree is
  incomplete, which is the `TS2688` shape. `just aciddog-web::install` is the
  answer there.
- A missing `@forge/*` **type surface** is a different failure with a different
  fix: those deps are pnpm `link:`s (symlinks) into `../../forge/packages/*`, so
  a reinstall cannot repair them — forge gitignores `dist/`, so the packages
  have to be rebuilt **in forge**. See "The forge revision pin"; `forge-check`
  runs first in `check` and catches the rev skew.
- Tested by `scripts/web-deps.test.sh` (`just aciddog-web web-deps-test`):
  throwaway fixtures over the **real** justfile with a stub `pnpm` on PATH, so
  no install runs and a case can assert pnpm was never reached at all. CI runs
  it in the **`bridge`** job beside `bridge-dist-test` — see "What CI runs of
  this subproject's `check` chain": both test recipe text, so both need that
  job's pinned `just`.

## Abandoned tests corrupt the *next* test (`src/vitest-abandonment.test.ts`)

When a test exceeds `testTimeout`, vitest fails it and moves on but does **not
stop it** — the body is a promise and keeps running, so its later statements
execute *while the next test runs* and anything it does to a global lands on
that test's stubs. One slow test on a loaded machine therefore surfaces as a
false failure **somewhere else**, with a stack frame pointing at innocent code.
That is what made `src/state/subman.test.ts` report `expected "vi.fn()" to be
called 2 times, but got 3 times` on CI-shaped hardware while passing every time
on demand (`t-ea12003ef322`).

Two things defend against it, and `src/vitest-abandonment.test.ts` asserts both
over the files' source text, because each is a single line that reads like
something removable and neither has any *local* symptom when deleted:

- **Never pay a cold dynamic import inside a test body.** `subman.test.ts`
  warms its graph with a top-level `await import('./subman')` at file scope,
  where no `testTimeout` applies; `freshSubman()` then only re-*executes* an
  already-transformed module, so `vi.resetModules()` still does its job. Cold,
  that moved the first test from 39 ms to ~6 ms against 1 ms siblings — it was
  the only test paying the `subman → api/client → @forge/client → solid-js`
  transform.
- **`testTimeout: 20_000` in `vite.config.ts`**, far above vitest's 5 s default,
  as the guard for the other 38 files with the same exposure. A tight timeout is
  not a cheap safety margin here; it is what converts one slow test into a
  wrong-file failure.

**A green single-file run is not evidence** — that file passes on demand both
before and after. The regression witness is
`pnpm vitest run src/state/subman.test.ts --testTimeout=20`, which stands
`testTimeout` in for worker starvation (it is the *ratio* of import cost to
budget that matters, which is what a starved worker moves). It failed before the
fix and passes after; the lowest passing value went 40 → 10. The loaded
whole-suite recipe on the ticket is the natural repro, but it is
machine-calibrated and did not reproduce on a 32-core box at all — too light and
nothing fails, heavy enough and the forks pool times out terminating workers
before any per-test data appears. Diagnosing this class is in the
`aciddog-knowledge` vault as `vitest-timeout-abandonment-leaks-into-next-test`,
including that `console.log` inside a test is invisible under happy-dom (buffered
virtual console — instrument with `appendFileSync` to an env-supplied path).

## Extending the API surface

Add a `Sessions` method (`bridge/src/sessions/mod.rs`) publishing
`state_changed`, a route + handler in `bridge/src/routes.rs` (extract
`AuthUser` — custom routes are outside forge's auth middleware), a helper in
`src/api/client.ts` (use the `api` ForgeClient), and a store action in
`src/state/session.ts`. The wire contract (snake_case JSON) is documented by
`StateSnapshot`/`LayoutNode` in Rust and mirrored in `src/api/types.ts`.
forge-server's own surface is frozen — see `../../forge/docs/api-contract.md`
and `docs/widgets-protocol.md`.

## Conventions

- **just** — command runner (`just dev-all`, `just check`). Add recipes to the
  `justfile`.
- Keep `README.md` user-facing and this file Claude-facing.
- Trunk-based: commit to `main`, no branches/PRs unless asked.
