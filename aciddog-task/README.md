# aciddog-task

Agent task manager: a kanban board, agent registry, ephemeral agents and
mailboxes behind a single-user Unix-socket daemon.

- **Daemon** — `aciddog-task daemon` (foreground). Owns `state.json`
  (`~/.local/share/aciddog-task`), listens on
  `$XDG_RUNTIME_DIR/aciddog-task/daemon.sock` (override: `ACIDDOG_TASK_SOCKET`)
  speaking newline-delimited JSON-RPC 2.0. `subscribe` streams change events.
- **Board** — columns with transition rules (`column allow <from> <to>...`;
  empty = no moves out) and a `terminal` column that completes tasks. Tasks
  carry a description, subtasks (by parent), a worklog and one assignee.
- **Agents** — persistent agents are aciddog-run sessions that register
  themselves (`aciddog-run run claude --task-agent <name>`, or the
  `runner { task { … } }` config block). The web UI can assign a workspace
  agent definition to a ticket, creating a fresh task-owned instance in the
  ticket's reusable repository worktree. It stops after completion, unassignment
  or handoff once it becomes idle.
- **Mailboxes** — `mail send <user|agent> <body>`; agents' unread mail is typed
  into their terminal by aciddog-run's idle driver, which also nudges an idle
  agent to continue or complete its assigned task.

## Quick start

```sh
aciddog-task daemon &                        # start the daemon
aciddog-task board                           # default Backlog→…→Done board
aciddog-task task add "fix the login bug" --desc "details…"
aciddog-run run --detach --task-agent worker claude
aciddog-task task assign t-xxxx --agent worker      # direct CLI assignment
aciddog-task mail send worker-xxxx "focus on the tests first"
aciddog-task watch                           # stream change events
```

Inside an agent session the CLI knows who it is (`ACIDDOG_TASK_AGENT`):
`mail inbox`, `mail send user "…"`, `task list --mine`, `task log <id> "…"`,
`task done <id>`.

Tasks carry file attachments (any type, 10 MiB cap): `task attach add <id>
<path>`, `task attach list <id>`, `task attach get <id> <name>` (text prints
to stdout, binary is written to the cwd; `--out <path>` / `--out -` override),
`task attach rm <id> <name>`, and `task log <id> "…" --attach <path>` to link
a file to a worklog entry. Blobs live in the daemon's data dir under
`attachments/<task-id>/`.

The aciddog-web bridge proxies the daemon at `/api/task/*` and shows the
board, mailboxes and agents in the Tasks section.

Config (`~/.config/aciddog-task/config.wcl`, optional):

```wcl
task {
  prune_days = 30           // default age for `mail prune` (CLI --older-than overrides)
}
```
