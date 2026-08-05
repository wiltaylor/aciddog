# `ai-track` — task manager

Kanban boards, columns, **Tasks** and worklog. Tracked work that outlives any
one agent session, and that a human is expected to read.

**Design:** [`docs/design/track.md`](../docs/design/track.md) — not yet written.

## What it is not

- **Not an agent scheduler.** A Task is not a Job. Nothing here starts an agent
  or knows one is running; `ai-kennel` owns scheduled work.
- **Not a mail or chat system.** The archive fused boards, agents, mail and chat
  into one 12.2k-line daemon, and that fusion is the specific thing being
  undone.
- **Not an issue tracker replacement.** It is for work in flight, not for a
  project's public record.
