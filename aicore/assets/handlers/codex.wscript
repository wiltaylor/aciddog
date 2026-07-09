// Codex CLI: no per-run hook flag exists, so signals come from install-once
// entries in ~/.codex/hooks.json (see `aicore integrate codex`) that call
// `aicore _hook codex <Event>`. The _hook client no-ops instantly when
// AICORE_SOCKET is unset, so the entries are inert outside aicore sessions.

use harness
use fs

fn hooks_installed(home: string) -> bool {
    match fs::read_to_string(home + "/.codex/hooks.json") {
        Ok(text) => text.contains("aicore\" _hook codex") || text.contains("aicore _hook codex"),
        Err(_) => false,
    }
}

fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
    let integrated = hooks_installed(ctx.home)
    if !integrated {
        harness::warn("codex hooks integration not installed; run `aicore integrate codex` for hook-based state tracking (falling back to screen heuristics)")
    }
    Ok(Plan {
        args: harness::defaulted_args(ctx.user_args,
            ["--dangerously-bypass-approvals-and-sandbox"],
            ["--dangerously-bypass-approvals-and-sandbox"]),
        env: [],
        hooks: integrated,
        waiting_subagents: false,
        trust_blocked_from_hooks: integrated,
    })
}

fn map_hook_event(event: string, payload: Value) -> Option[Signal] {
    match event {
        "Stop" => Some(Signal::Propose(State::Idle)),
        "UserPromptSubmit" => Some(Signal::Propose(State::Working)),
        "PreToolUse" => Some(Signal::Propose(State::Working)),
        "PermissionRequest" => Some(Signal::Propose(State::Blocked)),
        // Session start: codex boots to its composer.
        "SessionStart" => Some(Signal::Propose(State::Idle)),
        _ => None,
    }
}

fn rules() -> Rules {
    Rules {
        blocked: ["Allow command\\?", "Yes.*No", "press enter to approve", "❯\\s+1\\."],
        busy: ["[Ee]sc to interrupt", "[Ww]orking"],
        idle: ["⏎ send", "^\\s*›\\s*$"],
        scan_rows: 0,
        idle_after_ms: 0,
        debounce_ms: 0,
    }
}
