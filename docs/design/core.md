# `aciddog-core` — shared harness library

> **Not yet written.** Owned by [scope the shared harness library](https://github.com/wiltaylor/aciddog/issues/49).
>
> Fill it against [`TEMPLATE.md`](TEMPLATE.md), which explains what each of the
> six sections is for and why there are only six.

## Purpose and non-goals

_Seeded:_ **identity only** — the harness list, binary discovery, version
detection, canonical config and credential paths. Behaviour stays per-tool:
spawn, PTY and credentials in `ai-handler`; settings formats in `ai-fetch`.

## Interface surface

_Seeded:_ a Rust library, no binary. The only crate any tool may depend on.

## What it knows about other tools

_Seeded:_ nothing. Tools depend on it; it depends on none of them, and taking
the dependency is optional.

## Domain nouns

_Seeded:_ **Harness** — a concrete agent CLI: claude code, codex, copilot cli,
pi, omp, opencode.

## Salvage from the archive

_Seeded:_ `aciddog-common` was the shared dirs/WCL helper. It is not this crate's
ancestor by default.

## Open questions

_Seeded:_ whether it is published or repo-internal, and how a tool that wants
only it consumes it. **opencode does not fit the common shape** — it is
XDG-split, with config and credentials on *different* roots and only the config
root carrying a dedicated env var (`../research/opencode.md`), so "canonical
paths" needs a model that survives it.
