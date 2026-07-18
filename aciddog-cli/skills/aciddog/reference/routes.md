# Bridge route ↔ `aciddog` subcommand map

Every bridge HTTP route and the subcommand that wraps it. Routes marked
*escape hatch* have no subcommand — reach them with
`aciddog api <METHOD> <path> [body]`. GETs take query params; every mutation
is POST JSON (snake_case). Success bodies are raw JSON on bridge routes and
`{ok:true,data}` envelopes on forge routes (login/me/health/events) — the CLI
unwraps both; `aciddog api` shows the raw wire form.

## Discovery, auth, events

| Route | Command |
| ----- | ------- |
| `GET /api/health` | `aciddog health` / `aciddog status` |
| `POST /api/auth/login` | `aciddog login <user>` |
| `GET /api/auth/me` | `aciddog whoami` |
| `GET /api/bridge/info` | `aciddog info` |
| `GET /api/state` | `aciddog state [-w ws]` (also `workspace list`, `test list`) |
| `GET /api/ws` (WebSocket) | `aciddog events [--topics a,b]` |
| `GET /api/events` (SSE) | `aciddog events --sse` |

## Workspaces, tabs, panes, layout

| Route | Command |
| ----- | ------- |
| `POST /api/workspace/create` | `workspace create [NAME]` |
| `POST /api/workspace/close` | `workspace close <WS> --yes` |
| `POST /api/workspace/rename` | `workspace rename <WS> <NAME>` |
| `POST /api/workspace/package/add` | `workspace package add <NAME> -w …` |
| `POST /api/workspace/package/remove` | `workspace package rm <NAME> -w …` |
| `POST /api/workspace/packages/sync` | `workspace package sync -w …` |
| `POST /api/tab/create\|close\|rename` | `tab create\|close\|rename` |
| `POST /api/pane/open` | `pane open <TAB> --kind … [--agent <harness>]` |
| `POST /api/pane/close\|rename\|focus\|move\|set_url` | `pane close\|rename\|focus\|move\|set-url` |
| `POST /api/agent/image` | `pane image <PANE> <FILE>` (base64, 32 MB max) |
| `POST /api/layout/ratio` | `layout ratio <TAB> <SPLIT> <RATIO>` |
| `POST /api/desktop/ensure` | `desktop ensure -w …` |
| `GET /api/term/{pane_id}` (WebSocket) | `term read <PANE> [--strip-ansi]` |

## Agent/script/test/benchmark definitions + runner

| Route | Command |
| ----- | ------- |
| `GET /api/workspace/agents` | `agent list -w …` (also `script list`) |
| `POST /api/workspace/agent/spawn` | `agent spawn <DEF> -w … [--repo [--worktree\|--new-worktree]]` |
| `POST /api/workspace/agent/stop` | `agent stop <PID> -w …` |
| `POST /api/workspace/agent/attach` | `agent attach <PID> -w … [--tab]` |
| `POST /api/workspace/agent_def/save` | `agent def save <NAME> -w … [--from-json]` |
| `POST /api/workspace/agent_def/delete` | `agent def rm <NAME> -w …` |
| `POST /api/workspace/script_def/save\|delete` | `script save\|rm` |
| `POST /api/workspace/test_def/save\|delete` | `test save\|rm` |
| `POST /api/test/run\|cancel` | `test run [--follow]` / `test cancel` |
| `GET /api/test/runs\|output` | `test runs` / `test output [--follow]` |
| `POST /api/workspace/benchmark_def/save\|delete` | `bench save\|rm` (defs also ride `/api/state` → `workspaces[].benchmarks`; `bench list`) |
| `POST /api/benchmark/run\|cancel` | `bench run [--follow]` / `bench cancel` |
| `GET /api/benchmark/runs\|output` | `bench runs [--benchmark]` / `bench output [--follow]` |
| `POST /api/workspace/cron_def/save\|delete` | *(api only; defs also ride `/api/state` → `workspaces[].crons`)* |
| `POST /api/cron/run` | `cron run <NAME> -w …` (`cron list` reads the state snapshot) |
| `GET /api/runner/harness-defaults` | `runner defaults` |
| `POST /api/runner/harness-default` | `runner set-default <HARNESS> --prompt … --mode …` |

`agent def save` full body (`--from-json`): `{workspace_id, name, harness,
model?, prompt?, system_prompt?, system_prompt_mode?, subscription?,
vaults: [{vault, access: "read"|"write"}], disabled_tools: [],
remotes: [{machine, elevation, interactive, blocked_commands}],
environments?: {templates, arbitrary, max_environments, ttl_minutes?},
pinned, task_worktree, mailbox, leader, prev_name?}`.

