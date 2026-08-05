# `ai-leash` — remote control

> **Not yet written.** Still fog on the map. It graduates once the toolbox provider protocol is settled.
>
> Fill it against [`TEMPLATE.md`](TEMPLATE.md), which explains what each of the
> six sections is for and why there are only six.

## Purpose and non-goals

## Interface surface

_Seeded:_ this section carries the tool's central tension. "Match the signatures
models already expect" is in **direct conflict** with being remote: no standard
signature can name a target machine. Three vendors have each already deviated to
add one — OpenAI `shell_call.environment`, Anthropic's Chrome MCP `tabId`, Codex
`environment_id`. See `../research/agent-tool-signatures.md`.

## What it knows about other tools

## Domain nouns

## Salvage from the archive

## Open questions

_Seeded:_ is working directory ambient per session (as `bash_20250124` assumes)
or per call (as Codex requires)? How is a call that outlives its timeout
represented, given `bash_20250124` has no timeout parameter at all? Is the
read-before-edit ledger held remotely or abandoned? How is the target's screen
size discovered, when locally it is a static tool-definition field? And
**elevation is novel territory** — the only prior art found anywhere is a `user`
field on OpenAI's older `local_shell`.
