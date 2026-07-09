use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::dirs::Dirs;
use crate::runner::state::adapter::hook_command;

const OPENCODE_PLUGIN: &str = include_str!("../../assets/opencode-state.js");

/// Codex events wired to `aciddog-run _hook codex <Event>`.
const CODEX_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PermissionRequest",
    "Stop",
];

pub fn integrate(harness: &str, remove: bool, dirs: &Dirs) -> Result<()> {
    match harness {
        "codex" => codex(remove, dirs),
        "opencode" => opencode(remove, dirs),
        other => anyhow::bail!(
            "no persistent integration for '{other}' — claude/pi/omp are injected per-run, \
             copilot has no hook surface (heuristics only)"
        ),
    }
}

/// Install env-gated hook entries into ~/.codex/hooks.json. Entries are
/// identified as ours by the `aciddog-run _hook codex` command substring; the
/// _hook client no-ops when ACIDDOG_RUN_SOCKET is unset, so they are inert
/// outside aciddog-run sessions.
fn codex(remove: bool, dirs: &Dirs) -> Result<()> {
    let path = dirs.home.join(".codex/hooks.json");
    let mut root: Value = match std::fs::read_to_string(&path) {
        Ok(s) => serde_json::from_str(&s)
            .with_context(|| format!("{} is not valid JSON", path.display()))?,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => json!({"hooks": {}}),
        Err(e) => return Err(e).context(format!("failed to read {}", path.display())),
    };
    if !root.get("hooks").is_some_and(Value::is_object) {
        root["hooks"] = json!({});
    }
    let hooks = root["hooks"].as_object_mut().unwrap();

    // Strip our entries everywhere first (idempotent reinstall/remove).
    for (_, entries) in hooks.iter_mut() {
        if let Value::Array(list) = entries {
            list.retain(|group| {
                !group["hooks"]
                    .as_array()
                    .is_some_and(|hs| hs.iter().any(is_aciddog_run_codex_hook))
            });
        }
    }

    if !remove {
        for event in CODEX_EVENTS {
            let group = json!({
                "hooks": [{
                    "type": "command",
                    "command": hook_command("codex", event),
                    "timeout": 10,
                }]
            });
            match hooks.get_mut(*event) {
                Some(Value::Array(list)) => list.push(group),
                _ => {
                    hooks.insert(event.to_string(), json!([group]));
                }
            }
        }
    }

    // Drop now-empty event arrays so removal leaves no clutter.
    hooks.retain(|_, v| v.as_array().is_none_or(|a| !a.is_empty()));

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, serde_json::to_string_pretty(&root)? + "\n")
        .with_context(|| format!("failed to write {}", path.display()))?;
    println!(
        "{} codex hooks in {}{}",
        if remove { "removed" } else { "installed" },
        path.display(),
        if remove {
            ""
        } else {
            "\nnote: codex may ask you to trust the new hooks on next start"
        }
    );
    Ok(())
}

fn is_aciddog_run_codex_hook(hook: &Value) -> bool {
    hook["command"]
        .as_str()
        .is_some_and(|c| c.contains("aciddog-run") && c.contains("_hook codex"))
}

/// Install the env-gated state-reporting plugin for opencode.
fn opencode(remove: bool, dirs: &Dirs) -> Result<()> {
    let path = dirs
        .home
        .join(".config/opencode/plugins/aciddog-run-agent-state.js");
    if remove {
        match std::fs::remove_file(&path) {
            Ok(()) => println!("removed {}", path.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                println!("not installed: {}", path.display())
            }
            Err(e) => return Err(e).context(format!("failed to remove {}", path.display())),
        }
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&path, OPENCODE_PLUGIN)
        .with_context(|| format!("failed to write {}", path.display()))?;
    println!("installed {}", path.display());
    Ok(())
}
