// pi (pi-mono lineage): per-run TypeScript extension injected with
// `-e <path>`. The extension reports working/idle on agent lifecycle
// events via `state.report`.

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
    let args = ["-e", ext].concat(ctx.user_args)
    // `run --model`: pi takes --model; user args win.
    if ctx.model != "" {
        if !has_flag(args, ["--model"]) {
            args.push("--model")
            args.push(ctx.model)
        }
    }
    // `run --prompt`: pi starts interactive with trailing positional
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
