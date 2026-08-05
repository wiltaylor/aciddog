# `ai-kennel` — orchestrator

A scheduling daemon for **Jobs**: ephemeral agents that do a job and finish, and
permanent agents that idle waiting for work. Reachable through a `kubectl`-style
CLI that schedules Jobs and attaches to running sessions.

**Design:** [`docs/design/kennel.md`](../docs/design/kennel.md) — not yet written.

## What it is not

- **Not a web UI, and not a browser surface of any kind.** The CLI is the whole
  access story. This was a deliberate reversal — an earlier plan had a small web
  UI here, and dropping it removed the last browser surface from the project.
- **Not a task tracker.** A Job is ephemeral orchestrator work. A **Task** is a
  tracked unit on a kanban board and belongs to `ai-track`. Neither tool models
  the other's noun.
- **Not a harness runner.** It decides what runs; `ai-handler` runs it.
