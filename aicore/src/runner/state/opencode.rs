use anyhow::Result;

use super::adapter::{HarnessAdapter, LaunchCtx, LaunchPlan};
use crate::runner::session::Capabilities;

/// opencode: signals come from an install-once JS plugin (see
/// `aicore integrate opencode`) that computes states itself and calls
/// `state.report` over the socket — no event mapping needed here. The
/// plugin is inert unless AICORE_SOCKET is set.
pub struct Opencode;

pub fn plugin_path(home: &std::path::Path) -> std::path::PathBuf {
    home.join(".config/opencode/plugins/aicore-agent-state.js")
}

impl HarnessAdapter for Opencode {
    fn name(&self) -> &'static str {
        "opencode"
    }

    fn prepare_launch(&self, ctx: &LaunchCtx) -> Result<LaunchPlan> {
        let integrated = plugin_path(ctx.home).exists();
        if !integrated {
            tracing::warn!(
                "opencode plugin integration not installed; run `aicore integrate opencode` \
                 for event-based state tracking (falling back to screen heuristics)"
            );
        }
        Ok(LaunchPlan {
            args: ctx.user_args.to_vec(),
            extra_env: vec![],
            capabilities: Capabilities { hooks: integrated, waiting_subagents: false },
            trust_blocked_from_hooks: integrated,
        })
    }
}
