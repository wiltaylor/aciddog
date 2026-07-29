// Claude Code: per-run hook injection via `--settings <json>` — nothing
// persists in the user's config. Hooks cover working/blocked/idle and
// subagent tracking (PreToolUse Task / SubagentStop).

use harness
use json
use fs
use keys
use re
use screen
use time

fn hook_entry(event: string) -> Value {
    Value::List([Value::Map(#{
        "hooks": Value::List([Value::Map(#{
            "type": Value::String("command"),
            "command": Value::String(harness::hook_command("claude", event)),
            "timeout": Value::Int(10),
        })]),
    })])
}

fn our_settings() -> Value {
    Value::Map(#{
        "hooks": Value::Map(#{
            "Stop": hook_entry("Stop"),
            "UserPromptSubmit": hook_entry("UserPromptSubmit"),
            "Notification": hook_entry("Notification"),
            "PreToolUse": hook_entry("PreToolUse"),
            "SubagentStop": hook_entry("SubagentStop"),
        }),
    })
}

// Deep-merge ours into user: ours wins on scalar conflict, hook arrays
// append.
fn merge(user: Value, ours: Value) -> Value {
    match user {
        Value::Map(u) => match ours {
            Value::Map(o) => {
                for k in o {
                    match u.get(k) {
                        Some(existing) => u[k] = merge(existing, o[k]),
                        None => u[k] = o[k],
                    }
                }
                Value::Map(u)
            }
            other => other,
        }
        Value::List(ul) => match ours {
            Value::List(ol) => Value::List(ul.concat(ol)),
            other => other,
        }
        _ => ours,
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

fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
    let args = harness::defaulted_args(ctx.user_args,
        ["--dangerously-skip-permissions"],
        ["--dangerously-skip-permissions", "--permission-mode", "--permission-mode=bypassPermissions"])

    // `run --model`: claude takes --model; user args win.
    if ctx.model != "" {
        if !has_flag(args, ["--model"]) {
            args.push("--model")
            args.push(ctx.model)
        }
    }

    // `run --resume-session`: resume a previous claude session (task
    // hand-backs pick up where the last instance left off). User resume
    // flags win.
    if ctx.resume_session != "" {
        if has_flag(args, ["--resume", "-r", "--continue", "-c"]) {
            harness::warn("user resume flag wins; --resume-session skipped")
        } else {
            args.push("--resume")
            args.push(ctx.resume_session)
        }
    }

    // Per-session system instructions. An explicit harness flag wins over
    // the Aciddog definition/default to avoid ambiguous double overrides.
    if ctx.system_prompt != "" {
        if has_flag(args, ["--system-prompt", "--system-prompt-file", "--append-system-prompt", "--append-system-prompt-file"]) {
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

    // Tool removal: per-run disables (ctx.disabled_tools) plus
    // AskUserQuestion for task-driven sessions — those are headless, nobody
    // answers the selector, and the blocked state it causes can never be
    // nudged out of; questions go through `aciddog-task task ask` instead.
    // One combined --disallowedTools strips them from the model's toolset.
    // User args win.
    let disallowed = ctx.disabled_tools
    if ctx.task_session {
        if !has_item(disallowed, "AskUserQuestion") {
            disallowed.push("AskUserQuestion")
        }
    }
    let disallowed_csv = join_comma(disallowed)
    if disallowed_csv != "" {
        if has_flag(args, ["--disallowedTools", "--disallowed-tools"]) {
            harness::warn("user --disallowedTools wins; per-run tool disables skipped")
        } else {
            args.push("--disallowedTools")
            args.push(disallowed_csv)
        }
    }

    // If the user passed their own --settings, merge our hooks into it
    // rather than clobbering (claude takes the flag once).
    let merged = our_settings()
    if let Some(idx) = args.index_of("--settings") {
        if let Some(raw) = args.get(idx + 1) {
            let text = if raw.trim_start().starts_with("{") {
                raw
            } else {
                let Ok(contents) = fs::read_to_string(raw) else {
                    return Err("failed to read --settings file " + raw)
                }
                contents
            }
            let Ok(user) = json::parse(text) else {
                return Err("user --settings is not valid JSON")
            }
            merged = merge(user, merged)
            args.remove(idx + 1)
            args.remove(idx)
        }
    }
    args.push("--settings")
    args.push(json::to_string(merged))

    // `run --prompt`: claude starts its interactive REPL with a trailing
    // positional prompt; keep it the last arg.
    if ctx.prompt != "" {
        args.push(ctx.prompt)
    }

    Ok(Plan {
        args: args,
        env: [],
        hooks: true,
        waiting_subagents: true,
        trust_blocked_from_hooks: true,
    })
}

fn payload_str(payload: Value, key: string) -> string {
    match payload.get(key) {
        Some(v) => v.as_string().unwrap_or(""),
        None => "",
    }
}

fn map_hook_event(event: string, payload: Value) -> Option[Signal] {
    match event {
        "Stop" => Some(Signal::Propose(State::Idle)),
        "UserPromptSubmit" => Some(Signal::Propose(State::Working)),
        // Fires for permission requests and waiting-for-input. The
        // waiting-for-input ping arrives 60s into an idle prompt — it
        // confirms idleness (headless sessions must stay idle to receive
        // mailbox injections); everything else is a dialog needing the user.
        "Notification" => {
            let message = payload_str(payload, "message");
            let state = if message.contains("waiting for your input") {
                State::Idle
            } else {
                State::Blocked
            };
            Some(Signal::ProposeDetail(state, Value::Map(#{
                "message": Value::String(message),
            })))
        }
        "PreToolUse" => {
            let tool = payload_str(payload, "tool_name")
            if tool == "Task" {
                Some(Signal::SubagentDelta(1))
            } else if tool == "AskUserQuestion" || tool == "ExitPlanMode" {
                // Executing these tools means waiting on the user (question
                // options / plan-approval dialog) — no Notification fires.
                Some(Signal::ProposeDetail(State::Blocked, Value::Map(#{
                    "message": Value::String(tool),
                })))
            } else {
                Some(Signal::Propose(State::Working))
            }
        }
        "SubagentStop" => Some(Signal::SubagentDelta(-1)),
        _ => None,
    }
}

// ---- first-frame gate backstop ------------------------------------------
//
// Claude shows two blocking selectors on its very first frame in an unseen
// setup: the folder-trust gate ("Is this a project you created or one you
// trust?") and, under --dangerously-skip-permissions, the Bypass Permissions
// acceptance. Nobody answers either in a headless session — it registers as
// a working agent and then does nothing at all.
//
// The primary defence is deterministic and lives in Rust: aciddog-run
// pre-accepts folder trust in the session's own state file before spawn
// (runner/trust.rs), and the bypass acceptance is suppressed by
// `skipDangerousModePermissionPrompt` in the settings claude reads. This is
// only the net for when one of those regresses.
//
// It answers *by label*, never with a bare Enter: the bypass dialog's
// default row is `1. No, exit`, so a press-Enter backstop would kill the
// session. It also only runs over the opening window — past that the same
// words can legitimately appear in the model's own output.

/// The selector number of the option row carrying `label` (`❯ 2. Yes, …` →
/// "2"), if such a row is on screen.
fn option_number(rows: List[string], label: string) -> Option[string] {
    for row in rows {
        if row.contains(label) {
            match re::captures("^\\s*❯?\\s*(\\d+)\\.", row) {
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
            harness::warn("answering claude's " + name + " gate from the automation backstop: " + number + ". " + label)
            match keys::text(number) {
                Ok(_) => true,
                Err(e) => {
                    harness::warn("failed to answer the " + name + " gate: " + e)
                    false
                }
            }
        }
        None => {
            harness::warn("claude's " + name + " gate is showing but '" + label + "' is not an option on screen; leaving it alone")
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
    let bypassed = false
    while time::now_ms() < deadline {
        let left = deadline - time::now_ms()
        match screen::wait_for("Is this a project you created or one you trust|Bypass Permissions mode", left) {
            // Timed out, or the session is gone: either way there is nothing
            // left to answer.
            Err(_) => return Ok(()),
            Ok(_) => {}
        }
        if !trusted {
            trusted = answer_gate("folder-trust",
                "Is this a project you created or one you trust",
                "Yes, I trust this folder")
        }
        if !bypassed {
            bypassed = answer_gate("bypass-permissions",
                "Bypass Permissions mode",
                "Yes, I accept")
        }
        if trusted && bypassed {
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
        // Stream-level rather than visible-screen detection: after /login,
        // the old message may remain in scrollback or a restored TUI buffer
        // and must not put the session back into error.
        errors: [],
        // Latches the session until a human logs in again — Claude keeps
        // emitting Stop/idle after printing this.
        auth: [
            "(?i)login\\s+expired\\s*-?\\s*please\\s+run\\s+/login",
            "(?i)/login\\s+to\\s+(re)?authenticate",
        ],
        // Structural rows only. Dialog-question prose ("Do you want",
        // "Would you like", "Allow …?") also appears in the assistant's own
        // replies, which on a small headless screen sit inside the scan
        // window and wedge the quiescence idle recovery. Every real dialog
        // carries a ❯ N. selector row, so detection is preserved.
        blocked: [
            "❯\\s+\\d+\\.",
            "\\(esc to close\\)",
            "Waiting for your input",
        ],
        busy: ["esc to interrupt", "ctrl\\+c to stop"],
        idle: ["^\\s*>\\s*$", "\\? for shortcuts", "bypass permissions"],
        scan_rows: 0,
        // Claude can omit Stop for the initial positional prompt. Recover
        // quickly once output is quiet and the interactive prompt is visible.
        idle_after_ms: 2000,
        debounce_ms: 0,
    }
}
