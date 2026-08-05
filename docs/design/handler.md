# `ai-handler` — agent runner

> **Not yet written.** Cut into three facets, each its own ticket: [session lifecycle, monitoring and popups](https://github.com/wiltaylor/aciddog/issues/52), [credentials, multi-account and token sync](https://github.com/wiltaylor/aciddog/issues/53), and [tool control and toolbox mode](https://github.com/wiltaylor/aciddog/issues/54). The doc is done only when all three close.
>
> Fill it against [`TEMPLATE.md`](TEMPLATE.md), which explains what each of the
> six sections is for and why there are only six.

## Purpose and non-goals

_Seeded:_ credentials live here rather than in a separate accounts tool, because
watching for OAuth refreshes and fanning them out to live harness instances is a
runtime concern. Multi-account makes it harder still.

## Interface surface

## What it knows about other tools

_Seeded:_ it is a **launcher, not a config mutator** — both codex and copilot
take per-session hooks and MCP servers with zero writes to user config
(`../research/per-session-injection.md`).

## Domain nouns

## Salvage from the archive

_Seeded:_ `aciddog-run` was the most-invoked binary in the monolith (x183), and
harness knowledge was quadruplicated across it, `pkg`, `subman` and the bridge.

## Open questions
