// Codex CLI: no per-run hook flag exists, so signals come from install-once
// entries in ~/.codex/hooks.json (see `aciddog-run integrate codex`) that call
// `aciddog-run _hook codex <Event>`. The _hook client no-ops instantly when
// ACIDDOG_RUN_SOCKET is unset, so the entries are inert outside aciddog-run sessions.

use harness
use fs
use keys
use re
use screen
use time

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
    // Second first-frame gate: with hooks.json installed (the integration
    // above), codex asks "Hooks need review" even in an already-trusted
    // directory. Its default row is a *submenu* ("1. Review hooks"), so no
    // bare Enter resolves it, and pre-seeding the answer is impractical — the
    // persisted key embeds the absolute hooks.json path, which for an isolated
    // session lives in that session's own CODEX_HOME and is different every
    // time. This flag suppresses it for the invocation only. It trusts
    // aciddog's own installed hook entries, in a session aciddog spawned with
    // approvals already bypassed. User args win.
    args = harness::defaulted_args(args,
        ["--dangerously-bypass-hook-trust"],
        ["--dangerously-bypass-hook-trust"])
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

// ---- first-frame gate backstop ------------------------------------------
//
// Codex shows two blocking selectors on its very first frame in a setup it has
// not seen: the folder-trust gate ("Do you trust the contents of this
// directory?") and, once ~/.codex/hooks.json is installed, "Hooks need
// review". Nobody answers either in a headless session — it registers as a
// working agent and then does nothing at all.
//
// The primary defence is deterministic and lives in Rust: aciddog-run
// pre-accepts folder trust in the session's own config.toml before spawn
// (runner/trust.rs), and prepare_launch above passes
// --dangerously-bypass-hook-trust. This is only the net for when one of those
// regresses.
//
// It answers *by label*, never with a bare Enter: the hooks gate's default row
// is "1. Review hooks", a submenu, so a press-Enter backstop would wedge one
// level deeper. It also only runs over the opening window — past that the same
// words can legitimately appear in the model's own output.

/// The selector number of the option row carrying `label` (`› 2. Yes, …` →
/// "2"), if such a row is on screen. Codex draws `›` where claude draws `❯`;
/// both are accepted so this reads the same on either.
fn option_number(rows: List[string], label: string) -> Option[string] {
    for row in rows {
        if row.contains(label) {
            match re::captures("^\\s*[❯›]?\\s*(\\d+)\\.", row) {
                Ok(found) => {
                    match found {
                        Some(caps) => {
                            match caps.get(1) {
                                Some(number) => return Some(number),
                                None => {}
                            }
                        }
                        None => {}
                    }
                }
                Err(_) => {}
            }
        }
    }
    None
}

/// Answer a first-frame gate identified by both its question text and the
/// label of the option to pick. Two signals, so ordinary output that merely
/// quotes one of them can never trigger it. Returns true once answered.
fn answer_gate(name: string, question: string, label: string) -> bool {
    let showing = screen::contains(question).unwrap_or(false)
    if !showing {
        return false
    }
    let rows = screen::lines().unwrap_or([])
    match option_number(rows, label) {
        Some(number) => {
            // Loud: reaching this means the pre-seeding did not take, which
            // is the actual bug to chase.
            harness::warn("answering codex's " + name + " gate from the automation backstop: " + number + ". " + label)
            match keys::text(number) {
                Ok(_) => true,
                Err(e) => {
                    harness::warn("failed to answer the " + name + " gate: " + e)
                    false
                }
            }
        }
        None => {
            harness::warn("codex's " + name + " gate is showing but '" + label + "' is not an option on screen; leaving it alone")
            false
        }
    }
}

fn automate() -> Result[unit, string] {
    // Both gates are first-frame only; 60s covers a slow start with room to
    // spare and keeps the watcher away from real session output. Waiting
    // (rather than polling) also unwinds the moment the session exits.
    let deadline = time::now_ms() + 60000
    let trusted = false
    let hooks_trusted = false
    while time::now_ms() < deadline {
        let left = deadline - time::now_ms()
        match screen::wait_for("Do you trust the contents of this directory|Hooks need review", left) {
            // Timed out, or the session is gone: either way there is nothing
            // left to answer.
            Err(_) => return Ok(()),
            Ok(_) => {}
        }
        if !trusted {
            trusted = answer_gate("folder-trust",
                "Do you trust the contents of this directory",
                "Yes, continue")
        }
        if !hooks_trusted {
            hooks_trusted = answer_gate("hook-trust",
                "Hooks need review",
                "Trust all and continue")
        }
        if trusted && hooks_trusted {
            return Ok(())
        }
        // A gate is on screen but was not answerable (unknown labels, or the
        // frame is still being drawn). Back off so this cannot spin.
        time::sleep_ms(500)?
    }
    Ok(())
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
