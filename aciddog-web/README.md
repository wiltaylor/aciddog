# aciddog-web

A browser workspace for terminal-first work: PTY terminals, isolated Linux
desktops, and web previews arranged side by side in tabbed, resizable grids —
built for driving AI coding agents from anywhere.

## How it works

A **Rust bridge** (in `bridge/`) owns the whole session model — workspaces,
tabs, and typed panes — and hosts a real PTY shell behind every terminal pane.
The SolidJS app talks to `/api` (Vite proxies it to the bridge in dev):

```
browser ──/api──▶ Vite proxy ──▶ bridge :8787 (forge-server app) ──▶ PTY shells
  login → JWT (forge auth)        + /api/ws event socket           (portable-pty)
  /api/term/<pane> WebSocket ◀──raw bytes──▶ @forge/term (xterm.js)
  /api/desktop/vnc WebSocket ◀──RGBA rects──▶ @forge/desktop (canvas)
```

- **Auth:** forge-server's JWT auth (`FORGE_JWT_SECRET` / `FORGE_AUTH_USERS`).
  The bridge is the security boundary; its own routes validate the same forge
  tokens, and the preview proxy is gated on an HttpOnly cookie minted after
  login (`POST /api/preview/session`).
- **Transport:** everything is plaintext HTTP on one port. There is no TLS —
  front it with a TLS proxy (Caddy/Traefik/nginx) or keep it on a trusted
  network/VPN; the login password and JWT ride that connection.
- **Terminals:** each terminal pane is a shell on its own PTY inside the
  bridge. Output streams over a per-pane WebSocket (with a scrollback replay on
  reconnect); keystrokes go back as raw bytes; each pane resizes to its own
  grid cell.
- **Workspaces:** filesystem-backed under `~/workspaces` (override with
  `web { workspaces_dir = "…" }` in `~/.config/aciddog-web/config.wcl`). Each
  workspace is its own working directory with a `workspace.wcl`. The bridge
  starts with one workspace (one tab, one shell) when the directory is empty.
  Workspace identity and names survive restarts; tabs and panes remain live
  session state.
- **Live updates:** session changes publish on the forge event bus; clients
  subscribe over the auto-reconnecting `/api/ws` socket (SSE also available)
  and re-fetch one `/api/state` snapshot.

## The model

**Workspaces** hold **tabs**; each tab is a **resizable split grid** of typed
panes — any mix of:

