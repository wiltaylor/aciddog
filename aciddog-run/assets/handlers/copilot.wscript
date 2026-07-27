// GitHub Copilot CLI: no state hooks yet, but it does have a native
// all-permissions mode. State comes from screen heuristics alone.

use harness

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
    let args = harness::defaulted_args(ctx.user_args, ["--allow-all"], ["--allow-all", "--yolo"])
    // `run --model`: copilot takes --model; user args win.
    if ctx.model != "" {
        if !has_flag(args, ["--model"]) {
            args.push("--model")
            args.push(ctx.model)
        }
    }
    // Tool disables: --excluded-tools removes tools from the model's
    // toolset (unknown names only produce a session warning). The `=` form
    // keeps the variadic flag from swallowing later args. User args win.
    if !is_empty(ctx.disabled_tools) {
        if has_flag(args, ["--excluded-tools", "--available-tools"]) {
            harness::warn("user --excluded-tools/--available-tools wins; per-run tool disables skipped")
        } else {
            for t in ctx.disabled_tools {
                args.push("--excluded-tools=" + t)
            }
        }
    }
    // `run --resume-session`: copilot resumes an existing session by exact
    // id with --session-id. User session flags win.
    if ctx.resume_session != "" {
        if has_flag(args, ["--session-id", "--resume", "-r", "--continue"]) {
            harness::warn("user session flag wins; --resume-session skipped")
        } else {
            args.push("--session-id")
            args.push(ctx.resume_session)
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
        errors: [],
        auth: [
            "(?i)not\\s+signed\\s+in\\s+to\\s+github",
            "(?i)run\\s+`?/login`?\\s+to\\s+sign\\s+in",
        ],
        blocked: ["Do you want", "Allow .*\\?", "❯\\s+1\\.", "\\(y\\)es"],
        busy: ["[Ee]sc to cancel", "Working on it"],
        // The composer has no `>` prompt; its hint row is the stable
        // idle anchor.
        idle: ["^\\s*>\\s*$", "how can I help", "commands · \\? help"],
        scan_rows: 0,
        idle_after_ms: 0,
        debounce_ms: 0,
    }
}
