// GitHub Copilot CLI: no state hooks yet, but it does have a native
// all-permissions mode. State comes from screen heuristics alone.

use harness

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
    let args = harness::defaulted_args(ctx.user_args, ["--allow-all"], ["--allow-all", "--yolo"])
    // `run --model`: copilot takes --model; user args win.
    if ctx.model != "" {
        if !has_flag(args, ["--model"]) {
            args.push("--model")
            args.push(ctx.model)
        }
    }
    // `run --prompt`: -i/--interactive starts interactive mode and runs the
    // prompt (-p/--prompt would exit after completion instead).
    if ctx.prompt != "" {
        args.push("--interactive")
        args.push(ctx.prompt)
    }
    Ok(Plan {
        args: args,
        env: [],
        hooks: false,
        waiting_subagents: false,
        trust_blocked_from_hooks: false,
    })
}

fn rules() -> Rules {
    Rules {
        blocked: ["Do you want", "Allow .*\\?", "❯\\s+1\\.", "\\(y\\)es"],
        busy: ["[Ee]sc to cancel", "Working on it"],
        idle: ["^\\s*>\\s*$", "how can I help"],
        scan_rows: 0,
        idle_after_ms: 0,
        debounce_ms: 0,
    }
}
