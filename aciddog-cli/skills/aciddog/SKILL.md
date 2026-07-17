---
name: aciddog
description: Control an aciddog installation with the `aciddog` CLI — discover bridge state, log in, create and manage workspaces, drive agents, kanban tasks, tests, packages, repos and environments over the bridge HTTP API. Use when asked to set up, operate, inspect or automate aciddog, overall or per workspace.
user-invocable: true
argument-hint: [what to do with aciddog]
---

# Controlling aciddog with the `aciddog` CLI

aciddog is a self-hosted platform for driving AI coding agents: a web
**bridge** (the `aciddog-web` server) owns workspaces → tabs → panes, and
fronts the task daemon (kanban + mail), env daemon (ephemeral docker/vmlab
environments), remote-control, package manager, subscriptions and memory
vaults. The `aciddog` binary is a pure HTTP client of that bridge — one
command surface for everything the web UI can do.

## Always start with discovery

```sh
aciddog status        # bridge URL, reachable?, auth mode, token state
aciddog state --json  # the full workspace/tab/pane snapshot
```

Connection settings: `--url` / `$ACIDDOG_URL` / `~/.config/aciddog-cli/config.wcl`
(default `http://127.0.0.1:8787`).

## Auth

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

Complex definitions (vault/remote/environment grants) are easiest via
`--from-json` with the full request body — see `reference/routes.md`.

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

Chat sessions (multi-agent conversations; messages fan out to every
participant, who reply only when they have something to add):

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

Benchmarks (compare local model configs/subscriptions; cases run
sequentially, model cases deploy via aciddog-model and are destroyed after —
the command reports metrics by printing `ACIDDOG_BENCH_RESULT {json}` lines):

```sh
aciddog bench save models -w "$WS" --command "python bench.py" \
  --cases-json '[{"name":"qwen","model":{"target":"dgx","model":"qwen2.5-7b","runner":"vllm"}},
                 {"name":"cloud","subscription":"claude/work"}]'
aciddog bench run models -w "$WS" --follow     # exit 0 iff every case passed
aciddog bench runs -w "$WS" --json             # per-case status + metrics
```

Cron jobs (scheduled scripts/mail/tickets; defined in workspace settings or
as `cron` blocks in workspace.wcl — create via `api POST
/api/workspace/cron_def/save`, see `reference/routes.md`):

```sh
aciddog cron list -w "$WS"                     # schedules + last-run status
aciddog cron run morning-report -w "$WS"       # fire now; exit 0 iff it succeeded
```

Packages, subscriptions, environments:

```sh
aciddog pkg harness list                       # installed agent CLIs
aciddog pkg install my-skills --scope user
aciddog subman accounts
aciddog env templates && aciddog env list      # ephemeral environments
```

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
- Secrets never go on argv: `gitcred save --secret-file/--secret-stdin`,
  `subman login-key --key-file/--key-stdin`, `login --password-stdin`.
- Interactive subscription OAuth logins aren't wrapped — run
  `aciddog-subman login <provider>` on the host or use a web-UI login pane.
- `pkg` mutations, `subman discover-models` and `pkg draft push` can take
  minutes; the CLI already uses long timeouts for them.
