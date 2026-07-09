// GitHub Copilot CLI: no state hooks yet, but it does have a native
// all-permissions mode. State comes from screen heuristics alone.

use harness

fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
    Ok(Plan {
        args: harness::defaulted_args(ctx.user_args, ["--allow-all"], ["--allow-all", "--yolo"]),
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
