use serde::{Deserialize, Serialize};

/// The five externally visible agent states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Idle,
    Working,
    Blocked,
    WaitingSubagents,
    Error,
}

/// Snapshot published on the session's watch channel and returned by
/// `state.get`.
#[derive(Debug, Clone, Serialize)]
pub struct StateSnapshot {
    pub state: AgentState,
    pub since: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

impl StateSnapshot {
    pub fn initial() -> Self {
        StateSnapshot {
            // Harnesses boot busy: they only become idle once we see it.
            state: AgentState::Working,
            since: chrono::Utc::now().to_rfc3339(),
            source: "startup".to_string(),
            detail: None,
        }
    }
}

/// Notification payload broadcast to `state.subscribe` clients.
#[derive(Debug, Clone, Serialize)]
pub struct StateChanged {
    pub state: AgentState,
    pub prev: AgentState,
    pub source: String,
    pub ts: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
}

/// How much weight a signal carries when the engine reconciles conflicts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum SignalClass {
    /// Screen heuristics, input nudges.
    Weak,
    /// Transcript tails and other near-authoritative observations.
    Strong,
    /// Native hooks/plugins/extensions.
    Authoritative,
}

/// A raw observation flowing into the state engine.
#[derive(Debug, Clone)]
pub struct StateSignal {
    /// e.g. "hook:claude:Stop", "heuristic:blocked-dialog", "input", "exit"
    pub source: String,
    pub proposed: Option<AgentState>,
    pub class: SignalClass,
    #[allow(dead_code)]
    pub detail: Option<serde_json::Value>,
}

/// Minimal engine: applies authoritative proposals and weak blocked->working
/// input nudges. The full hybrid reconciliation (heuristics, quiescence,
/// subagent counting) layers on top of this loop.
pub async fn engine_loop(
    mut signals_rx: tokio::sync::mpsc::Receiver<StateSignal>,
    state_tx: tokio::sync::watch::Sender<StateSnapshot>,
    events_tx: tokio::sync::broadcast::Sender<StateChanged>,
) {
    while let Some(signal) = signals_rx.recv().await {
        let current = state_tx.borrow().state;
        let next = match signal.class {
            SignalClass::Authoritative | SignalClass::Strong => signal.proposed,
            SignalClass::Weak => match signal.proposed {
                Some(s) => Some(s),
                // Input while blocked: optimistically assume the question was
                // answered; the next real signal corrects us if not.
                None if signal.source == "input" && current == AgentState::Blocked => {
                    Some(AgentState::Working)
                }
                None => None,
            },
        };
        let Some(next) = next else { continue };
        if next == current {
            continue;
        }
        publish(&state_tx, &events_tx, next, &signal.source, signal.detail.clone());
    }
}

pub fn publish(
    state_tx: &tokio::sync::watch::Sender<StateSnapshot>,
    events_tx: &tokio::sync::broadcast::Sender<StateChanged>,
    next: AgentState,
    source: &str,
    detail: Option<serde_json::Value>,
) {
    let prev = state_tx.borrow().state;
    let now = chrono::Utc::now().to_rfc3339();
    let _ = state_tx.send(StateSnapshot {
        state: next,
        since: now.clone(),
        source: source.to_string(),
        detail: detail.clone(),
    });
    let _ = events_tx.send(StateChanged { state: next, prev, source: source.to_string(), ts: now, detail });
}
