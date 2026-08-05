# `ai-<word>` — <one line>

<!--
The design-doc template. Every doc in this directory fills exactly these six
sections; a doc is done when all six are answered, not when it is long.

Six, and no more, is deliberate. Sections earn their place by being the thing a
design session would otherwise skip, and each of these is one the last
incarnation got wrong. Anything else a tool needs to say — state and storage,
failure modes, config — belongs inside one of these six, written where it is
actually load-bearing rather than as a heading every doc has to fill whether it
has anything to say or not.

Delete these comments when you fill it in.
-->

## Purpose and non-goals

<!--
What the tool is for, in a paragraph.

Then what it explicitly will not do — the harder and more useful half. A
non-goal is a commitment, so write ones that cost something: "not a scheduler"
is only worth saying if someone would reasonably expect it to be.

No v1/v2 slicing. This document designs the tool completely. v2 comes from real
use revealing a new feature, never from deliberately deferring design now.
-->

## Interface surface

<!--
The seam, stated outright: CLI, HTTP, unix socket, MCP, or some combination.

State it here even if it is "obviously" the same as every other tool's. There is
no repo-wide convention to inherit — that is the rule, not an oversight. The
tools are independents that share a repo, and a convention nobody wrote down is
how the last one drifted.

Be concrete: exact commands and flags, exact endpoints, exact wire shapes. A
design doc that says "a CLI" has not decided anything.
-->

## What it knows about other tools

<!--
The anti-tangle section, and the reason this rebuild is happening.

Compile-time coupling in the monolith was light — two shared crates. The tangle
was at runtime: crates invoked each other's *binaries* hundreds of times
(`aciddog-run` x183, `aciddog-task` x143, `aciddog-subman` x124, `aciddog-pkg`
x120), and harness knowledge was quadruplicated across four crates, so adding a
harness meant editing all four.

So write both halves:

- What this tool knows about others — every crate, binary, socket, file or
  schema it reaches for, and why each is unavoidable.
- What it deliberately does not know. Name the tools it would be natural to
  couple to and is not coupled to.

Each tool must be usable entirely alone. If this section cannot be honest about
that, the design is wrong, not the section.
-->

## Domain nouns

<!--
This tool's vocabulary, defined once.

Honour what the map has already settled rather than redefining it:

- **Job** — an ephemeral unit of orchestrator work: an agent runs, completes and
  is gone. Owned by `ai-kennel`.
- **Task** — a larger tracked unit of work on a kanban board. Owned by
  `ai-track`. A Job is not a Task, and neither tool models the other's noun.
- **Harness** — a concrete agent CLI: claude code, codex, copilot cli, pi, omp,
  opencode.
- **Capability tool** — a tool exposing agent-facing abilities, shipping both an
  agent-usable CLI and a toolbox provider adapter. `ai-leash` and `ai-recall`
  are both capability tools.

If this tool needs a word one of those already covers, use it. If it needs a
genuinely new one, define it here and say what it is not.
-->

## Salvage from the archive

<!--
The monolith is tagged `archive/monolith` and is inspiration only: read it
freely, lift from it deliberately, inherit nothing by default.

    git show archive/monolith:<path>
    git log  archive/monolith -- <dir>

Say per area whether it is lifted, rewritten or abandoned, with a path pointer
so a reader can go look. Where the old code was wrong rather than merely old,
say what was wrong with it — that is worth more than the code was.
-->

## Open questions

<!--
What is still undecided, phrased sharply enough that someone could go and settle
it.

Where a question turns on a harness fact, cite the finding rather than
re-deriving it: `docs/research/` holds six investigations, each probed live, and
`docs/research/README.md` indexes them by which tools they bind.

A question that is really "we should decide this later" is a v2 slice wearing a
disguise, and this effort does not do those. Either answer it or say why it
genuinely cannot be answered until the tool has been used.
-->
