# `ai-handler` — agent runner

Runs a **harness** — a concrete agent CLI (claude code, codex, copilot cli, pi,
omp, opencode) — as a supervised session. Spawns it, monitors it, and owns the
credentials it needs, including watching for OAuth token refreshes and fanning
them out to every live instance.

**Design:** [`docs/design/handler.md`](../docs/design/handler.md) — not yet written.

## What it is not

- **Not a config mutator.** It is a launcher. Per-session hooks and MCP servers
  go in at invocation time with zero writes to the user's config files; where a
  harness makes that impossible, that is a fact about the harness to be designed
  around, not a licence to edit files under `~`.
- **Not a scheduler.** It runs the session in front of it. Deciding *which*
  sessions run, when, and how many, belongs to `ai-kennel`.
- **Not an accounts tool.** Credentials live here rather than in a separate
  tool, because refresh-and-fan-out is a runtime concern only the process
  supervising the sessions can do.
- **Not a harness catalogue.** Which harnesses exist and where their binaries
  are is `aciddog-core`'s. Spawning, PTY handling and credential flow are this
  crate's, and stay here.
