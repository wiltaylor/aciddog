# `ai-fetch` — package manager

> **Not yet written.** One facet has graduated so far: [what the generic settings tier can cover](https://github.com/wiltaylor/aciddog/issues/57). The rest — package model and authoring, deploy scope, the agent-specific tier, and managing the package repo itself — is still fog on the map.
>
> Fill it against [`TEMPLATE.md`](TEMPLATE.md), which explains what each of the
> six sections is for and why there are only six.

## Purpose and non-goals

## Interface surface

## What it knows about other tools

_Seeded:_ **cross-harness reads mean a deploy to one harness can land in
another.** copilot reads a 5-key subset of `.claude/settings.json` including
`hooks`; opencode reads `~/.claude/CLAUDE.md` and `~/.claude/skills/`.

## Domain nouns

## Salvage from the archive

_Seeded:_ the archive's omp MCP deploy target is **wrong** (`.omp/mcp.json`,
never `config.yml`) and three of its five static tool tables are stale.

## Open questions

_Seeded:_ the generic settings tier is far less translatable than it looks, and
deploying an in-process shim is load-bearing rather than optional because pi, omp
and opencode have no external command hook. Project scope is trust-gated in
codex, pi and copilot, so a project deploy is inert until a human trusts the
directory. See `../research/harness-config-and-settings.md`.
