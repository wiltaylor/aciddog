// omp shares the pi-mono extension API; only the injection flag differs
// (`--hook` instead of `-e`). Handler scripts cannot import each other in
// wscript v1, so this file mirrors pi.wscript.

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
    let ext = harness::materialize_asset(ctx.cache_dir, "pi-state.ts")?
    let args = ["--hook", ext].concat(ctx.user_args)
    // `run --model`: omp takes --model; user args win.
    if ctx.model != "" {
        if !has_flag(args, ["--model"]) {
            args.push("--model")
            args.push(ctx.model)
        }
    }
    // `run --prompt`: omp starts interactive with trailing positional
    // messages; keep the prompt last.
    if ctx.prompt != "" {
        args.push(ctx.prompt)
    }
    Ok(Plan {
        args: args,
        env: [],
        hooks: true,
        waiting_subagents: false,
        // The extension has no permission-dialog event; the heuristic
        // blocked override stays active.
        trust_blocked_from_hooks: false,
    })
}

fn rules() -> Rules {
    Rules {
        blocked: ["❯\\s+1\\.", "Yes.*No", "[Aa]llow"],
        busy: ["esc.*interrupt"],
        idle: ["^\\s*›\\s*$", "^\\s*>\\s*$"],
        scan_rows: 0,
        idle_after_ms: 0,
        debounce_ms: 0,
    }
}
