// opencode: signals come from an install-once JS plugin (see
// `aciddog-run integrate opencode`) that computes states itself and calls
// `state.report` over the socket — no event mapping needed here. The
// plugin is inert unless ACIDDOG_RUN_SOCKET is set.

use harness
use fs

fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
    let integrated = fs::exists(ctx.home + "/.config/opencode/plugins/aciddog-run-agent-state.js")
    if !integrated {
        harness::warn("opencode plugin integration not installed; run `aciddog-run integrate opencode` for event-based state tracking (falling back to screen heuristics)")
    }
    Ok(Plan {
        args: harness::defaulted_args(ctx.user_args,
            ["--dangerously-skip-permissions"],
            ["--dangerously-skip-permissions"]),
        env: [],
        hooks: integrated,
        waiting_subagents: false,
        trust_blocked_from_hooks: integrated,
    })
}

fn rules() -> Rules {
    Rules {
        blocked: ["[Pp]ermission", "❯\\s+1\\.", "Yes.*No"],
        busy: ["esc.*interrupt", "working"],
        idle: ["^\\s*>\\s*$"],
        scan_rows: 0,
        idle_after_ms: 0,
        debounce_ms: 0,
    }
}
