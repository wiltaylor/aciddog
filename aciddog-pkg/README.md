# aciddog-pkg

A Rust CLI that manages **core packages** and the **harness CLIs** for AI
coding-agent harnesses (**Claude Code, Codex CLI, Copilot CLI, opencode, pi,
omp**):

- One normalized package format (skills, agents, commands, MCP servers, hooks,
  settings fragments) deployable into every harness's native layout, with
  profiles, git-hosted repos, lockfiles and updates.
- Install/update the harness CLIs themselves.

All configuration is [WCL](https://github.com/wiltaylor/wcl).

> The PTY **runner** (wrap a harness, socket JSON-RPC API, state detection,
> wscript automation) lives in the sibling [`aciddog-run`](../aciddog-run) tool.

## Core packages

A package is a directory with a `package.wcl` manifest:

```wcl
package "rust-dev" {
  version     = "1.2.0"
  description = "Rust development helpers"

  skill "cargo-expert" { path = "./skills/cargo-expert" }
  agent "code-reviewer" { path = "./agents/code-reviewer.md" }
  command "review" { path = "./commands/review.md" }

  mcp "rust-analyzer" {
    command = "rust-analyzer-mcp"
    args    = ["--stdio"]
    env { RUST_LOG = "warn" }
  }

  hook "fmt-on-stop" {
    event   = "stop"                  // normalized; mapped per harness
    command = "./hooks/fmt.sh"
    harnesses = ["claude", "codex"]
  }

  settings "claude" {                 // harness-native shape, merged on deploy
    values {
      permissions { allow = ["Bash(cargo build:*)"] }
    }
  }

  // pi lacks native subagents; a polyfill extension provides them.
  polyfill "pi-subagents" {
    harness   = "pi"
    provides  = ["subagents"]
    extension = "./polyfills/pi-subagents"
    component_dir "agent" { target = "agents" }
  }

  depends "base-skills" { version = "^1" }
}
```

A repo is a git repository with a `repo.wcl` listing its packages and
optionally **external** references to other git repos (pin with `tag`/`rev`,
or float on a `branch`).

```sh
aciddog-pkg repo add https://github.com/you/core-packages
aciddog-pkg search rust
aciddog-pkg install rust-dev                 # resolves newest semver tag, locks, deploys
aciddog-pkg install rust-dev --scope project # deploy into ./.claude, ./.mcp.json, …
aciddog-pkg deploy --dry-run                 # show the plan
aciddog-pkg update                           # fetch, re-resolve, redeploy, rewrite lock
aciddog-pkg sync rust-dev base-skills        # converge the scope to exactly this set
aciddog-pkg status                           # drift: locally edited deployed files
aciddog-pkg promote rust-dev                 # push local edits back to the package repo
aciddog-pkg profile apply rust               # a profile = a named set of packages
aciddog-pkg doctor --matrix                  # harness × capability support table
aciddog-pkg package new my-pkg && aciddog-pkg package lint my-pkg
```

### Scopes

- `--scope user` (default) — your home directory.
- `--scope project` — the cwd (a workspace root, repo checkout or git
  worktree). Inside a git work tree, deployed paths are added to the repo's
  common-dir `info/exclude` so they stay out of `git status` (opt out with
  `--no-git-exclude`; exclusion never affects tracked files).
- `--scope sub --harness <claude|codex> --account <name>` — a
  **per-subscription overlay**: deploys into
  `~/.local/share/aciddog-pkg/subs/<harness>/<account>/`, a fake `$HOME`
  that `aciddog-subman materialize` unions over the real config dir for that
  account's isolated sessions (overlay files win; settings files are merged,
  global first). Only the isolatable harnesses qualify. `aciddog-pkg sub
  list` shows pairs; `sub purge <harness> <account>` deletes one.

### Desired-state sync, drift and promotion

- `sync [SPECS…]` makes a scope's installed+deployed set equal the specs:
  installs missing, updates out-of-date revs, removes everything outside the
  specs' dependency closure (an empty list needs `--empty-ok`). This is the
  primitive behind aciddog-web's declarative workspace packages.
- `status [--json]` compares deployed files against the recorded deploy
  hashes and maps each drifted file back to its package-source path (by
  re-running the pure planner — no state migration). Merged settings and
  polyfill-generated files show as drift but are not promotable.
### Authoring

- `repo inspect [path] --json` — a checkout's full tree: repo.wcl plus every
  package manifest (broken packages carry an `error` instead of failing).
- `repo add-package <name> [--dir] [--path]` — scaffold a package inside a
  checkout and register it in repo.wcl (targeted insert; formatting and
  comments survive, and the edit is reload-validated with rollback).
- `package add skill|agent|command|hook <name> [--dir] [--event]` — scaffold
  the item's file(s) and append its manifest block the same way. mcps and
  settings have no backing files — edit package.wcl directly.
- `package publish [--dir] [-m msg] [--bump …] [--dry-run] --json` — publish
  a checkout's local edits: lint touched packages, bump their versions and
  create the next repo tag when the repo uses semver tags (`--bump none` is
  refused there — an untagged push is invisible to resolution), commit,
  push branch+tag. aciddog-web's authoring UI drives this per draft.

- `promote <pkg> [--bump patch|minor|major|none] [-m msg] [--dry-run]`
  copies the edits onto a detached worktree of the repo's cache clone, bumps
  `package.wcl`, lints, commits, tags (matching the repo's tag style —
  resolution prefers semver tags), pushes branch+tag, then re-locks at the
  new revision and redeploys so status returns to clean. Refuses divergent
  shared copies and tag/rev-pinned externals; a moved upstream requires
  `update` first (or `--stale-ok`). Git auth is ambient
  (`GIT_TERMINAL_PROMPT=0`); aciddog-web injects stored credentials via env.

Deploy semantics worth knowing:

- **Skip-with-warning** when a harness can't take a component; mark a
  component `on_unsupported = "error"` (or pass `--strict`) to abort instead.
- **Three-way guard**: aciddog-pkg records every file hash and settings key it
  writes. Anything you've edited since is kept (with a warning) unless you
  pass `--force`. TOML merges preserve comments; YAML merges can't (warned).
- Shared destinations (pi and omp both read `.agents/skills/`) are
  refcounted — undeploying one harness doesn't break the other.
- Versions resolve to the **newest semver tag** (externals honour their
  pin); exact commits are recorded in `user.lock.wcl` /
  `.aciddog-pkg/project.lock.wcl`.

## Managing the harnesses themselves

```sh
aciddog-pkg harness list                # detection status, binary path, version
aciddog-pkg harness install pi          # install a harness CLI
aciddog-pkg harness update              # update every detected harness
aciddog-pkg harness update claude codex # or specific ones
aciddog-pkg harness update --dry-run    # show the commands without running them
```

Each harness has a built-in installer/updater (upstream install script or
npm). Binaries under `/usr` or `/opt` are treated as system-managed and
refused — set a per-harness override in `config.wcl` instead:

```wcl
harness "opencode" {
  install_cmd = "paru -S opencode"
  update_cmd  = "paru -S opencode"
}
```

## Configuration

`~/.config/aciddog-pkg/config.wcl` (all optional) — per-harness `harness "<name>"`
blocks with:

- `install_cmd` / `update_cmd` — override how `harness install`/`harness update`
  manage the harness (see the block above);
- `discover_model` — the model `harness tools --discover` drives the harness
  with (default: a cheap per-harness pick).

## Development

```sh
cargo test          # unit + e2e (git-fixture install/deploy/update round-trip)
```

Requires `git` on PATH. WCL is pulled in as a git dependency by the workspace.
