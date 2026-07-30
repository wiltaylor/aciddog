# aciddog-cli

Umbrella CLI (`aciddog`) for agentic control of aciddog: a pure HTTP client of
the aciddog-web bridge, built so a top-level agent (or a human) can set up and
drive the whole environment — overall and per workspace — from a terminal.

- **Bridge** — talks only to the `aciddog-bridge` HTTP API (default
  `http://127.0.0.1:8787`). Everything the web UI can do, the CLI can do:
  workspaces, tabs/panes, agent definitions and instances, kanban tasks and
  mail, tests, repos/worktrees, packages, subscriptions, environments,
  remote-control, memory vaults, chat logs, webhooks.
- **Auth** — forge JWT login (`aciddog login <user>`; token stored 0600 at
  `~/.local/state/aciddog-cli/token.json`). A bridge without
  `FORGE_JWT_SECRET` runs in open mode: no login needed, `aciddog status`
  tells you which mode you're in.
- **Output** — human-readable by default, `--json` for the exact payload.
  Exit codes: `0` ok, `1` API error, `2` usage, `3` auth (re-login), `4`
  bridge unreachable. Errors go to stderr.
- **Escape hatch** — `aciddog api <METHOD> <path> [body|@file|-]` reaches any
  bridge route that has no dedicated subcommand, with the raw wire response.
- **Skill** — `skills/aciddog/` teaches an agent how to drive the tool
  (also linked at the repo root as `.claude/skills/aciddog`).

## Quick start

```sh
aciddog status                          # bridge reachable? auth mode? token?
aciddog login wil --password-stdin      # skip in open mode
aciddog workspace create myproject      # prints the workspace id
aciddog repo add https://github.com/me/proj -w myproject
aciddog agent def save coder -w myproject --harness claude --prompt "Work the board."
aciddog agent spawn coder -w myproject --repo proj --new-worktree feature-x
aciddog task add "Fix the login bug" -w myproject
aciddog task board show -w myproject
aciddog api GET /api/bridge/info        # anything else, raw
```

## Configuration

Precedence (first match wins):

| What  | Sources |
| ----- | ------- |
| URL   | `--url` → `$ACIDDOG_URL` → `cli { url }` in config.wcl → `http://127.0.0.1:8787` |
| Token | `--token` → `$ACIDDOG_TOKEN` → stored login (dropped when its URL differs or it expired) → none |
| Workspace | `-w/--workspace <id\|name>` → `$ACIDDOG_WORKSPACE` → `$HERDR_WORKSPACE_ID` |

Optional config file `~/.config/aciddog-cli/config.wcl`:

```wcl
cli {
  url = "http://127.0.0.1:8787"
  timeout_secs = 30
}
```

Every key must sit inside the `cli { }` block — a bare `url = "…"` at document
root is valid WCL but is not config, so it is ignored. Anything the loader
ignores (root-level keys, unknown keys, unknown blocks, wrong-typed values) gets
a non-fatal `aciddog: warning:` on stderr naming the file.

Dir overrides for tests: `ACIDDOG_CLI_CONFIG_DIR`, `ACIDDOG_CLI_STATE_DIR`,
`ACIDDOG_CLI_HOME_OVERRIDE`.

### Agent API grants ("meta agents")

An agent definition can be granted access to aciddog itself with
`agent def save --api-scope workspace|global` (`none` revokes). Instances of a
granted definition are spawned by the bridge with **`$ACIDDOG_TOKEN`** (an
opaque, revocable capability — not a forge JWT) and **`$ACIDDOG_URL`** already
in their environment, so the CLI needs no login there.

The token is delivered once, at spawn, so **granting or widening api access
reaches an instance at its next spawn** — an already-running one keeps the
access it started with (no token in its environment means `aciddog` still
returns 401 there). Narrowing or revoking, by contrast, drops the capability
immediately, running instances included. The same rule covers the vault and
remote-machine grants: a save that leaves a grant unchanged or wider does not
disturb the credentials a live instance is holding.

The bridge enforces the scope server-side. A `workspace` grant reaches only
the workspace its definition lives in; anything else is
**403 `outside this agent's grant`** (exit 1), and `GET /api/state` comes back
filtered to that workspace rather than refused. A `global` grant reaches the
whole installation. Enforcement requires `FORGE_JWT_SECRET` on the bridge — in
open mode the grant is issued but every route is open to everyone anyway.

For an agent, **no `$ACIDDOG_TOKEN` + `$ACIDDOG_URL` means no access**: there
is nothing to log in to. See `skills/aciddog/SKILL.md`.

Secrets never ride on argv: `gitcred save` takes
`--secret-file/--secret-stdin`, `subman login-key` takes
`--key-file/--key-stdin`, `login` prefers `$ACIDDOG_PASSWORD` or
`--password-stdin`.

## Command groups

`status login logout whoami api info health state events` — discovery, auth,
escape hatch, snapshot and the event stream (`events` prints NDJSON
`{topic, data}` lines over the bridge WebSocket).

`workspace tab pane layout desktop` — the session model. `pane open --kind
terminal --agent claude` starts an agent pane; `pane image` hands a file to a
pane's agent; `term read <pane>` captures a terminal pane's screen.

`agent script test cron runner` — workspace.wcl definitions: agents
(spawn/stop/attach headless instances; `agent def save --from-json` takes the
full definition shape), column scripts, test suites (`test run --follow`
streams output and exits non-zero unless the run passes), and cron jobs
(`cron list` shows schedules + last-run status; `cron run <name>` fires one
now and exits non-zero unless it succeeds).

`task mail` — the kanban proxy: boards, columns, tags, tasks (add/show/edit/
move/assign/block/answer/log/attachments) and mailboxes.

`repo gitcred fs git` — workspace repos + worktrees, named git credentials,
bridge-confined file and git reads.

`pkg subman env remote memory chatlog webhook` — package/harness manager
(including the full `pkg draft` authoring surface), subscription accounts,
env/remote-control daemon passthroughs, memory vaults, chat logs, and webhook
delivery testing (`webhook send` authenticates with the hook's own secret,
never the JWT).

Interactive subscription OAuth logins are not wrapped — run
`aciddog-subman login <provider>` on the host, or open a login pane from the
web UI.

## Development

```sh
just aciddog-cli check    # fmt --check, clippy -D warnings, tests
just aciddog-cli run -- status
```

Tests spin up a stub axum bridge on an ephemeral port and drive the real
binary against it (`tests/e2e_http.rs`) — no running aciddog needed.
