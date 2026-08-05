# `ai-fetch` — package manager

Authors and deploys packages of harness configuration: settings, MCP server
entries, hooks, skills and prompts, to user or project scope, across six
harnesses that agree on almost none of it.

**Design:** [`docs/design/fetch.md`](../docs/design/fetch.md) — not yet written.

## What it is not

- **Not a runtime component.** It writes files and then it is gone. Nothing it
  deploys should require it to be running, and no other tool should call it to
  get work done.
- **Not a universal translator.** A generic settings tier can only cover what is
  genuinely portable, and the research says that is much less than it looks:
  only one harness can set environment variables from config, and two cannot
  persist a tool-permission rule at all. Where translation would be a lie, it
  refuses rather than approximating.
- **Not a session launcher.** Per-session, throwaway injection at invocation
  time is `ai-handler`'s. This is the persistent, on-disk half.
