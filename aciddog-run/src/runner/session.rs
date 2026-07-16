use std::io::Write;
use std::sync::{Arc, Mutex};

use serde::Serialize;
use tokio::sync::{broadcast, mpsc, watch};

use super::emu::Emulator;
use super::state::{StateChanged, StateSnapshot};
use super::terminal::{Attachments, OutputChunk};

#[derive(Debug, Clone, Serialize)]
pub struct SessionMeta {
    pub harness: String,
    pub bin: String,
    pub pid: u32,
    pub child_pid: Option<u32>,
    pub cwd: String,
    pub started_at: String,
    pub socket: String,
    pub aciddog_run_version: String,
    pub interactive: bool,
    pub capabilities: Capabilities,
    /// Workspace agent-definition tag from `run --agent-name`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// `run --model` value; None = the harness's own default.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// subman account from `run --subscription`; None = the active login.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subscription: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct Capabilities {
    /// Native hook/plugin/extension state signals are wired up.
    pub hooks: bool,
    /// The harness can report the waiting-on-subagents state.
    pub waiting_subagents: bool,
}

/// Everything the socket/RPC side shares with the PTY pumps and the state
/// engine.
#[derive(Clone)]
pub struct SessionShared {
    pub emu: Arc<Mutex<Emulator>>,
    pub pty_writer: Arc<Mutex<Box<dyn Write + Send>>>,
    pub meta: Arc<SessionMeta>,
    /// Latest state snapshot (state.get).
    pub state_rx: watch::Receiver<StateSnapshot>,
    /// State-change events (state.subscribe notifications).
    pub events_tx: broadcast::Sender<StateChanged>,
    /// Raw signals into the state engine (hooks via state.report, key sends).
    pub signals_tx: mpsc::Sender<super::state::StateSignal>,
    /// Notified once when the child exits; carries the exit code.
    pub exited_rx: watch::Receiver<Option<i32>>,
    /// Maps raw hook.event calls into state signals.
    pub adapter: Arc<dyn super::state::adapter::HarnessAdapter>,
    /// The harness's own session id, captured from the first hook payload
    /// that carries one (claude hooks include `session_id`). taskbridge
    /// records it on the assigned task so a later spawn can resume it.
    pub native_session: Arc<std::sync::Mutex<Option<String>>>,
    /// Raw PTY output for attached terminals.
    pub output_tx: broadcast::Sender<OutputChunk>,
    /// Attached client sizes and PTY resize policy.
    pub attachments: Arc<Attachments>,
}
