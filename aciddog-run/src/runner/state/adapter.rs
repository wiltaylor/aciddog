use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::Value;

use super::StateSignal;
use super::heuristics::RuleSet;
use crate::config::HarnessOverrides;
use crate::runner::script::host::SessionIoHost;
use crate::runner::session::Capabilities;

pub struct LaunchCtx<'a> {
    pub socket_path: &'a Path,
    pub cache_dir: &'a Path,
    /// Config/state dirs of the harness's own installation (real $HOME).
    pub home: &'a Path,
    pub user_args: &'a [String],
    /// Model to launch with; empty = unset. Handlers map it to the
    /// harness's own flag.
    pub model: &'a str,
    /// Initial interactive prompt; empty = unset. Handlers map it to the
    /// harness's flag or trailing positional.
    pub prompt: &'a str,
    /// Effective system prompt after composing harness defaults and
    /// per-session overrides; empty = unset.
    pub system_prompt: &'a str,
    pub system_prompt_mode: crate::system_prompt::SystemPromptMode,
    /// Session is task-daemon driven (taskbridge activation resolved), so
    /// interactive-only tools that wait on a terminal user should be
    /// disabled — questions go through `aciddog-task task ask`.
    pub task_session: bool,
    /// Tool ids to disable, mapped per harness by the handler.
    pub disabled_tools: &'a [String],
    /// The pi-ecosystem provider id of the session's subscription
    /// ("anthropic" | "openai-codex" | "github-copilot" | "zai"); "" = no
    /// subscription or a harness with its own single provider. pi/omp
    /// handlers scope model resolution to it — bare model ids would
    /// otherwise resolve credential-blind across every provider.
    pub subscription_provider: &'a str,
    /// Harness-native session id to resume instead of starting fresh
    /// (task hand-backs); "" = fresh session. Handlers map it to their
    /// harness's resume flag or warn when unsupported.
    pub resume_session: &'a str,
}

#[derive(Debug)]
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
    /// Compute the final argv/env for launch, injecting state-reporting
    /// hooks where the harness supports per-run injection.
    fn prepare_launch(&self, ctx: &LaunchCtx) -> Result<LaunchPlan>;

    /// Map a raw `hook.event` (event name + payload from `aciddog-run _hook`)
    /// into a state signal. Harness integrations that compute the state
    /// themselves use `state.report` instead and skip this.
    fn map_hook_event(&self, _event: &str, _payload: &Value) -> Option<StateSignal> {
        None
    }

    /// Screen-classification rules for this harness.
    fn ruleset(&self, overrides: Option<&HarnessOverrides>) -> RuleSet {
        super::heuristics::fallback(overrides)
    }

    /// Hand the adapter live session IO once the PTY and emulator exist.
    fn bind_session(&self, _io: SessionIoHost) {}

    /// Start the handler's automation thread, if it defines one.
    fn spawn_automation(&self) -> Option<std::thread::JoinHandle<()>> {
        None
    }
}

/// Fallback adapter: no native signals, screen heuristics only.
pub struct HeuristicsOnly;

impl HarnessAdapter for HeuristicsOnly {
    fn prepare_launch(&self, ctx: &LaunchCtx) -> Result<LaunchPlan> {
        if !ctx.model.is_empty()
            || !ctx.prompt.is_empty()
            || !ctx.system_prompt.is_empty()
            || !ctx.disabled_tools.is_empty()
        {
            tracing::warn!(
                "--model/--prompt/--system-prompt/--disable-tool ignored: no handler for this harness maps them"
            );
        }
        Ok(LaunchPlan {
            args: ctx.user_args.to_vec(),
            extra_env: vec![],
            capabilities: Capabilities {
                hooks: false,
                waiting_subagents: false,
            },
            trust_blocked_from_hooks: false,
        })
    }
}

/// AiCore launches supported harnesses in their native autonomy mode by
/// default. Preserve explicit user args, but do not duplicate equivalent flags.
pub fn defaulted_args(
    user_args: &[String],
    injected: &[&str],
    equivalents: &[&str],
) -> Vec<String> {
    let mut args = user_args.to_vec();
    if !args.iter().any(|arg| {
        equivalents.iter().any(|flag| {
            arg == flag
                || arg
                    .strip_prefix(flag)
                    .is_some_and(|rest| rest.starts_with('='))
        })
    }) {
        for flag in injected.iter().rev() {
            args.insert(0, (*flag).to_string());
        }
    }
    args
}

/// The command line for a hook to call back into this binary.
pub fn hook_command(harness: &str, event: &str) -> String {
    let exe = std::env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "aciddog-run".to_string());
    format!("{exe} _hook {harness} {event}")
}

/// Materialize an embedded asset into the cache under a versioned filename.
/// Write-once: the version in the name keeps it fresh across upgrades.
pub fn materialize_asset(cache_dir: &Path, name: &str, contents: &str) -> Result<PathBuf> {
    let versioned = format!(
        "{}-{}.{}",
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaulted_args_injects_once() {
        assert_eq!(
            defaulted_args(&[], &["--allow-all"], &["--allow-all", "--yolo"]),
            vec!["--allow-all".to_string()]
        );

        let user = vec!["--model".to_string(), "gpt-5".to_string()];
        assert_eq!(
            defaulted_args(&user, &["--allow-all"], &["--allow-all", "--yolo"]),
            vec![
                "--allow-all".to_string(),
                "--model".to_string(),
                "gpt-5".to_string()
            ]
        );

        let user = vec![
            "--yolo".to_string(),
            "--model".to_string(),
            "gpt-5".to_string(),
        ];
        assert_eq!(
            defaulted_args(&user, &["--allow-all"], &["--allow-all", "--yolo"]),
            user
        );
    }
}
