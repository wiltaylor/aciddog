---
name: aciddog
description: Control an aciddog installation with the `aciddog` CLI — discover bridge state, log in, create and manage workspaces, drive agents, kanban tasks, tests, packages and repos over the bridge HTTP API. Use when asked to set up, operate, inspect or automate aciddog, overall or per workspace.
user-invocable: true
argument-hint: [what to do with aciddog]
---

# Controlling aciddog with the `aciddog` CLI

aciddog is a self-hosted platform for driving AI coding agents: a web
**bridge** (the `aciddog-web` server) owns workspaces → tabs → panes, and
fronts the task daemon (kanban + mail), remote-control, package manager,
subscriptions and memory vaults. The `aciddog` binary is a pure HTTP client of that bridge — one
command surface for everything the web UI can do.

## Do you have access?

**Check this first.** If you are an agent, the CLI is usable only when
**both** `$ACIDDOG_TOKEN` and `$ACIDDOG_URL` are set in your environment:

```sh
[ -n "$ACIDDOG_TOKEN" ] && [ -n "$ACIDDOG_URL" ] && echo granted || echo "no grant"
```

- **Not set → you have not been granted aciddog API access.** Say so and
  stop. Do **not** run `aciddog login`, do not ask the user for a password,
  do not read credentials off disk, do not look for a token file. Access is
  granted by a human on your agent definition (`api { scope }` in the
  workspace's `workspace.wcl`, or the "aciddog API access" control in
  workspace settings); nothing you can do from here creates one.
- **Set →** `$ACIDDOG_TOKEN` is a scoped capability issued to your agent
  definition. It is either **global** (the whole installation) or limited to
  **one workspace**. `$ACIDDOG_URL` is the endpoint — always use it, never a
  hardcoded address.
- **403 "outside this agent's grant"** means the call is outside your scope.
  That is a boundary, not a bug: report it and move on. Do not retry it, do
  not reach for another route to the same thing, and do not edit
  `workspace.wcl` to widen your own grant.
- Never print, echo, log or forward the token, and never pass it on argv —
  the CLI picks it up from the environment by itself.

Your scope is enforced by the bridge, so you can simply try a call and read
the answer. `reference/routes.md` marks which routes are installation-wide
(always 403 for a workspace-scoped grant) so you can predict one first.

## Always start with discovery

```sh
aciddog status        # bridge URL, reachable?, auth mode, token state
aciddog state --json  # workspace/tab/pane snapshot (your workspace only,
                      # if your grant is workspace-scoped)
```

Connection settings: `--url` / `$ACIDDOG_URL` / `~/.config/aciddog-cli/config.wcl`
(default `http://127.0.0.1:8787`).

## Auth (interactive/human path — secondary)

This is how a **person** logs in from a terminal. If you are an agent with a
grant you already have credentials; skip this section entirely.

- `auth_enabled: false` (open mode) → no login needed, skip straight to work.
- Otherwise: `aciddog login <user>` with the password from `$ACIDDOG_PASSWORD`
  or `--password-stdin`. The token is stored and auto-attached (~24 h TTL;
  there is no refresh — on **exit code 3**, re-login).
- `aciddog whoami` confirms the identity; `--token`/`$ACIDDOG_TOKEN` override
  the store.

## Machine output contract

- Always pass `--json` when parsing output — it prints the exact response
  payload (envelopes already unwrapped), pretty-printed to stdout.
- Errors go to stderr. Exit codes: `0` ok · `1` API error (message = server's
  error string) · `2` usage · `3` auth (re-login) · `4` bridge unreachable.
- Workspace arguments accept an id **or a unique name**, and fall back to
  `$ACIDDOG_WORKSPACE` / `$HERDR_WORKSPACE_ID` when `-w` is omitted (the
  latter is set inside workspace terminals).

## Core workflows

Workspace lifecycle:

```sh
WS=$(aciddog workspace create myproj --json | jq -r .workspace_id)
aciddog repo add https://github.com/me/proj -w "$WS" --name proj
aciddog workspace close "$WS" --yes            # panes torn down, files stay
```

Agents (definitions live in the workspace's workspace.wcl; instances are
headless `aciddog-run` sessions):

```sh
aciddog agent def save coder -w "$WS" --harness claude \
  --prompt "Work tickets from the board." --model sonnet
aciddog agent spawn coder -w "$WS" --repo proj --new-worktree feat-x
aciddog agent list -w "$WS" --json             # defs + running instances
aciddog term read <pane-id> --strip-ansi       # eyes on any terminal pane
aciddog agent stop <pid> -w "$WS"
```

Complex definitions (vault/remote grants) are easiest via
`--from-json` with the full request body — see `reference/routes.md`.

Granting a definition aciddog API access ("meta agent") — a human decision,
and `--api-scope global` hands out the keys to the whole installation:

