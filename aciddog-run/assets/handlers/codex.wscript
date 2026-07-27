// Codex CLI: no per-run hook flag exists, so signals come from install-once
// entries in ~/.codex/hooks.json (see `aciddog-run integrate codex`) that call
// `aciddog-run _hook codex <Event>`. The _hook client no-ops instantly when
// ACIDDOG_RUN_SOCKET is unset, so the entries are inert outside aciddog-run sessions.

use harness
use fs

fn hooks_installed(home: string) -> bool {
    match fs::read_to_string(home + "/.codex/hooks.json") {
        Ok(text) => text.contains("aciddog-run\" _hook codex") || text.contains("aciddog-run _hook codex"),
        Err(_) => false,
    }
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

fn has_item(items: List[string], needle: string) -> bool {
    for i in items {
        if i == needle {
            return true
        }
    }
    false
}

// True if any user arg mentions this config key (e.g. `-c tools.web_search=…`).
fn has_snippet(args: List[string], needle: string) -> bool {
    for a in args {
        if a.contains(needle) {
            return true
        }
    }
    false
}

fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
    let integrated = hooks_installed(ctx.home)
    if !integrated {
        harness::warn("codex hooks integration not installed; run `aciddog-run integrate codex` for hook-based state tracking (falling back to screen heuristics)")
    }
    let args = harness::defaulted_args(ctx.user_args,
        ["--dangerously-bypass-approvals-and-sandbox"],
        ["--dangerously-bypass-approvals-and-sandbox"])
    // `run --model`: codex takes -m/--model; user args win.
    if ctx.model != "" {
        if !has_flag(args, ["--model", "-m"]) {
            args.push("--model")
            args.push(ctx.model)
        }
    }
    // Codex exposes additive developer instructions as a config value; full
    // replacement uses model_instructions_file.
    if ctx.system_prompt != "" {
        if ctx.system_prompt_mode == "replace" {
            if has_snippet(args, "model_instructions_file") {
                harness::warn("user model_instructions_file wins; Aciddog system prompt skipped")
            } else {
                let file = harness::materialize_text(ctx.cache_dir, "codex-system-prompt", ctx.system_prompt)?
                args.push("-c")
                args.push("model_instructions_file=" + harness::toml_string(file))
            }
        } else {
            if has_snippet(args, "developer_instructions") {
                harness::warn("user developer_instructions wins; Aciddog system prompt skipped")
            } else {
                args.push("-c")
                args.push("developer_instructions=" + harness::toml_string(ctx.system_prompt))
            }
        }
    }
    // Tool disables: codex only exposes the web_search toggle; other ids
    // are ignored. User `--search` / explicit config overrides win.
    if has_item(ctx.disabled_tools, "web_search") {
        if !has_flag(args, ["--search"]) && !has_snippet(args, "tools.web_search") {
            args.push("-c")
            args.push("tools.web_search=false")
        }
    }
    // `run --prompt`: codex starts its session with a trailing positional
    // prompt; keep it the last arg.
    if ctx.prompt != "" {
        args.push(ctx.prompt)
    }
    // `run --resume-session`: `codex resume <uuid>` accepts the same
    // options/prompt as the main TUI, so the subcommand + id go in front
    // and everything else stays. User resume args win.
    if ctx.resume_session != "" {
        let user_resume = has_flag(args, ["--last"])
        for a in ctx.user_args {
            if a == "resume" {
                user_resume = true
            }
        }
        if user_resume {
            harness::warn("user resume args win; --resume-session skipped")
        } else {
            args.insert(0, "resume")
            args.insert(1, ctx.resume_session)
        }
    }
    Ok(Plan {
        args: args,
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
        errors: [],
        auth: [
            "(?i)you\\s+are\\s+not\\s+(logged|signed)\\s+in",
            "(?i)run\\s+`?codex\\s+login`?",
        ],
        // Codex draws its selectors with › (not ❯): trust dialog and the
        // /model picker both carry `› N.` rows.
        blocked: ["Allow command\\?", "Yes.*No", "press enter to approve", "[❯›]\\s+\\d+\\."],
        busy: ["[Ee]sc to interrupt", "[Ww]orking"],
        // The composer is `› <placeholder or typed text>` — never bare. A
        // numbered `› 1.` row is a selector, and blocked wins over idle.
        idle: ["⏎ send", "^\\s*›\\s+\\S"],
        scan_rows: 0,
        idle_after_ms: 0,
        debounce_ms: 0,
    }
}
