# Playbooks

Copy-paste command sequences for the common top-level-agent jobs. All assume
`aciddog status` already showed a reachable bridge (and a login when auth is
enabled). Use `--json` + `jq` for every value you need to reuse.

## 1. Bring up a fresh workspace and put an agent to work on a ticket

```sh
# Create the workspace and clone the code.
WS=$(aciddog workspace create acme --json | jq -r .workspace_id)
aciddog repo add https://github.com/me/acme -w "$WS" --name acme --json
# (private repo? first: aciddog gitcred save gh --kind github_token --secret-stdin)

# Define a worker agent. Task launches default into the ticket's worktree.
aciddog agent def save worker -w "$WS" --harness claude \
  --prompt "Pick up your assigned ticket, implement it, move the card when done."

# Create the ticket, bound to the repo (reserves worktree = task id).
TASK=$(aciddog task add "Add health endpoint" -w "$WS" \
  --description "GET /health returning 200" --repo acme --json | jq -r .task.id)

# Assign it — the bridge spawns/mails the agent; pickup creates the worktree.
aciddog task assign "$TASK" worker

# Watch progress.
aciddog task show "$TASK" --json | jq '{column: .task.column, assignee: .task.assignee, blocked: .task.blocked}'
aciddog events --topics task_changed,agent_state   # or poll `task show`
```

Expected shapes: `workspace create` → `{"workspace_id":"w-…"}`; `task add` →
`{"task":{"id":"t-…","column":"c-…",…}}`; `task show` → `{"task":{…},
"children":[…]}` with `worklog`, `questions`, `attachments` arrays on the task.

If the task gets blocked with questions:

```sh
aciddog task show "$TASK" --json | jq '.task.questions'
aciddog task answer "$TASK" --question <qid> --text "Use axum, mount at /health"
```

## 2. Survey what every agent is doing

```sh
aciddog state --json | jq '[.workspaces[] | {id, name}]'
for ws in $(aciddog state --json | jq -r '.workspaces[].id'); do
  aciddog agent list -w "$ws" --json | jq --arg ws "$ws" \
    '{workspace: $ws, sessions: [.sessions[] | {pid, agent_name, state, cwd}]}'
done
aciddog mail unread --json          # {"counts": {"user": 2, "a-…": 1}}
aciddog mail inbox --json           # the user's inbox; ack with: aciddog mail ack <id>…
```

Session `state` values: `idle | working | blocked | waiting_subagents |
error | auth` (null before the monitor connects). A `blocked` agent usually
asked a task question or sent mail. `auth` means the harness cannot reach its
provider (expired login, rejected key, exhausted credit); it is *latched* —
nothing the harness reports clears it, only the user typing in an attached
pane or `POST /api/workspace/agent/clear_auth`. To see an agent's actual screen:

```sh
aciddog state --json | jq '[.panes[] | select(.agent != null) | {id, workspace_id, agent, agent_state}]'
aciddog term read <pane-id> --strip-ansi | tail -40
```

Headless (pane-less) instances can be attached first:
`aciddog agent attach <pid> -w <ws> --json` → returns the new pane.

## 2b. Run a chat session across several agents

```sh
# Participants are agent definitions — a mailbox is not required. Pinned defs
# answer from their standing instance; every other participant gets its own
# instance for this chat, independent of its mail and ticket work.
CH=$(aciddog chat create "Release planning" -w "$WS" \
  --agent coder --agent reviewer --json | jq -r .chat.id)
aciddog chat post "$CH" "What's left before we can cut 1.4?"
# Replies arrive asynchronously — agents post only when they have something
# to add. Poll the thread or watch task_changed events (kind chat.message):
aciddog chat show "$CH"
aciddog chat close "$CH"        # stops the spun-up participants
```

## 3. Run a workspace test suite and read the results

```sh
aciddog test save e2e -w "$WS" --command "just test" --repo acme --timeout-secs 1800
aciddog test run e2e -w "$WS" --follow      # streams output; exits 0 iff passed
```

Non-blocking variant:

```sh
RUN=$(aciddog test run e2e -w "$WS" --json | jq -r .run.id)
aciddog test runs -w "$WS" --json | jq '.runs[0]'   # status: running|passed|failed|error|timeout|cancelled
aciddog test output "$RUN" -w "$WS" --json | jq -r .data
aciddog test cancel "$RUN" -w "$WS"                 # if needed
```

## 4. Wire up automation: columns that dispatch, webhooks that file mail

```sh
BOARD=$(aciddog task boards -w "$WS" --json | jq -r '.boards[0].id')
# A card entering "In Progress" auto-launches the worker definition:
aciddog task column add "$BOARD" "In Progress" --agent worker --max-tasks 2
# Deliver a test payload to a workspace.wcl webhook (hook secret, not JWT):
aciddog webhook send "$WS" github --body @payload.json --sign-secret-file ./hook.secret --event push
```

## 5. Install tooling for agents (packages + harnesses)

```sh
aciddog pkg harness list --refresh --json      # which agent CLIs are installed
aciddog pkg harness install claude
aciddog pkg available --json | jq '.results // .packages'
aciddog pkg install my-skills --scope user     # global deploy
# Declarative per-workspace install (persists in workspace.wcl, auto-synced):
aciddog workspace package add my-skills -w "$WS" --repo <pkg-repo>
```

## Recovery cheat-sheet

| Symptom | Fix |
| ------- | --- |
| exit 4, "bridge not reachable" | wrong `--url`/`$ACIDDOG_URL`, or aciddog-web isn't running |
| exit 3 | token expired/missing → `aciddog login <user>` |
| `$ACIDDOG_TOKEN`/`$ACIDDOG_URL` unset (agent) | you have no aciddog API grant — say so and stop; do **not** `login` |
| exit 1, 403 "outside this agent's grant" | your capability is workspace-scoped and this call isn't — report it, don't retry or route around it (`reference/routes.md` lists what's reachable) |
| exit 1, 403 "conflicting values for …" | the request sent one parameter twice with two values (query string vs JSON body); send it once |
| exit 3 on `aciddog events` with an agent token | `/api/events` is forge-owned and user-only — poll `--json` reads instead |
| exit 1, "task daemon is offline" | start it: `aciddog-task daemon` (host-side) |
| 409 on `test run` | that suite is already running → `test runs` + `test cancel` |
| 409 on `task unblock` | open questions → `task show` + `task answer` |
| workspace name "ambiguous" | two workspaces share the name → use the id |