```sh
aciddog agent def save ops -w "$WS" --harness claude --api-scope workspace
aciddog agent def save ops -w "$WS" --harness claude --api-scope none   # revoke
```

Instances of a granted definition are spawned with `$ACIDDOG_TOKEN` and
`$ACIDDOG_URL` already exported; the bridge enforces the scope on every call.
A workspace-scoped agent cannot widen its own grant through the API. It can
still edit `workspace.wcl` by hand — the grant is a guard-rail against
accidental blast radius, not a sandbox.

Tasks + mail (the kanban column a card sits in IS its status; the rightmost
column is done):

```sh
aciddog task add "Fix login bug" -w "$WS" --description "details…"
aciddog task board show -w "$WS" --json        # columns + tasks
aciddog task assign t-xxxx coder               # triggers agent pickup
aciddog task move t-xxxx <column-id>
aciddog mail unread && aciddog mail inbox      # agent ↔ user mail
aciddog mail send <agent-id> "status?" --task t-xxxx
```

Chat sessions (multi-agent conversations with any agent definitions, mailbox
or not; participants reply only when they have something to add):

```sh
aciddog chat create "Design review" -w "$WS" --agent coder --agent reviewer
aciddog chat post ch-xxxx "How should we split this work?"
aciddog chat show ch-xxxx                      # the thread so far
aciddog chat close ch-xxxx                     # stops spun-up participants
```

Tests (long-running suites declared per workspace):

```sh
aciddog test save e2e -w "$WS" --command "just test" --repo proj
aciddog test run e2e -w "$WS" --follow         # streams output; exit 0 iff passed
```

Cron jobs (scheduled scripts/mail/tickets; defined in workspace settings or
as `cron` blocks in workspace.wcl — create via `api POST
/api/workspace/cron_def/save`, see `reference/routes.md`):

```sh
aciddog cron list -w "$WS"                     # schedules + last-run status
aciddog cron run morning-report -w "$WS"       # fire now; exit 0 iff it succeeded
```

Packages and subscriptions:

```sh
aciddog pkg harness list                       # installed agent CLIs
aciddog pkg install my-skills --scope user
aciddog subman accounts
```

Updating aciddog itself (**installation-wide — needs a global grant**):

```sh
aciddog update status                          # source commit, installed set, updater, history
aciddog update run --follow                    # rebuild aciddog's binaries and hot-swap them
aciddog update stage ghcr.io/wiltaylor/aciddog-web:abc1234 --follow   # preflight a candidate
aciddog update run --kind image --follow       # drain + swap the container onto it
aciddog update rollback [--kind image]         # back to the previous set/pin
```

Read this before running one:

- **`--kind binaries` (the default) restarts the bridge you are talking to.**
  That is the update working, not failing. `--follow` rides it out and reports
  the outcome once the bridge is back; without `--follow`, poll
  `aciddog update status`. A build takes minutes.
- It builds from a **clean checkout** and refuses a dirty one. Commit first —
  `aciddog update status` shows the checkout, its commit and whether it is
  dirty, so check that before starting anything.
- **`--kind image` replaces the whole container.** Your own session ends with
  it. Tickets, worklogs and worktrees are on persistent volumes and survive;
  in-flight agent turns do not. Only use it for changes the image itself
  provides (OS packages, toolchains) — a code change needs only `binaries`.
- A candidate image must pass preflight before it can be swapped to, and the
  updater only accepts repositories on its allowlist. Both refusals are
  boundaries, not bugs: report them rather than routing around them.
- Every run is attributed to you by name and mailed to the user's inbox.

Waiting for changes: `aciddog events --topics task_changed,state_changed`
streams NDJSON `{topic, data}` lines from the bridge event bus (Ctrl-C to
stop; prefer polling with `--json` reads for one-shot checks).

## Escape hatch

Any route without a subcommand:

```sh
aciddog api GET  /api/bridge/info
aciddog api POST /api/workspace/create '{"name":"x"}'
aciddog api POST /api/pkg/install @body.json     # @file or - for stdin
```

The full route ↔ subcommand table is in `${CLAUDE_SKILL_DIR}/reference/routes.md`;
end-to-end playbooks with expected JSON shapes are in
`${CLAUDE_SKILL_DIR}/reference/recipes.md`.

## Cautions

- `workspace close` and `task board rm` require `--yes` — they destroy live
  state. Files on disk survive a workspace close.
- `aciddog events` streams from forge's own event routes, which sit outside
  the API-grant policy layer: it is **user-only**. An agent capability gets
  401 there — poll with `--json` reads instead.
- Secrets never go on argv: `gitcred save --secret-file/--secret-stdin`,
  `subman login-key --key-file/--key-stdin`, `login --password-stdin`.
- Interactive subscription OAuth logins aren't wrapped — run
  `aciddog-subman login <provider>` on the host or use a web-UI login pane.
- `pkg` mutations, `subman discover-models` and `pkg draft push` can take
  minutes; the CLI already uses long timeouts for them.
