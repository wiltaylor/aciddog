use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

use super::{AgentState, SignalClass, StateSignal};
use crate::runner::session::Capabilities;

#[allow(dead_code)]
pub struct LaunchCtx<'a> {
    pub socket_path: &'a Path,
    pub cache_dir: &'a Path,
    /// Config/state dirs of the harness's own installation (real $HOME).
    pub home: &'a Path,
    pub user_args: &'a [String],
}

pub struct LaunchPlan {
    /// Final argv (user args possibly rewritten + injection flags).
    pub args: Vec<String>,
    pub extra_env: Vec<(String, String)>,
    pub capabilities: Capabilities,
    /// This harness's hooks reliably cover the blocked state, so the
    /// heuristic blocked override should stay out of the way.
    pub trust_blocked_from_hooks: bool,
}

pub trait HarnessAdapter: Send + Sync {
    #[allow(dead_code)]
    fn name(&self) -> &'static str;

    /// Compute the final argv/env for launch, injecting state-reporting
    /// hooks where the harness supports per-run injection.
    fn prepare_launch(&self, ctx: &LaunchCtx) -> Result<LaunchPlan>;

    /// Map a raw `hook.event` (event name + payload from `aicore _hook`)
    /// into a state signal. Harness integrations that compute the state
    /// themselves use `state.report` instead and skip this.
    fn map_hook_event(&self, _event: &str, _payload: &Value) -> Option<StateSignal> {
        None
    }
}

pub fn adapter_for(harness: &str) -> Box<dyn HarnessAdapter> {
    match harness {
        "claude" => Box::new(super::claude::Claude),
        "codex" => Box::new(super::codex::Codex),
        "opencode" => Box::new(super::opencode::Opencode),
        "pi" => Box::new(super::pi::Pi { flag: "-e" }),
        // omp shares the pi-mono extension API; only the flag differs.
        "omp" => Box::new(super::pi::Pi { flag: "--hook" }),
        _ => Box::new(HeuristicsOnly), // copilot and unknown/custom harnesses
    }
}

/// Fallback adapter: no native signals, screen heuristics only.
pub struct HeuristicsOnly;

impl HarnessAdapter for HeuristicsOnly {
    fn name(&self) -> &'static str {
        "heuristics-only"
    }

    fn prepare_launch(&self, ctx: &LaunchCtx) -> Result<LaunchPlan> {
        Ok(LaunchPlan {
            args: ctx.user_args.to_vec(),
            extra_env: vec![],
            capabilities: Capabilities { hooks: false, waiting_subagents: false },
            trust_blocked_from_hooks: false,
        })
    }
}

/// The command line for a hook to call back into this binary.
pub fn hook_command(harness: &str, event: &str) -> String {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "aicore".to_string());
    format!("{exe} _hook {harness} {event}")
}

/// Materialize an embedded asset into the cache under a versioned filename.
/// Write-once: the version in the name keeps it fresh across upgrades.
pub fn materialize_asset(cache_dir: &Path, name: &str, contents: &str) -> Result<PathBuf> {
    let versioned = format!("{}-{}.{}",
        name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name),
        env!("CARGO_PKG_VERSION"),
        name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("txt"),
    );
    let path = cache_dir.join(versioned);
    if !path.exists() {
        std::fs::create_dir_all(cache_dir)?;
        std::fs::write(&path, contents)?;
    }
    Ok(path)
}

/// Convenience constructors used by adapters.
pub fn proposal(source: &str, state: AgentState, detail: Option<Value>) -> StateSignal {
    StateSignal::Proposal {
        source: source.to_string(),
        proposed: state,
        class: SignalClass::Authoritative,
        detail,
    }
}