- **Terminal** — a live shell (xterm.js over the PTY WebSocket).
- **Desktop** — a live VNC view of the workspace's **own isolated desktop**
  (its own TigerVNC Xvnc X server running [IceWM](https://ice-wm.org/),
  dark-themed, with a taskbar), rendered by the Forge desktop widget: the
  bridge decodes the VNC protocol server-side and streams pixels to a canvas.
  The view scales to the pane, and GUI apps launched from a terminal in that
  workspace appear only on its desktop; launching one auto-reveals a desktop
  pane.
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

## Webhooks

External events (a failing GitHub Actions run, a monitoring alert, …) can be
delivered straight into a workspace's task-daemon mail, where the existing
mail machinery takes over: an idle agent gets the message injected as a
prompt, an offline `mailbox = true` agent definition is woken with a one-shot
mail-worker instance, and a `mailbox = true` script runs once per message.

Declare hooks as `webhook` blocks in the workspace's `workspace.wcl`:

```wcl
webhook "gh-actions" {
  to = "ci-fixer"          # mailbox: "user" or an agent/script definition name
  secret_file = "~/.config/aciddog-web/webhooks/gh-actions.secret"
  event = "workflow_run"   # optional: X-GitHub-Event must equal this
  filters = ["action=completed", "workflow_run.conclusion=failure"]  # optional
  # enabled = false        # optional kill switch
}
```

Each hook is served at `POST /api/webhook/<workspace-id>/<name>` and is
authenticated by its **own secret**, not a login token — GitHub's
`X-Hub-Signature-256` HMAC when present, otherwise a shared token in
`Authorization: Bearer <secret>` or `X-Webhook-Token: <secret>`. This is
enforced even when the bridge runs in open mode. The secret lives in
`secret_file` (make it `0600`, keep it outside the workspace tree — agents
run with the workspace as their working directory; never inline secrets in
`workspace.wcl`).

For GitHub: repo → Settings → Webhooks → payload URL
`https://<your-host-or-tunnel>/api/webhook/<workspace-id>/<name>`, content
type **application/json** (form-encoded is rejected), secret = the contents
of `secret_file`. GitHub's `ping` handshake is answered without producing
mail.

`filters` are `dotted.path=value` payload-equality checks; **all** must match
or the delivery is acknowledged with `{"delivered": false}` (2xx, so GitHub
doesn't retry) and dropped. The example above mails only failed workflow
runs. Matching deliveries land as a readable summary (event, action,
repository, workflow, conclusion, run URL) plus the truncated JSON payload,
sent `from: system` to the configured mailbox.

Caveats: `to` is resolved at delivery time — the named definition must exist
in the workspace with `mailbox = true` (the default), or the delivery fails
with an explanatory error visible in the sender's delivery log. A `webhook`
block that fails validation (bad name, missing `to`/`secret_file`, malformed
filter) is skipped with a bridge log warning, and — like every hand-edited
block — won't survive the next UI-triggered `workspace.wcl` rewrite, so check
the logs after editing.

## Cron jobs

Scheduled automation per workspace: a job fires on a 5-field cron expression
(local time) or a simple interval, and runs one of three actions — a
workspace script, task-daemon mail, or a new kanban ticket. Managed in
workspace settings (with a last-run status and a Run-now button) or declared
by hand as `cron` blocks in `workspace.wcl`:

```wcl
cron "morning-report" {
  schedule = "0 9 * * 1-5"   # min hour dom month dow — or: every = "15m"
  script = "gen-report"      # a workspace script definition, run in the root
}

cron "interval-ping" {
  every = "15m"
  mail {
    to = "user"              # "user" or a mailbox-enabled definition name
    body = "Check the dashboards."
  }
}

cron "weekly-triage" {
  schedule = "0 9 * * 1"
  ticket {
    title = "Weekly triage"  # lands on the board, unassigned
    description = "Sweep the backlog."
    # column = "c-…"         # optional (default: the first column)
    # board = "b-…"          # optional (default: the workspace's board)
  }
}
```

The scheduler ticks once per minute and re-reads `workspace.wcl` each tick,
so hand edits apply without a restart. Missed minutes are skipped (no
catch-up after downtime); interval jobs first fire one interval after the
bridge sees them and reset on restart; a job never overlaps itself. Exactly
one trigger (`schedule` | `every`) and one action (`script` | `mail` |
`ticket`) per job; `enabled = false` pauses one. Last-run outcomes live in
memory only. From the CLI: `aciddog cron list` and `aciddog cron run <name>`.

## Container

A self-contained environment — the bridge, the UI, a Linux desktop, and a
preview browser in one image:

```sh
just demo            # docker compose up --build  →  http://localhost:8080
```

Log in with the credentials from `docker-compose.yml` (default `overseer` /
`password`, from `FORGE_AUTH_USERS` — **change them**; a plaintext first secret
is also applied as the `overseer` OS account password). Local dev via `.env`
uses its own credentials (`.env.example` suggests `user`); the two are
independent.

- **Agents ↔ UI:** inside the container, agents can drive the web UI with the
  `webui` CLI — `webui open <url>` opens the page in a web pane in the agent's
  workspace. It's also the default browser (`xdg-open`/`$BROWSER`), so anything
  opening a URL lands in a pane. Pasting an image over an active terminal sends
  it into that pane's agent (saved to `~/.webui/pastes/` and its path typed in).
- **Remote control:** Settings → Remote control registers encrypted native
  Linux/Windows endpoints or SSH-only systems, approves keys, and grants them
  per agent definition. Granted agents use `aciddog-remote-control` for
  persistent PTY shells without receiving connection credentials. The demo
  Compose stack supplies a development-only master key and automatically
  registers a second Fedora container named `compose-linux`; grant that
  machine in Workspace settings to try commands immediately. Replace the test
  key before exposing the stack or storing real credentials. Production setups
  should use a 32-byte `ACIDDOG_REMOTE_MASTER_KEY_FILE` (or base64
  `ACIDDOG_REMOTE_MASTER_KEY`); without one the feature remains visibly locked.
- **Persistent home:** the `overseer` user's home (`/home/overseer`) is a named
  volume, so your files and agent configs survive restarts. (Pane layout is
  in-memory and resets with the container.)
- **Tooling:** `git`, `gh`, `ripgrep` (`rg`), `node`/`npm`, `bun`, `uv`, `just`,
  `go`, `rust`/`cargo` (with `rustfmt` and `clippy`), `starship`, and
  `fastfetch` are installed for real work. The Rust version is the one named in
  `.rust-rev`, which is also the version CI installs — so `cargo clippy` in the
  container judges code the same way the PR check does.
- **AI harnesses:** set `HARNESS_*` env vars in `docker-compose.yml`
  (`HARNESS_CLAUDE_CODE: "1"`, `HARNESS_CODEX`, `HARNESS_COPILOT`,
  `HARNESS_PI`, `HARNESS_OMP`, or `HARNESS_EXTRA_NPM` for
  arbitrary npm globals) to auto-install those CLIs on start via
  `aciddog-pkg harness install` — the same tool the Settings → Packages screen
  uses to install and update them later. They install into the persistent home
  (`~/.local`), so it happens once for a new home and survives restarts. Set
  `HARNESS_AUTO_UPDATE: "1"` to also update detected harnesses at each boot.
- **Agent panes:** the robot button in the tab strip launches an installed
  harness in a terminal pane wrapped by `aciddog-run`, which reports the
  agent's live state (idle / working / blocked / waiting on subagents / error)
  as a badge in the pane header. Agent panes start in the workspace's root
  directory (set when creating a workspace).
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
- **Built-in package repo:** the image ships a **read-only** `builtin`
  package repository (registered with aciddog-pkg on start; it cannot be
  removed, repointed or modified) containing the **aciddog control skill**,
  the **playwright-cli skill** (vendored fresh from Microsoft's
  `microsoft/playwright-cli` repo at every image build) and the **vmlab
  skill** (vendored from `VMLabDev/vmlab` at the same release the bundled
  `vmlab` binary comes from). Nothing installs by default — deploy them where
  it makes sense: install `builtin/aciddog` / `builtin/playwright-cli` /
  `builtin/vmlab` globally from Settings → Packages, or add
  `package "aciddog" {}` / `package "playwright-cli" {}` /
  `package "vmlab" {}` blocks to a workspace. Agents with the aciddog skill
  can drive aciddog itself (create workspaces, define agents, manage boards,
  tests, packages and repos); agents with the playwright-cli skill can
  automate browsers; agents with the vmlab skill can build and drive VM labs.
- **Playwright:** the `@playwright/cli` package auto-installs into the
  persistent home on start (`PLAYWRIGHT_CLI: "0"` skips). **Settings →
  Playwright** manages the rest: install/update the CLI, and
  install/update/remove the browser builds it downloads (Chromium and
  Firefox — their runtime libraries are baked into the image; WebKit is
  unsupported). Browsers live in `~/.cache/ms-playwright` in the home volume,
  so they survive restarts and their sizes are shown for cleanup.
- **vmlab (VM labs):** the `vmlab` and `vmlab-web` binaries are baked into the
  image at `/usr/local/bin`, always from the **newest** release of
  [VMLabDev/vmlab](https://github.com/VMLabDev/vmlab/releases) —
  pre-releases included, since that is all vmlab publishes today — together
  with the QEMU/KVM runtime it needs (system emulators, EDK2/SeaBIOS firmware,
  swtpm, passt, xorriso/mtools/squashfs, samba, tesseract). Labs and their
  template store live under the persistent home volume, so they survive
  restarts. Caveats:
  - The compose files pass `/dev/kvm` and `/dev/net/tun` through and add
    `CAP_BPF`/`CAP_NET_ADMIN` (matching vmlab's own compose). **The host must
    have both devices** — on a machine without `/dev/kvm`, drop the two
    `devices:` lines or the container will not start. Without KVM vmlab falls
    back to TCG emulation, and without the fast path (`VMLAB_FASTPATH`) to its
    userspace network fabric.
  - **x86_64 only** — vmlab publishes no aarch64 build, so an arm64 image
    build fails on this layer. The published image is `linux/amd64`.
  - Two vmlab features that its own image builds from source are **not**
    included: container micro-VM blocks (need the guest kernel/initramfs asset
    under `/usr/share/vmlab/guest/`) and `playbook {}` blocks (need the
    config-weave guest binaries in `~/.local/share/config-weave/bin`). Regular
    VM labs are unaffected.
- **Settings (gear icon in the topbar):** the package manager, backed by
  `aciddog-pkg`.
  - **Packages** — search/browse the configured repositories, install,
    deploy/undeploy, update and remove packages (skills, agents, commands, MCP
    servers, settings) into each harness's native layout. Deploys target
    **Global** (your home directory) or a **Workspace** (its root directory).
  - **Harnesses** — see which agent CLIs are detected (binary + version),
    install missing ones, and update them.
  - **Repositories** — add (https URL or local path), refresh, and remove the
    git repos packages come from.
  - **Global vaults** — create isolated graph-memory databases that can be
    granted read-only or read-write to workspace agent definitions. Workspace
    settings provide matching controls for workspace-only vaults.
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
- Everything is behind one published port (8080) served by the bridge itself —
  a single forge-server binary hosts the UI, API, event socket, terminals, the
  VNC widget, and the preview proxy; only the per-workspace X stack runs
  alongside it. `just demo-down` stops it.

## Production deploy

`just demo` builds from source and needs the sibling forge checkout. The
`deploy-*` recipes instead run the **prebuilt image** from GHCR (published by
the `build-push` jobs in `.github/workflows/ci.yml`, and only from a commit
whose CI run is green) out of an install dir that holds
everything: the production compose file, a `.env` with all secrets (0600), and
a standalone justfile — so the dir keeps working on machines without any
source checkout.

```sh
just deploy-install    # scaffold ~/.local/share/aciddog/deploy (override: ACIDDOG_DEPLOY_DIR)
$EDITOR ~/.local/share/aciddog/deploy/.env
just deploy-up         # validate .env, docker login ghcr.io, pull, start
```

The `.env` picks one of two modes via `TUNNEL_MODE`:

- **`token` — public**: a permanent Cloudflare named tunnel on your domain.
  Create the tunnel in the [Zero Trust dashboard](https://one.dash.cloudflare.com/)
  (public hostname → `http://localhost:8080`), set `TUNNEL_TOKEN` +
  `TUNNEL_HOSTNAME`, and set login auth: `FORGE_AUTH_USERS` with an
  **argon2id hash** (`just hash 'your password'` on the dev box — plaintext is
  refused in this mode) and a persistent `FORGE_JWT_SECRET` (≥32 chars).
- **`off` — local**: no tunnel, and optionally no login (`AUTH_DISABLE=1`;
  the entrypoint only permits that while the tunnel is off). The only secret
  needed is `GHCR_TOKEN`, a GitHub token with `read:packages` used purely to
  pull the private image — leave it empty if docker is already logged in.

Day-2: `deploy-upgrade` (pull newest image + restart; the home volume
survives), `deploy-status`, `deploy-logs`, `deploy-down`, and
`deploy-uninstall` (`purge=yes` also removes volumes, `.env` and the dir).
`image-build` / `image-push` build the same image from the dev box.

## Updating aciddog from inside aciddog

Settings → Update (or `aciddog update`) lets a running instance update
itself. Two mechanisms, one history:

- **Rebuild binaries** — builds aciddog's own binaries from the source
  checkout on the box and restarts the bridge and task daemon in place. The
  container is not restarted and the host is not touched. This covers the
  common case, aciddog's own code changing. It refuses a dirty checkout, and
  if the new bridge does not answer `/api/health` within the deadline the
  previous binaries are put back automatically.
- **Container** — replaces the whole image, which is the only way to pick up
  anything the image itself provides (OS packages, toolchains). A candidate is
  first booted as a throwaway container *inside* this one and checked; one
  that fails cannot be swapped to. After the swap the new instance verifies
  itself and confirms; if it never does, the previous image is restored with
  no human involved.

The container swap runs through a small **`aciddog-updater` sidecar** on the
host, added to the stack by `deploy-install` + `deploy-up`. It exists so the
host docker socket never has to be mounted into the aciddog container, where
agents run with permissions skipped — it holds the socket and accepts five
narrow verbs, only for images from a repository allowlist you configure
(`ACIDDOG_UPDATER_ALLOW_REPOS`). Until it is installed, the panel says so and
prints the host command; binary updates work regardless.

Both work for a logged-in human and for an agent holding aciddog **global**
API permissions, so a meta agent can be asked to update the instance it is
running in. Every action records who asked, what went in and how it ended, and
mails a summary to your inbox.

**No-source machines (incl. Windows):** copy the install dir (or scaffold it
elsewhere with `ACIDDOG_DEPLOY_DIR`) to any machine with docker, `just` and
`uv` — the dropped justfile exposes `just up/upgrade/down/status/logs/
uninstall` directly. On the Windows host the stack runs on,
`just remote-install <pairing code>` also onboards the machine as a
remote-control endpoint: it downloads the Windows endpoint exe from the
bridge (pairing-code gated), pairs it, and registers a logon scheduled task
running `endpoint connect` — then approve the fingerprint in Settings →
Remote control.

## Stack

- [SolidJS](https://www.solidjs.com/) + [Vite](https://vite.dev/) + TypeScript
- The **Forge framework** (sibling repo `../../forge`): `@forge/ui` app shell +
  components, `@forge/tokens` theming, `@forge/client` typed API/WS client,
  `@forge/term` terminals (per-pane persistent PTYs behind the forge widget
  protocol), `@forge/desktop` VNC viewer (server-side RFB decode)
- `lucide-solid` icons
- Bridge: Rust — a [forge-server](../../forge/crates/forge-server) app (axum +
  tokio + [portable-pty](https://crates.io/crates/portable-pty)) with the
  session model, files/git, the aciddog-pkg package routes and preview proxy
  merged in as custom routes; release builds embed the SPA (one self-contained
  binary). Agent panes spawn `aciddog-run`; the packages screen drives
  `aciddog-pkg` (both built from this workspace and shipped in the image)

## Setup

Requires Node + pnpm and a Rust toolchain (`cargo`), plus a checkout of the
forge framework at `../../forge` (sibling of this repo — the frontend's
`@forge/*` packages are pnpm `link:` deps and the bridge's `forge-server` is a
Cargo path dep).

That checkout must sit at the **pinned forge revision**: `.forge-rev` at the
monorepo root names the one commit of `wiltaylor/forge` this tree builds
against, and CI checks forge out at exactly that SHA. Since the path deps carry
no version, this file is the only thing keeping the two repos in step.

```sh
just forge-sync                   # move ../../forge onto the pin (fetches it)
just install                      # frontend deps (pnpm)

cp .env.example .env              # then edit .env
just hash 'your password'         # → argon2id hash for FORGE_AUTH_USERS
```

Minimal `.env` (single-quote hashes — they contain `$`):

```sh
FORGE_JWT_SECRET=some-long-random-string-at-least-32-chars
FORGE_AUTH_USERS=user:password              # or user:'$argon2id$...'
FORGE_VNC_ENABLE=1
FORGE_DESKTOP_ALLOW_HOSTS=127.0.0.1
```

`FORGE_JWT_SECRET` must be at least 32 characters. **Leaving it unset disables
auth entirely** (forge open mode — every route public; the login screen is
skipped). The demo container's entrypoint mints an ephemeral secret when unset,
so the container never runs open.

## Run

```sh
just dev-all      # bridge (:8787) + frontend (:5175) together
```

Then open http://localhost:5175 and sign in. Run the two halves separately with
`just bridge` and `just dev` if you prefer. No external services are needed —
the bridge hosts the shells itself.

## Tests & checks

```sh
just check        # forge pin + tsc + eslint + prettier + vitest + cargo fmt/clippy/test
just test         # vitest + cargo test only
just fmt          # prettier + rustfmt, in place
```

CI (GitHub Actions) runs the same set on every push/PR.

`check` starts with `just forge-check`, which fails when `../../forge` is not
at the revision in `.forge-rev` — the same SHA CI builds against — or when that
checkout is not guarded (below). That skew would otherwise surface as type
errors in *this* repo's files with no hint that the real cause is another repo.
To resolve it, either build against the pin:

```sh
just forge-sync   # move ../../forge onto the pin (shared by every worktree),
                  # then rebuild the linked packages as it tells you to
```

or move the pin forward, which is how a new forge change reaches aciddog:

```sh
just forge-bump              # pin wiltaylor/forge main; `just forge-bump <rev>` for a specific one
git commit .forge-rev        # the bump is a normal aciddog commit
```

`forge-bump` refuses any commit that is not reachable from a branch on
`wiltaylor/forge`, so a forge commit you have not pushed yet can never be
pinned — that is the failure this pin exists to prevent. It asks
`wiltaylor/forge` directly rather than the sibling checkout's `origin`, so a
commit pushed only to a fork is refused too; CI cannot fetch that either.

The other half of the guard is `just forge-pin-audit`, which `just check` runs
for you:

```sh
just forge-pin-audit         # every workflow's forge checkout carries the pin
```

Every job that needs forge writes its own `actions/checkout` step, so a job
added on `main` while your branch is in flight rebases cleanly past the pin and
silently floats on `forge@main` again. The audit fails the build when any step
checking `wiltaylor/forge` out lacks `ref: ${{ needs.forge-rev.outputs.rev }}`
or sits in a job without `needs: forge-rev`. It runs in CI too, so it lands
before the merge rather than after.

### Nothing may commit into `../../forge`

That sibling checkout is **shared**: in the worktree pool every worktree builds
against the same `.tree/forge`. A commit made in it moves the checkout off the
pin, so `just check` goes red for everyone until someone syncs it back — which
is exactly what happened on 2026-07-29 (t-0a78c9e3f24a), for a commit whose
patch was already published.

```sh
just forge-guard-install     # install the guard (idempotent; `just forge-sync` does it too)
just forge-guard-check       # fail if it is missing, modified or bypassed
```

It is a `reference-transaction` hook in that clone, and the rule is one line:
the checkout may only point `HEAD` or a local branch at a commit a remote has
served. `git commit` (including `--no-verify` and `--amend`), `cherry-pick`,
`revert`, `merge` and `am` are refused; `fetch`, checking out a published commit,
`stash` and ref deletion are not. To get a forge change into aciddog, commit it
in **your own** forge clone, push it, then `just forge-bump <sha>` and
`just forge-sync` here.

It is a guardrail, not a lock — the hook is per-clone local state and can be
removed — so `just forge-check` verifies it on every run and says how to repair
it.

### The Rust toolchain pin (`.rust-rev`)

The same idea for the compiler. The agent container installs Fedora's
`rust`/`cargo`/`rustfmt`/`clippy`; CI used to install the newest stable
release. clippy gains lints every release, so `cargo clippy -- -D warnings`
could pass in the container and still fail CI. `.rust-rev` at the monorepo root
names the one version both sides use — CI's ten Rust jobs install it via
`dtolnay/rust-toolchain@master`, and the container ships it.

```sh
just rust-rev          # print the pinned version
just rust-check        # fail if this machine's rustc is not that version
just rust-bump         # repoint the pin at the local rustc, then commit .rust-rev
just rust-pin-audit    # every workflow's toolchain step carries the pin
```

All four live in the **monorepo root** justfile, and the root `just check` runs
`rust-check` and `rust-pin-audit` for you, ahead of every crate's `cargo fmt`/
`cargo clippy` — a toolchain off the pin makes those results stop predicting
CI, and that is worth saying before they run rather than after they pass. The
image build repeats the same comparison, so a Fedora rust bump fails the image
with the new version in the message instead of quietly reopening the gap.

The cost is stated plainly: CI now lints on 1.95.0 rather than latest stable,
giving up 9 lints that later releases added (none of which fire on this tree).
`aciddog-web/CLAUDE.md` records the full trade-off.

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
