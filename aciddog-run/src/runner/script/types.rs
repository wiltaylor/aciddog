//! Boundary types crossing between Rust and handler scripts. All are
//! `#[derive(Script)]` data types: scripts construct and match them by
//! value.

use wscript::Script;
use wscript::std_modules::DynValue;

use crate::runner::session::Capabilities;
use crate::runner::state::adapter::{LaunchCtx, LaunchPlan};
use crate::runner::state::{AgentState, StateSignal};

use super::jsonconv;

/// Script-side view of [`LaunchCtx`].
#[derive(Script, Clone, Debug)]
pub struct Launch {
    pub socket_path: String,
    pub cache_dir: String,
    pub home: String,
    pub user_args: Vec<String>,
    /// Model requested via `run --model`; "" = unset.
    pub model: String,
    /// Initial interactive prompt via `run --prompt`; "" = unset.
    pub prompt: String,
    /// Effective system instructions and their relationship to the harness's
    /// built-in prompt.
    pub system_prompt: String,
    pub system_prompt_mode: String,
    /// Task-daemon-driven session: handlers should disable tools that wait
    /// on a terminal user (questions go through `aciddog-task task ask`).
    pub task_session: bool,
    /// Tool ids to disable, mapped to the harness's own mechanism.
    pub disabled_tools: Vec<String>,
    /// pi-ecosystem provider id of the session's subscription ("anthropic",
    /// "openai-codex", …); "" = none. pi/omp handlers qualify `--model` and
    /// scope `--models` with it.
    pub subscription_provider: String,
    /// Harness-native session id to resume; "" = fresh session.
    pub resume_session: String,
}

impl From<&LaunchCtx<'_>> for Launch {
    fn from(ctx: &LaunchCtx<'_>) -> Self {
        Launch {
            socket_path: ctx.socket_path.display().to_string(),
            cache_dir: ctx.cache_dir.display().to_string(),
            home: ctx.home.display().to_string(),
            user_args: ctx.user_args.to_vec(),
            model: ctx.model.to_string(),
            prompt: ctx.prompt.to_string(),
            system_prompt: ctx.system_prompt.to_string(),
            system_prompt_mode: ctx.system_prompt_mode.as_str().to_string(),
            task_session: ctx.task_session,
            disabled_tools: ctx.disabled_tools.to_vec(),
            subscription_provider: ctx.subscription_provider.to_string(),
            resume_session: ctx.resume_session.to_string(),
        }
    }
}

/// Tuples do not cross the script boundary; env entries do.
#[derive(Script, Clone, Debug)]
pub struct EnvVar {
    pub name: String,
    pub value: String,
}

/// Script-side view of [`LaunchPlan`] with capabilities flattened.
#[derive(Script, Clone, Debug)]
pub struct Plan {
    pub args: Vec<String>,
    pub env: Vec<EnvVar>,
    pub hooks: bool,
    pub waiting_subagents: bool,
    pub trust_blocked_from_hooks: bool,
}

impl From<Plan> for LaunchPlan {
    fn from(p: Plan) -> Self {
        LaunchPlan {
            args: p.args,
            extra_env: p.env.into_iter().map(|e| (e.name, e.value)).collect(),
            capabilities: Capabilities {
                hooks: p.hooks,
                waiting_subagents: p.waiting_subagents,
            },
            trust_blocked_from_hooks: p.trust_blocked_from_hooks,
        }
    }
}

/// The agent states, mirrored for scripts.
#[derive(Script, Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Idle,
    Working,
    Blocked,
    WaitingSubagents,
    Error,
    /// Provider login required. Latches until a human resolves it.
    Auth,
}

impl From<State> for AgentState {
    fn from(s: State) -> Self {
        match s {
            State::Idle => AgentState::Idle,
            State::Working => AgentState::Working,
            State::Blocked => AgentState::Blocked,
            State::WaitingSubagents => AgentState::WaitingSubagents,
            State::Error => AgentState::Error,
            State::Auth => AgentState::Auth,
        }
    }
}

/// What a handler's `map_hook_event` returns. The host wraps it with the
/// signal source and class.
#[derive(Script, Clone, Debug)]
pub enum Signal {
    Propose(State),
    ProposeDetail(State, DynValue),
    SubagentDelta(i64),
}

impl Signal {
    /// Attach the source and authoritative class the Rust adapters used.
    pub fn into_state_signal(self, source: String) -> StateSignal {
        match self {
            Signal::Propose(state) => StateSignal::Proposal {
                source,
                proposed: state.into(),
                detail: None,
            },
            Signal::ProposeDetail(state, detail) => StateSignal::Proposal {
                source,
                proposed: state.into(),
                detail: Some(jsonconv::to_serde(&detail)),
            },
            Signal::SubagentDelta(delta) => StateSignal::SubagentDelta { source, delta },
        }
    }
}

/// Declarative screen-classification rules a handler exports once at
/// startup. Pattern strings are compiled into the Rust `RuleSet`; zero
/// timings mean "use the built-in default".
#[derive(Script, Clone, Debug, Default)]
pub struct Rules {
    /// Error messages matched against newly emitted terminal text. Unlike
    /// visible-screen rules these are occurrence-triggered, so scrollback
    /// and restored terminal buffers cannot replay an old error.
    pub errors: Vec<String>,
    /// Provider authentication failures (expired login, rejected key,
    /// exhausted credit). Occurrence-triggered like `errors`, but they latch
    /// the session into `auth` until a human resolves it — a harness with
    /// dead credentials keeps reporting itself idle.
    pub auth: Vec<String>,
    pub blocked: Vec<String>,
    pub busy: Vec<String>,
    pub idle: Vec<String>,
    pub scan_rows: i64,
    pub idle_after_ms: i64,
    pub debounce_ms: i64,
}
