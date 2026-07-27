// pi (pi-mono lineage): per-run TypeScript extension injected with
// `-e <path>`. The extension reports working/idle on agent lifecycle
// events via `state.report`.

use harness

fn join_comma(items: List[string]) -> string {
    let out = ""
    for i in items {
        if out == "" {
            out = i
        } else {
            out = out + "," + i
        }
    }
    out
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
    let ext = harness::materialize_asset(ctx.cache_dir, "pi-state.ts")?
    let args = ["-e", ext].concat(ctx.user_args)
    // `run --model`: pi takes --model; user args win. A subscription pins
    // the provider — a bare model id would resolve credential-blind across
    // every provider pi knows, so qualify it (`anthropic/haiku`). No model
    // at all is fine: pi's own default is credential-aware.
    if ctx.model != "" {
        if !has_flag(args, ["--model", "--provider"]) {
            args.push("--model")
            if ctx.subscription_provider != "" && !ctx.model.contains("/") {
                args.push(ctx.subscription_provider + "/" + ctx.model)
            } else {
                args.push(ctx.model)
            }
        }
    }
    if ctx.system_prompt != "" {
        if has_flag(args, ["--system-prompt", "--append-system-prompt"]) {
            harness::warn("user system-prompt flag wins; Aciddog system prompt skipped")
        } else {
            if ctx.system_prompt_mode == "replace" {
                args.push("--system-prompt")
            } else {
                args.push("--append-system-prompt")
            }
            args.push(ctx.system_prompt)
        }
    }
    // Tool disables: pi's --exclude-tools takes a comma list and applies to
    // built-in, extension and custom tools. User tool flags win.
    let excluded = join_comma(ctx.disabled_tools)
    if excluded != "" {
        if has_flag(args, ["--exclude-tools", "-xt", "--tools", "-t", "--no-tools", "-nt"]) {
            harness::warn("user tool flags win; per-run tool disables skipped")
        } else {
            args.push("--exclude-tools")
            args.push(excluded)
        }
    }
    // `run --resume-session`: pi's --session-id targets an exact project
    // session id, creating it fresh when the file is gone — resume-or-
    // create, which is what a task hand-back wants. User session flags win.
    if ctx.resume_session != "" {
        if has_flag(args, ["--session", "--session-id", "--continue", "-c", "--resume", "-r"]) {
            harness::warn("user session flag wins; --resume-session skipped")
        } else {
            args.push("--session-id")
            args.push(ctx.resume_session)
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
        errors: [],
        auth: [],
        blocked: ["❯\\s+1\\.", "Yes.*No", "[Aa]llow"],
        busy: ["esc.*interrupt"],
        idle: ["^\\s*›\\s*$", "^\\s*>\\s*$"],
        scan_rows: 0,
        idle_after_ms: 0,
        debounce_ms: 0,
    }
}
