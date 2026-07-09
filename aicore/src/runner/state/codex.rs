use anyhow::Result;
use serde_json::Value;

use super::adapter::{HarnessAdapter, LaunchCtx, LaunchPlan, proposal};
use super::{AgentState, StateSignal};
use crate::runner::session::Capabilities;

/// Codex CLI: no per-run hook flag exists, so signals come from install-once
/// entries in ~/.codex/hooks.json (see `aicore integrate codex`) that call
/// `aicore _hook codex <Event>`. The _hook client no-ops instantly when
/// AICORE_SOCKET is unset, so the entries are inert outside aicore sessions.
pub struct Codex;

impl HarnessAdapter for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn prepare_launch(&self, ctx: &LaunchCtx) -> Result<LaunchPlan> {
        let integrated = hooks_installed(ctx.home);
        if !integrated {
            tracing::warn!(
                "codex hooks integration not installed; run `aicore integrate codex` \
                 for hook-based state tracking (falling back to screen heuristics)"
            );
        }
        Ok(LaunchPlan {
            args: ctx.user_args.to_vec(),
            extra_env: vec![],
            capabilities: Capabilities { hooks: integrated, waiting_subagents: false },
            trust_blocked_from_hooks: integrated,
        })
    }

    fn map_hook_event(&self, event: &str, _payload: &Value) -> Option<StateSignal> {
        let source = format!("hook:codex:{event}");
        match event {
            "Stop" => Some(proposal(&source, AgentState::Idle, None)),
            "UserPromptSubmit" => Some(proposal(&source, AgentState::Working, None)),
            "PreToolUse" => Some(proposal(&source, AgentState::Working, None)),
            "PermissionRequest" => Some(proposal(&source, AgentState::Blocked, None)),
            // Session start: codex boots to its composer.
            "SessionStart" => Some(proposal(&source, AgentState::Idle, None)),
            _ => None,
        }
    }
}

pub fn hooks_installed(home: &std::path::Path) -> bool {
    let path = home.join(".codex/hooks.json");
    std::fs::read_to_string(path)
        .map(|s| s.contains("aicore\" _hook codex") || s.contains("aicore _hook codex"))
        .unwrap_or(false)
}
