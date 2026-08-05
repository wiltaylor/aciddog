# `ai-kennel` — orchestrator

> **Not yet written.** Still fog on the map. It graduates once the runner's lifecycle facet closes — the orchestrator drives the runner and cannot be designed before the thing it drives.
>
> Fill it against [`TEMPLATE.md`](TEMPLATE.md), which explains what each of the
> six sections is for and why there are only six.

## Purpose and non-goals

_Seeded:_ **no web UI, and no browser surface anywhere.** Access is a
`kubectl`-style CLI that schedules Jobs and attaches to running sessions.

## Interface surface

## What it knows about other tools

## Domain nouns

_Seeded:_ **Job**, not Task. Ephemeral scheduled work; `ai-track` owns the other
noun and neither tool models the other's.

## Salvage from the archive

## Open questions

_Seeded:_ two the `kubectl` comparison raises but does not answer. (a) Is the
model **declarative** (apply a Job spec, the daemon reconciles) or **imperative**
(`run` this now)? kubectl implies the former, and it is a different daemon
either way. (b) How does the CLI's `attach` relate to the runner's own attach —
does the orchestrator proxy the runner's session or hold its own?