`benchmark_def save` body: `{workspace_id, name, command, repo?, dir?,
timeout_secs, env: ["K=V"], environment?: {template, ttl_minutes?},
cases: [{name, model?: {target, model, runner, port?, options: ["K=V"]},
subscription?, env: ["K=V"]}], prev_name?}` — at least one case; a case takes
a `model` (deployed via aciddog-model for the case, then destroyed) **or** a
`subscription` (passed through as `ACIDDOG_BENCH_SUBSCRIPTION`), not both.
Cases run sequentially; the command sees `ACIDDOG_BENCH{,_RUN,_CASE,
_MODEL*,_SUBSCRIPTION}` and reports metrics by printing
`ACIDDOG_BENCH_RESULT {json-object}` lines. CLI sugar: `bench save --case
<name>` for baseline cases, `--cases-json <array>` for full specs.

`cron_def save` body: `{workspace_id, name, enabled, prev_name?}` plus exactly
one trigger — `schedule` (5-field cron, local time) or `every` (`"15m"|"2h"|
"1d"`) — and exactly one action: `script` (a workspace script name), `mail:
{to, body}` (`to` = `"user"` or a mailbox definition name) or `ticket:
{title, description?, column?, board?}`.

## Tasks + mail (503 `taskd_unavailable` when the task daemon is down)

| Route | Command |
| ----- | ------- |
| `GET /api/task/info` | `task info` |
| `GET /api/task/board` / `boards` | `task board show` / `task boards` |
| `POST /api/task/board/create\|rename\|delete` | `task board create\|rename\|rm --yes` |
| `POST /api/task/create` | `task add <TITLE> -w … [--board --column --repo --tag]` |
| `GET /api/task/task` | `task show <ID>` |
| `POST /api/task/update\|delete\|move` | `task edit\|rm\|move` |
| `POST /api/task/assign\|unassign\|reassign` | `task assign\|unassign\|reassign` |
| `POST /api/task/block\|unblock` | `task block\|unblock` |
| `POST /api/task/questions/answer` | `task answer <ID> --question <QID> [--text\|--select]` |
| `POST /api/task/worklog` | `task log <ID> <TEXT> [--attach FILE]` |
| `POST /api/task/attachment/add\|get\|update\|remove` | `task attach add\|get\|update\|rm` |
| `POST /api/task/column/create\|update\|delete` | `task column add\|edit\|rm` (`--clear-*` send nulls) |
| `POST /api/task/tag/*` | `task tag add\|edit\|rm\|add-defaults` |
| `GET\|POST /api/task/defaults` | `task defaults show\|set <json>` |
| `GET /api/task/agents` | `task agents` |
| `POST /api/task/agent/deregister\|remove` | `task agent deregister\|rm` |
| `GET /api/task/mailboxes\|mailbox` | `mail unread` / `mail inbox [BOX]` |
| `POST /api/task/mailbox/send\|ack` | `mail send` / `mail ack` |
| `GET /api/task/chats\|chat` | `chat list -w …` / `chat show <ID>` |
| `POST /api/task/chat/create` | `chat create <TITLE> -w … --agent <DEF>...` |
| `POST /api/task/chat/post\|close` | `chat post <ID> <BODY>` / `chat close <ID>` |

`chat create` participants are mailbox-enabled agent definition names. Every
posted message fans out as mail to all participants except the author; pinned
participants answer from their standing instance, others are spun up for the
duration of the chat and stopped on `chat close`. Agents reply with
`aciddog-task chat post` (unix socket) only when they have something to add.

## Files, git, repos, credentials

| Route | Command |
| ----- | ------- |
| `GET /api/fs/list\|read`, `POST /api/fs/write` | `fs ls\|cat\|write` |
| `GET /api/git/status\|diff\|branch_status\|branch_diff` | `git status\|diff\|branch-status\|branch-diff` |
| `GET /api/repo/list\|info` | `repo list\|info` |
| `POST /api/repo/add\|remove\|fetch\|pull` | `repo add\|rm\|fetch\|pull` |
| `POST /api/repo/worktree/create\|delete` | `repo worktree add\|rm` |
| `GET /api/gitcred/list` | `gitcred list` |
| `POST /api/gitcred/save\|delete` | `gitcred save\|rm` (secret via file/stdin only) |

## Packages, drafts, subscriptions

