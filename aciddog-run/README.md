# aciddog-run

A Rust CLI that wraps any AI coding-agent harness (**Claude Code, Codex CLI,
Copilot CLI, pi, omp**) in a PTY so you use it exactly as normal,
while exposing a Unix-socket JSON-RPC API for automation: read the screen, send
keys, and track agent state. All configuration is
[WCL](https://github.com/wiltaylor/wcl).

> Package/harness **management** (installing packages, profiles, repos, and
> installing/updating the harness CLIs themselves) lives in the sibling
> [`aciddog-pkg`](../aciddog-pkg) tool.

## Runner

```sh
aciddog-run run claude            # use claude exactly as normal
aciddog-run sessions              # list running sessions
aciddog-run attach                # reattach (current directory, else newest)
aciddog-run attach --session 1234 # attach a specific session
aciddog-run rpc screen.get        # the rendered screen as JSON
aciddog-run rpc state.get         # idle | working | blocked | waiting_subagents | error | auth
aciddog-run rpc state.clear_auth  # the login is sorted; unlatch `auth`
aciddog-run rpc state.subscribe --follow            # stream state changes (NDJSON)
aciddog-run rpc keys.send '{"input":[{"text":"fix the bug"},{"key":"Enter"}]}'
aciddog-run rpc scrollback.get '{"lines":200}'
```

Every `run` is hosted by a detached background process. Closing the terminal
or losing the connection leaves the harness and its socket API running. Use
`Ctrl-] d` to detach intentionally (`Ctrl-] Ctrl-]` sends a literal
`Ctrl-]`). Multiple terminals may attach at once; the smallest attached
terminal controls the harness PTY size.

Sockets live at `$XDG_RUNTIME_DIR/aciddog-run/<pid>.sock` with a JSON registry
entry beside each; the protocol is newline-delimited JSON-RPC 2.0.

State detection is **hybrid**: native hooks where the harness has them,
screen heuristics as a fallback (and for Copilot, which has no hooks).

- **claude** — hooks injected per-run via `--settings` (nothing persists).
  Tracks subagents: `PreToolUse(Task)` / `SubagentStop`.
- **pi / omp** — a state-reporting extension injected per-run
  (`-e` / `--hook`).
- **codex** — install-once, env-gated integration:
  `aciddog-run integrate codex` (inert outside aciddog-run sessions;
  `--remove` uninstalls).
- Key names: `Enter`, `Escape`, `Up`, `F1`…, modifiers `C-c`, `M-x`, `C-Up`,
  `S-Tab`; `{"paste": "…"}` uses bracketed paste.

## Harness handlers are wscript

All per-harness behavior — launch flags, hook-event mapping, screen
heuristics — lives in [wscript](https://github.com/Configweave/wscript)
scripts, embedded at build time from `assets/handlers/*.wscript`. A user
script at `~/.config/aciddog-run/handlers/<name>.wscript` overrides the built-in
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

// Optional: translate `aciddog-run _hook <name> <event>` calls into signals.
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
aciddog-run script run answer-dialog.wscript          # entry: fn main() (or automate)
aciddog-run script run poke.wscript --session 12345   # a specific session
aciddog-run script check my-handler.wscript --handler # typecheck without running
aciddog-run script interface --out .                  # aciddog-run.wscripti + wscript.toml for the LSP
```

Script API modules: `screen` (`lines`, `bottom(n)`, `contains(re)`,
`wait_for(re, ms)`, `wait_gone(re, ms)`), `keys` (`send(key)`, `text(s)`,
`paste(s)`), `state` (`get`, `wait(state, ms)`, `report(state)`), `re`
(`is_match`, `find`, `captures`), `time` (`sleep_ms`, `now_ms`), plus the
wscript stdlib `json` + `value` everywhere and `fs` + `harness` in handlers.
Blocking calls are only legal in `automate()`/`script run` — never in launch
or hook mapping. `assets/handlers/aciddog-run.wscripti` is the committed
interface file (a unit test keeps it fresh).

## Configuration

`~/.config/aciddog-run/config.wcl` (all optional):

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

Requires `git` on PATH. WCL is pulled in as a git dependency by the workspace.
