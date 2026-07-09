use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::adapter::{HarnessAdapter, LaunchCtx, LaunchPlan, hook_command, proposal};
use super::{AgentState, StateSignal};
use crate::runner::session::Capabilities;

/// Claude Code: per-run hook injection via `--settings <json>` — nothing
/// persists in the user's config. Hooks cover working/blocked/idle and
/// subagent tracking (PreToolUse Task / SubagentStop).
pub struct Claude;

const EVENTS: &[&str] =
    &["Stop", "UserPromptSubmit", "Notification", "PreToolUse", "SubagentStop"];

impl HarnessAdapter for Claude {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn prepare_launch(&self, ctx: &LaunchCtx) -> Result<LaunchPlan> {
        let mut hooks = serde_json::Map::new();
        for event in EVENTS {
            hooks.insert(
                event.to_string(),
                json!([{
                    "hooks": [{
                        "type": "command",
                        "command": hook_command("claude", event),
                        "timeout": 10,
                    }]
                }]),
            );
        }
        let ours = json!({ "hooks": hooks });

        // If the user passed their own --settings, merge our hooks into it
        // rather than clobbering (claude takes the flag once).
        let mut args = ctx.user_args.to_vec();
        let mut merged = ours;
        if let Some(idx) = args.iter().position(|a| a == "--settings") {
            if let Some(val) = args.get(idx + 1).cloned() {
                let user: Value = if val.trim_start().starts_with('{') {
                    serde_json::from_str(&val).context("user --settings is not valid JSON")?
                } else {
                    serde_json::from_str(
                        &std::fs::read_to_string(&val)
                            .with_context(|| format!("failed to read --settings file {val}"))?,
                    )
                    .context("user --settings file is not valid JSON")?
                };
                merged = merge_settings(user, merged);
                args.remove(idx + 1);
                args.remove(idx);
            }
        }
        args.push("--settings".to_string());
        args.push(serde_json::to_string(&merged)?);

        Ok(LaunchPlan {
            args,
            extra_env: vec![],
            capabilities: Capabilities { hooks: true, waiting_subagents: true },
            trust_blocked_from_hooks: true,
        })
    }

    fn map_hook_event(&self, event: &str, payload: &Value) -> Option<StateSignal> {
        let source = format!("hook:claude:{event}");
        match event {
            "Stop" => Some(proposal(&source, AgentState::Idle, None)),
            "UserPromptSubmit" => Some(proposal(&source, AgentState::Working, None)),
            "Notification" => {
                // Fires for permission requests and waiting-for-input.
                let msg = payload.get("message").and_then(Value::as_str).unwrap_or("");
                Some(proposal(
                    &source,
                    AgentState::Blocked,
                    Some(json!({"message": msg})),
                ))
            }
            "PreToolUse" => {
                let tool = payload.get("tool_name").and_then(Value::as_str).unwrap_or("");
                if tool == "Task" {
                    Some(StateSignal::SubagentDelta { source, delta: 1 })
                } else {
                    Some(proposal(&source, AgentState::Working, None))
                }
            }
            "SubagentStop" => Some(StateSignal::SubagentDelta { source, delta: -1 }),
            _ => None,
        }
    }
}

/// Deep-merge `ours` into `user` (ours wins on scalar conflict; hook arrays
/// append).
fn merge_settings(mut user: Value, ours: Value) -> Value {
    fn merge(dst: &mut Value, src: Value) {
        match (dst, src) {
            (Value::Object(d), Value::Object(s)) => {
                for (k, v) in s {
                    match d.get_mut(&k) {
                        Some(existing) => merge(existing, v),
                        None => {
                            d.insert(k, v);
                        }
                    }
                }
            }
            (Value::Array(d), Value::Array(s)) => d.extend(s),
            (dst, src) => *dst = src,
        }
    }
    merge(&mut user, ours);
    user
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_settings_hooks_are_appended() {
        let user = json!({"hooks": {"Stop": [{"hooks": [{"type":"command","command":"mine"}]}]}, "model": "opus"});
        let ours = json!({"hooks": {"Stop": [{"hooks": [{"type":"command","command":"aicore _hook claude Stop"}]}]}});
        let merged = merge_settings(user, ours);
        assert_eq!(merged["model"], "opus");
        assert_eq!(merged["hooks"]["Stop"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn task_tool_maps_to_subagent_delta() {
        let sig = Claude.map_hook_event("PreToolUse", &json!({"tool_name": "Task"}));
        assert!(matches!(sig, Some(StateSignal::SubagentDelta { delta: 1, .. })));
        let sig = Claude.map_hook_event("PreToolUse", &json!({"tool_name": "Bash"}));
        assert!(matches!(
            sig,
            Some(StateSignal::Proposal { proposed: AgentState::Working, .. })
        ));
    }
}