| Route | Command |
| ----- | ------- |
| `GET /api/pkg/harnesses`, `POST /api/pkg/harness/*` | `pkg harness list\|install\|update\|discover-tools` |
| `GET /api/pkg/repos`, `POST /api/pkg/repo/*` | `pkg repo list\|add\|rm\|refresh` |
| `GET /api/pkg/packages\|available\|info\|subs\|status` | `pkg list\|available\|info\|subs\|status` |
| `POST /api/pkg/install\|remove\|update\|deploy\|undeploy\|promote` | `pkg install\|rm\|update\|deploy\|undeploy\|promote` |
| `GET\|POST /api/pkg/draft/*` | `pkg draft repos\|connect\|ensure\|reset\|tree\|cat\|write\|rm\|package …\|item …\|skill …\|push` |
| `GET /api/subman/accounts\|usage` | `subman accounts\|usage` |
| `POST /api/subman/switch\|import\|remove\|models\|harnesses\|discover_models\|login_key` | `subman switch\|import\|rm\|set-models\|set-harnesses\|discover-models\|login-key` |

Package target flags (install/rm/update/deploy/undeploy/list/status/promote):
`--scope user|project|sub`, `--workspace-root <dir>` (project),
`--sub-harness <h> --sub-account <a>` (sub).

## Daemon passthroughs, memory, chatlogs, webhooks

| Route | Command |
| ----- | ------- |
| `POST /api/env/call` | `aciddog env call <METHOD> [PARAMS]` + sugar `env info\|templates\|hosts\|list\|destroy` (allowlist: info, template.list, host.list, env.list, env.destroy) |
| `POST /api/remote-control/call` | `aciddog remote call …` + sugar `remote info\|machines\|machine-rm\|transcripts\|transcript-read\|transcript-rm` (allowlist: info, pair.create, pair.approve, machine.list/connect/probe_ssh/add_ssh/delete, transcript.list/read/delete) |
| `POST /api/model/call` | `aciddog model call <METHOD> [PARAMS]` + sugar `model targets\|probe\|target-save\|target-rm\|registries\|registry-save\|registry-rm\|registry-catalog\|registry-tags\|registry-files\|runner-manifest\|hf-search\|hf-files\|hf-import\|imports\|import-cancel\|runners\|runner-save\|runner-rm\|models\|model-save\|model-rm\|installed\|pulls\|pull\|pull-cancel\|pull-retry\|deploys\|deploy\|deploy-defs\|deploy-def-save\|deploy-def-rm\|activate\|deactivate\|status\|logs\|destroy\|gc` (allowlist: info, target.list/probe/save/delete, runner.list/save/delete, model.list/save/delete/installed/gc, regcred.save/list/delete/assign, registry.save/list/delete/catalog/tags/files/runner_manifest, import.hf_search/hf_files/start/list/cancel, pull.start/list/get/cancel/retry, deploydef.save/list/delete/activate/deactivate, deploy.create/list/status/logs/destroy) |
| `GET /api/memory/vaults`, `POST /api/memory/vault/create\|delete` | `memory vaults` / `memory vault create\|rm --scope global\|workspace` |
| `GET /api/chatlogs\|read\|asset`, `POST /api/chatlogs/delete` | `chatlog list\|read\|asset\|rm` |
| `POST /api/webhook/{ws}/{hook}` | `webhook send <WS> <HOOK> --body … (--hook-token \| --sign-secret-file)` — hook-secret auth, never the JWT |

## Escape-hatch-only routes (deliberately unwrapped)

- `POST /api/preview/session`, `ANY /preview/{*target}` — browser preview
  cookie machinery; a CLI can hit target URLs directly.
- `GET /api/remote-control/connect` — binary Noise relay for native
  remote-control endpoints (not JSON).
- `GET /api/remote-control/endpoint-binary/{arch}?code=<pairing-code>` —
  static endpoint binary download (arch `x86_64|amd64|aarch64|arm64`),
  authenticated by a live pairing code (checked without consuming), not the
  JWT — it is `curl`ed from machines being onboarded.
- `POST /api/remote-control/endpoint/install-ssh` — JWT-authenticated
  SSH push-install of an endpoint (`{host, port?, username, password,
  host_key, name}` → `{paired, output_tail}`); a dedicated route (never the
  `call` passthrough) so the password stays out of the generic surface.
- `GET /api/desktop/vnc` — binary VNC widget stream.
- `pane open`'s `subman_login` field — interactive OAuth pane, web-UI only.
