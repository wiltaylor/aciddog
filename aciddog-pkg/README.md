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
aciddog-pkg profile apply rust               # a profile = a named set of packages
aciddog-pkg doctor --matrix                  # harness × capability support table
aciddog-pkg package new my-pkg && aciddog-pkg package lint my-pkg
```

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

`~/.config/aciddog-pkg/config.wcl` (all optional) — only harness install/update
overrides live here; see the block above.

## Development

```sh
cargo test          # unit + e2e (git-fixture install/deploy/update round-trip)
```

Requires `git` on PATH. WCL is pulled in as a git dependency by the workspace.
