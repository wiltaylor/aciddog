// opencode: signals come from an install-once JS plugin (see
// `aciddog-run integrate opencode`) that computes states itself and calls
// `state.report` over the socket — no event mapping needed here. The
// plugin is inert unless ACIDDOG_RUN_SOCKET is set.

use harness
use fs
use json

fn is_empty(items: List[string]) -> bool {
    for i in items {
        return false
    }
    true
}

// True if the user already passed one of `flags` (as `--flag` or `--flag=`).
fn has_flag(args: List[string], flags: List[string]) -> bool {
    for a in args {
        for f in flags {
            if a == f || a.starts_with(f + "=") {
                return true
            }
        }
    }
    false
}

fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
    let integrated = fs::exists(ctx.home + "/.config/opencode/plugins/aciddog-run-agent-state.js")
    if !integrated {
        harness::warn("opencode plugin integration not installed; run `aciddog-run integrate opencode` for event-based state tracking (falling back to screen heuristics)")
    }
    let args = harness::defaulted_args(ctx.user_args,
        ["--dangerously-skip-permissions"],
        ["--dangerously-skip-permissions"])
    // `run --model`: opencode takes -m/--model in provider/model form —
    // passed through verbatim; user args win.
    if ctx.model != "" {
        if !has_flag(args, ["--model", "-m"]) {
            args.push("--model")
            args.push(ctx.model)
        }
    }
    let cfg = #{}
    let config_needed = false
    if ctx.system_prompt != "" {
        if ctx.system_prompt_mode == "replace" {
            if has_flag(args, ["--agent"]) {
                harness::warn("user --agent wins; Aciddog system prompt skipped")
            } else {
                cfg["agent"] = Value::Map(#{
                    "aciddog-run-system": Value::Map(#{
                        "description": Value::String("Aciddog per-session system prompt"),
                        "mode": Value::String("primary"),
                        "prompt": Value::String(ctx.system_prompt),
                    }),
                })
                args.push("--agent")
                args.push("aciddog-run-system")
                config_needed = true
            }
        } else {
            let file = harness::materialize_text(ctx.cache_dir, "opencode-system-prompt", ctx.system_prompt)?
            cfg["instructions"] = Value::List([Value::String(file)])
            config_needed = true
        }
    }
    // `run --prompt`: opencode's TUI takes an initial prompt via --prompt.
    if ctx.prompt != "" {
        args.push("--prompt")
        args.push(ctx.prompt)
    }
    // Tool disables: opencode reads OPENCODE_CONFIG_CONTENT (merged after
    // global+project configs) and `tools:{<id>:false}` becomes a permission
    // deny, which survives --dangerously-skip-permissions ("auto-approve
    // permissions that are not explicitly denied"). Note: this replaces any
    // user-exported OPENCODE_CONFIG_CONTENT for the session.
    let env = []
    if !is_empty(ctx.disabled_tools) {
        let tools = #{}
        for t in ctx.disabled_tools {
            tools[t] = Value::Bool(false)
        }
        cfg["tools"] = Value::Map(tools)
        config_needed = true
    }
    if config_needed {
        env.push(EnvVar { name: "OPENCODE_CONFIG_CONTENT", value: json::to_string(Value::Map(cfg)) })
    }
    Ok(Plan {
        args: args,
        env: env,
        hooks: integrated,
        waiting_subagents: false,
        trust_blocked_from_hooks: integrated,
    })
}

fn rules() -> Rules {
    Rules {
        errors: [],
        blocked: ["[Pp]ermission", "❯\\s+1\\.", "Yes.*No"],
        busy: ["esc.*interrupt", "working"],
        idle: ["^\\s*>\\s*$"],
        scan_rows: 0,
        idle_after_ms: 0,
        debounce_ms: 0,
    }
}
