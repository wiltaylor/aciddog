// omp shares the pi-mono extension API; only the injection flag differs
// (`--hook` instead of `-e`). Handler scripts cannot import each other in
// wscript v1, so this file mirrors pi.wscript.

use harness

fn has_item(items: List[string], needle: string) -> bool {
    for i in items {
        if i == needle {
            return true
        }
    }
    false
}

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
    let args = ["--hook", ext].concat(ctx.user_args)
    // `run --model`: omp takes --model; user args win. A subscription pins
    // the provider — a bare model id would resolve credential-blind across
    // every provider omp knows (`gpt-5.6-luna` hits the API-key `openai`
    // provider, not the codex subscription), so qualify it. No model at all
    // is fine: omp's own default is credential-aware.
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
    // Tool disables: omp has no exclude flag, only the --tools allowlist
    // (default: all) — emit the complement of the disabled set, and only
    // when something is actually disabled. Keep this list in sync with
    // aciddog-pkg src/pkg/tools.rs; drift is fail-safe (new omp tools stay
    // off until refreshed). User tool flags win.
    let all_tools = ["read", "bash", "edit", "write", "grep", "glob", "lsp",
                     "python", "notebook", "inspect_image", "browser", "task",
                     "todo", "web_search", "ask"]
    let keep = []
    let dropped = false
    for t in all_tools {
        if has_item(ctx.disabled_tools, t) {
            dropped = true
        } else {
            keep.push(t)
        }
    }
    if dropped {
        if has_flag(args, ["--tools", "--no-tools"]) {
            harness::warn("user --tools/--no-tools wins; per-run tool disables skipped")
        } else {
            args.push("--tools")
            args.push(join_comma(keep))
        }
    }
    // `run --resume-session`: omp resumes by id (full ids beat the prefix
    // matching). User session flags win.
    if ctx.resume_session != "" {
        if has_flag(args, ["--resume", "-r", "--continue", "-c", "--session-dir", "--no-session"]) {
            harness::warn("user session flag wins; --resume-session skipped")
        } else {
            args.push("--resume")
            args.push(ctx.resume_session)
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
