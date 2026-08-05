# `aciddog-core` — shared harness identity

The one library in the workspace, and the only crate any tool may depend on. It
owns **harness identity and nothing else**:

- which harnesses exist (claude code, codex, copilot cli, pi, omp, opencode)
- how to discover their binaries
- how to detect their versions
- their canonical config and credential paths

No binary. It is deliberately thin — a shared *catalogue*, not a shared runtime.

**Design:** [`docs/design/core.md`](../docs/design/core.md) — not yet written.

## What it is not

- **Not a harness abstraction layer.** Behaviour stays with whoever needs it:
  spawning, PTY handling and credential flow live in `ai-handler`; settings
  formats and deploy targets live in `ai-fetch`. This crate says *where claude
  code keeps its config*, never *how to configure claude code*.
- **Not a dumping ground for anything two tools happen to share.** The monolith
  quadruplicated harness knowledge across four crates, and the fix is one narrow
  owner for the narrow thing — not one broad owner for everything. A second
  shared library needs its own justification, not this one's precedent.
- **Not a dependency any tool is required to take.** A tool that has no need to
  name a harness should not depend on it.
