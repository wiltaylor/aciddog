// omp shares the pi-mono extension API; only the injection flag differs
// (`--hook` instead of `-e`). Handler scripts cannot import each other in
// wscript v1, so this file mirrors pi.wscript.

use harness

fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
    let ext = harness::materialize_asset(ctx.cache_dir, "pi-state.ts")?
    Ok(Plan {
        args: ["--hook", ext].concat(ctx.user_args),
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
