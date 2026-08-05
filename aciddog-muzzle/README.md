# `ai-muzzle` — toolbox

A daemon hosting pluggable tool providers, served to an agent as its single MCP
endpoint. Being the *only* endpoint is the point: it is what makes "this agent
can only reach the sandbox" enforced rather than merely configured.

**Design:** [`docs/design/muzzle.md`](../docs/design/muzzle.md) — not yet written.

## What it is not

- **Not a harness launcher.** Pointing a harness at this daemon, and stripping
  the harness's native tools so this is genuinely the only route out, is
  `ai-handler`'s job. This crate serves whoever connects.
- **Not the home of the capabilities it serves.** Remote control and memory are
  their own tools with their own CLIs; they appear here through a provider
  adapter. A capability that only works inside the toolbox is a bug.
- **Not a policy database.** What a given agent is allowed to reach is decided
  by whoever starts it, not stored and administered here.
