# `ai-recall` — memory

Store and recall what an agent should not have to be told twice: scoping,
indexing, and a recall model that returns the right thing without being asked
precisely. A **capability tool** — it ships both an agent-usable CLI and a
toolbox provider adapter, and works fully through either.

**Design:** [`docs/design/recall.md`](../docs/design/recall.md) — not yet written.

## What it is not

- **Not a harness's own memory feature.** Those are per-harness and unportable;
  the point of this one is that it is the same memory whichever agent CLI is
  running.
- **Not a document store or a general-purpose vector database.** It has a recall
  model, and what it will not store is as much a design decision as what it
  will.
- **Not toolbox-only.** The adapter is one of two front doors, not the tool.
