# aciddog

A collection of independently usable AI tools. Not a suite and not a platform —
each tool has its own name, its own version and its own release cadence, and
each must be usable entirely on its own. **A tool that cannot be used alone is a
bug.** There is no umbrella binary.

**This is an experiment.** It exists so I can explore what agent-driven
development looks like, and it changes underneath itself constantly. I don't
recommend anyone use it.

## Status: nothing is built

The repo is being rebuilt. The previous incarnation — one product with a web UI,
~60k lines of Rust and ~35k lines of TypeScript — is archived at the tag
`archive/monolith`, and is inspiration only. Read it freely, lift from it
deliberately, inherit nothing by default:

```sh
git show archive/monolith:<path>
git log  archive/monolith -- <dir>
```

The work is charted as a shared map at [#42](https://github.com/wiltaylor/aciddog/issues/42).
Design docs live in [`docs/design/`](docs/design/) — writing all eight *is* the
current goal. The harness research they rest on is in
[`docs/research/`](docs/research/).

## The tools

Every crate is `aciddog-<word>`; every binary is `ai-<word>`. The crate is
packaging, the binary is the identity — a split that is the Rust norm
(`ripgrep`→`rg`, `fd-find`→`fd`) and that here also routes around a squatted
crates.io namespace. The `ai-` prefix is a *category* prefix rather than a suite
prefix: it clears `$PATH` collisions across all 6,416 binaries at once, and
makes the set tab-discoverable.

| Binary | Crate | What it is |
|---|---|---|
| `ai-handler` | [`aciddog-handler`](aciddog-handler/) | Agent runner — spawns and supervises harness sessions, owns credentials |
| `ai-muzzle` | [`aciddog-muzzle`](aciddog-muzzle/) | Toolbox — a daemon of pluggable tool providers, an agent's single MCP endpoint |
| `ai-fetch` | [`aciddog-fetch`](aciddog-fetch/) | Package manager — authors and deploys harness config, settings and tooling |
| `ai-kennel` | [`aciddog-kennel`](aciddog-kennel/) | Orchestrator — schedules Jobs; a `kubectl`-style CLI over a scheduling daemon |
| `ai-track` | [`aciddog-track`](aciddog-track/) | Task manager — kanban boards, columns, Tasks, worklog |
| `ai-leash` | [`aciddog-leash`](aciddog-leash/) | Remote control — commands, file IO and computer use on another machine |
| `ai-recall` | [`aciddog-recall`](aciddog-recall/) | Memory — store, recall, scoping and indexing |
| — | [`aciddog-core`](aciddog-core/) | Shared harness library — harness identity only, no binary |

Each crate's README says what that tool is **and what it is not**, which is the
half that keeps them independent.

## Vocabulary

- **Harness** — a concrete agent CLI: claude code, codex, copilot cli, pi, omp,
  opencode.
- **Job** — an ephemeral unit of orchestrator work: an agent runs, completes, and
  is gone. Owned by `ai-kennel`.
- **Task** — a larger tracked unit of work on a kanban board. Owned by
  `ai-track`. A Job is not a Task, and neither tool models the other's noun.
- **Capability tool** — a tool exposing agent-facing abilities, shipping both an
  agent-usable CLI and a toolbox provider adapter. `ai-leash` and `ai-recall`
  are both capability tools.

## Working in the repo

```sh
just check   # fmt --check, clippy -D warnings, tests
just test
just fmt
```

The toolchain is pinned in `rust-toolchain.toml`, which rustup reads
automatically, so local lints and CI lints agree.
