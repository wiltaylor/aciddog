# AiCore

A Rust CLI that does two related jobs for AI coding-agent harnesses
(**Claude Code, Codex CLI, Copilot CLI, opencode, pi, omp**):

1. **Runner** — wrap any harness in a PTY so you use it exactly as normal,
   while AiCore exposes a Unix-socket JSON-RPC API for automation: read the
   screen, send keys, and track agent state.
2. **Core packages** — one normalized package format (skills, agents,
   commands, MCP servers, hooks, settings fragments) deployable into every
   harness's native layout, with profiles, git-hosted repos, lockfiles and
   updates. All configuration is [WCL](https://github.com/wiltaylor/wcl).

## Runner

```sh
aicore run claude            # use claude exactly as normal
aicore sessions              # list running sessions
aicore rpc screen.get        # the rendered screen as JSON
aicore rpc state.get         # idle | working | blocked | waiting_subagents | error
aicore rpc state.subscribe --follow            # stream state changes (NDJSON)
aicore rpc keys.send '{"input":[{"text":"fix the bug"},{"key":"Enter"}]}'
aicore rpc scrollback.get '{"lines":200}'
```

Sockets live at `$XDG_RUNTIME_DIR/aicore/<pid>.sock` with a JSON registry
entry beside each; the protocol is newline-delimited JSON-RPC 2.0.

State detection is **hybrid**: native hooks where the harness has them,
screen heuristics as a fallback (and for Copilot, which has no hooks).

- **claude** — hooks injected per-run via `--settings` (nothing persists).
  Tracks subagents: `PreToolUse(Task)` / `SubagentStop`.
- **pi / omp** — a state-reporting extension injected per-run
  (`-e` / `--hook`).
- **codex / opencode** — install-once, env-gated integrations:
  `aicore integrate codex` / `aicore integrate opencode` (both inert outside
  aicore sessions; `--remove` uninstalls).
- Key names: `Enter`, `Escape`, `Up`, `F1`…, modifiers `C-c`, `M-x`, `C-Up`,
  `S-Tab`; `{"paste": "…"}` uses bracketed paste.

## Harness handlers are wscript

All per-harness behavior — launch flags, hook-event mapping, screen
heuristics — lives in [wscript](https://github.com/Configweave/wscript)
scripts, embedded at build time from `assets/handlers/*.wscript`. A user
script at `~/.config/aicore/handlers/<name>.wscript` overrides the built-in
of the same name, and a new file there is all it takes to support a brand-new
harness — no rebuild. Compile errors (including host API misuse) surface at
launch with source positions.

A handler exports up to four functions; only `prepare_launch` is required:

```rust
use harness
use screen
use keys

// Final argv/env + capabilities. harness:: has hook_command,
// defaulted_args, materialize_asset, log/warn; fs and json are available.
fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
    Ok(Plan {
        args: harness::defaulted_args(ctx.user_args, ["--yes"], ["--yes"]),
        env: [],
        hooks: false,
        waiting_subagents: false,
        trust_blocked_from_hooks: false,
    })
}

// Optional: translate `aicore _hook <name> <event>` calls into signals.
fn map_hook_event(event: string, payload: Value) -> Option[Signal] {
    match event {
        "Stop" => Some(Signal::Propose(State::Idle)),
        _ => None,
    }
}

// Optional: screen-classification regexes (blocked > busy > idle).
// Zero timings mean defaults (scan 12 rows, idle 30s, debounce 400ms).
fn rules() -> Rules {
    Rules {
        blocked: ["Do you want"], busy: ["esc to interrupt"], idle: ["^\\s*>\\s*$"],
        scan_rows: 0, idle_after_ms: 0, debounce_ms: 0,
    }
}

// Optional: expect-style automation on its own thread for the session's
// lifetime — e.g. auto-answer a first-run trust dialog.
fn automate() -> Result[unit, string] {
    screen::wait_for("Trust this folder\\?", 60000)?
    keys::send("Enter")?
    Ok(())
}
```

The same `screen`/`keys`/`state` API drives live sessions from outside via
the socket, so scripts are portable between the two modes:

```sh
aicore script run answer-dialog.wscript          # entry: fn main() (or automate)
aicore script run poke.wscript --session 12345   # a specific session
aicore script check my-handler.wscript --handler # typecheck without running
aicore script interface --out .                  # aicore.wscripti + wscript.toml for the LSP
```

Script API modules: `screen` (`lines`, `bottom(n)`, `contains(re)`,
`wait_for(re, ms)`, `wait_gone(re, ms)`), `keys` (`send(key)`, `text(s)`,
`paste(s)`), `state` (`get`, `wait(state, ms)`, `report(state)`), `re`
(`is_match`, `find`, `captures`), `time` (`sleep_ms`, `now_ms`), plus the
wscript stdlib `json` + `value` everywhere and `fs` + `harness` in handlers.
Blocking calls are only legal in `automate()`/`script run` — never in launch
or hook mapping. `assets/handlers/aicore.wscripti` is the committed interface
file (a unit test keeps it fresh).

## Managing the harnesses themselves

```sh
aicore harness list                # detection status, binary path, version
aicore harness install pi          # install a harness CLI
aicore harness update              # update every detected harness
aicore harness update claude codex # or specific ones
aicore harness update --dry-run    # show the commands without running them
```

Each harness has a built-in installer/updater (upstream install script or
npm). Binaries under `/usr` or `/opt` are treated as system-managed and
refused — set a per-harness override in `config.wcl` instead:

```wcl
runner {
  harness "opencode" {
    install_cmd = "paru -S opencode"
    update_cmd  = "paru -S opencode"
  }
}
```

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
aicore repo add https://github.com/you/core-packages
aicore search rust
aicore install rust-dev                 # resolves newest semver tag, locks, deploys
aicore install rust-dev --scope project # deploy into ./.claude, ./.mcp.json, …
aicore deploy --dry-run                 # show the plan
aicore update                           # fetch, re-resolve, redeploy, rewrite lock
aicore profile apply rust               # a profile = a named set of packages
aicore doctor --matrix                  # harness × capability support table
aicore package new my-pkg && aicore package lint my-pkg
```

Deploy semantics worth knowing:

- **Skip-with-warning** when a harness can't take a component; mark a
  component `on_unsupported = "error"` (or pass `--strict`) to abort instead.
- **Three-way guard**: aicore records every file hash and settings key it
  writes. Anything you've edited since is kept (with a warning) unless you
  pass `--force`. TOML merges preserve comments; YAML merges can't (warned).
- Shared destinations (pi and omp both read `.agents/skills/`) are
  refcounted — undeploying one harness doesn't break the other.
- Versions resolve to the **newest semver tag** (externals honour their
  pin); exact commits are recorded in `user.lock.wcl` /
  `.aicore/project.lock.wcl`.

## Configuration

`~/.config/aicore/config.wcl` (all optional):

```wcl
runner {
  scrollback = 10000

  harness "claude" {
    bin = "/opt/claude/claude"        // binary override
    hooks = false                     // force heuristics-only
    idle_after_ms = 30000
    blocked_pattern = "Do you want"   // appended to built-ins
  }
}
```

## Development

```sh
cargo test          # unit + e2e (e2e provides its own PTY; CI-safe)
cargo run -- run fake   # with a harness "fake" bin override in config
```

Requires the sibling `../WCL` checkout (path dependency) and `git` on PATH.
