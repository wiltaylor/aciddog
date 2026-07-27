pub mod adapter;
pub mod heuristics;
pub mod output_errors;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::Instant;

use super::emu::Emulator;
use heuristics::RuleSet;

/// The externally visible agent states.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    Idle,
    Working,
    Blocked,
    WaitingSubagents,
    Error,
    /// The harness cannot talk to its provider until someone logs in again
    /// (expired OAuth, rejected API key, exhausted credit). Unlike every
    /// other state this one is *latched*: nothing the harness reports moves
    /// it, because a harness that can't authenticate happily reports itself
    /// idle. Only a human clears it — real keyboard input at the terminal,
    /// or `state.clear_auth`.
    Auth,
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

/// A raw observation flowing into the state engine. Proposals come from
/// trusted sources only (hooks, transcript tails, `state.report`); screen
/// heuristics enter through the engine's periodic scan
/// (`apply_heuristic_view`), never as proposals.
#[derive(Debug, Clone)]
pub enum StateSignal {
    Proposal {
        /// e.g. "hook:claude:Stop", "transcript:idle"
        source: String,
        proposed: AgentState,
        detail: Option<serde_json::Value>,
    },
    /// A subagent was spawned (+1) or finished (-1). Claude only, today.
    SubagentDelta { source: String, delta: i64 },
    /// Bytes were sent to the PTY via keys.send or the user's keyboard was
    /// active while blocked — optimistically unblocks. `user` distinguishes
    /// a real person typing at the terminal from programmatic injection
    /// (mail/chat delivery, nudges, handler automation): only a person can
    /// clear a latched auth state, or an injected prompt would silently
    /// "resolve" a login the user never performed.
    Input { user: bool },
    /// The user says the login is sorted — unlatch and re-observe.
    ClearAuth,
}

pub struct EngineParams {
    pub rules: RuleSet,
    /// The harness's hooks reliably report blocked; suppress the heuristic
    /// blocked override while authoritative signals are flowing.
    pub trust_blocked_from_hooks: bool,
}

/// How stale the newest authoritative signal may be before a heuristic
/// blocked detection is allowed to override a `working` state.
const AUTH_FRESH: Duration = Duration::from_secs(2);

/// Hybrid reconciliation engine.
///
/// Hook signals are edge-triggered facts; heuristics are level-triggered
/// screen observations. While authoritative signals flow, they own the
/// state, with two safety overrides: a high-confidence blocked dialog on
/// screen (hooks missed a permission prompt), and quiescence + idle prompt
/// (a lost Stop hook). If no authoritative signal has ever arrived, the
/// debounced heuristic view drives the state entirely.
pub async fn engine_loop(
    params: EngineParams,
    emu: Arc<Mutex<Emulator>>,
    mut signals_rx: mpsc::Receiver<StateSignal>,
    activity_rx: watch::Receiver<std::time::Instant>,
    state_tx: watch::Sender<StateSnapshot>,
    events_tx: broadcast::Sender<StateChanged>,
) {
    let mut activity_rx = activity_rx;
    let debounce = Duration::from_millis(params.rules.debounce_ms.max(50));
    let idle_after = Duration::from_millis(params.rules.idle_after_ms.max(1000));

    let mut last_auth: Option<(AgentState, Instant)> = None;
    let mut subagents: i64 = 0;
    let mut last_activity = Instant::now();
    let mut scan_at: Option<Instant> = None;
    let mut quiesced = false;
    // Stream errors describe a condition that ordinary Claude hooks cannot
    // resolve. In particular, Claude emits an idle/Stop signal after printing
    // "Login expired", which must not hide the required /login action.
    let mut output_error_active = false;
    // Auth is the same idea taken further: it latches until a human clears
    // it. A harness with dead credentials keeps reporting Stop/idle, so
    // without the latch the badge flickers back to "idle" and the agent looks
    // healthy while every turn fails.
    let mut auth_active = false;

    let far_future = || Instant::now() + Duration::from_secs(3600);

    loop {
        let quiescence_at = if quiesced {
            far_future()
        } else {
            last_activity + idle_after
        };
        let deadline = scan_at.unwrap_or_else(far_future).min(quiescence_at);

        tokio::select! {
            sig = signals_rx.recv() => {
                let Some(sig) = sig else { break };
                match sig {
                    StateSignal::Proposal { source, proposed, detail } => {
                        if proposed == AgentState::Auth {
                            auth_active = true;
                            last_auth = Some((proposed, Instant::now()));
                            publish(&state_tx, &events_tx, AgentState::Auth, &source, detail);
                            continue;
                        }
                        if auth_active {
                            tracing::debug!(%source, ?proposed, "ignoring state while login is unresolved");
                            continue;
                        }
                        let is_output_error = source == "output:error"
                            && proposed == AgentState::Error;
                        if is_output_error {
                            output_error_active = true;
                        } else if output_error_active {
                            tracing::debug!(%source, ?proposed, "ignoring state while terminal error awaits user recovery");
                            continue;
                        }
                        last_auth = Some((proposed, Instant::now()));
                        let effective = overlay_subagents(proposed, subagents);
                        publish(&state_tx, &events_tx, effective, &source, detail);
                    }
                    StateSignal::SubagentDelta { source, delta } => {
                        subagents = (subagents + delta).max(0);
                        if output_error_active || auth_active {
                            continue;
                        }
                        let base = last_auth
                            .map(|(s, _)| s)
                            .unwrap_or(state_tx.borrow().state);
                        if matches!(base, AgentState::Working | AgentState::WaitingSubagents) {
                            let effective = overlay_subagents(AgentState::Working, subagents);
                            publish(&state_tx, &events_tx, effective, &source, None);
                        }
                    }
                    StateSignal::ClearAuth => {
                        if auth_active {
                            auth_active = false;
                            last_auth = None;
                            // Occurrences are watermarked, so the historical
                            // "please log in" text cannot re-latch us.
                            publish(
                                &state_tx,
                                &events_tx,
                                AgentState::Working,
                                "auth:cleared",
                                None,
                            );
                        }
                    }
                    StateSignal::Input { user } => {
                        let current = state_tx.borrow().clone();
                        if auth_active {
                            // Only a person at the keyboard counts as having
                            // dealt with the login; injected prompts do not.
                            if user {
                                auth_active = false;
                                last_auth = None;
                                publish(
                                    &state_tx,
                                    &events_tx,
                                    AgentState::Working,
                                    "input:auth-recovery",
                                    None,
                                );
                            }
                        } else if output_error_active {
                            output_error_active = false;
                            last_auth = None;
                            // The user is acting on the terminal error
                            // (notably Claude's `/login`). Error occurrences
                            // are watermarked, so historical text cannot
                            // immediately put the session back in error.
                            publish(
                                &state_tx,
                                &events_tx,
                                AgentState::Working,
                                "input:error-recovery",
                                None,
                            );
                        } else if current.state == AgentState::Blocked {
                            // Optimistic: input while blocked usually answers
                            // the question. The next signal corrects us.
                            publish(&state_tx, &events_tx, AgentState::Working, "input", None);
                        }
                    }
                }
            }
            changed = activity_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                last_activity = Instant::now();
                quiesced = false;
                scan_at = Some(last_activity + debounce);
                tracing::trace!("activity; scan scheduled");
            }
            _ = tokio::time::sleep_until(deadline) => {
                let now = Instant::now();
                // A latched login outranks every screen observation: the
                // harness redraws its ordinary idle prompt underneath the
                // error, and that must not read as healthy.
                if auth_active {
                    scan_at = None;
                    quiesced = true;
                    continue;
                }
                if scan_at.is_some_and(|at| now >= at) {
                    scan_at = None;
                    let view = scan(&emu, &params.rules);
                    tracing::debug!(?view, "heuristic scan");
                    apply_heuristic_view(
                        view,
                        "heuristic:screen",
                        &params,
                        &last_auth,
                        subagents,
                        &state_tx,
                        &events_tx,
                    );
                }
                if !quiesced && now >= quiescence_at {
                    quiesced = true;
                    // A lost Stop hook: output has been quiet for a long time
                    // while we still claim "working". Trust the idle prompt.
                    if state_tx.borrow().state == AgentState::Working
                        && scan(&emu, &params.rules) == Some(AgentState::Idle)
                    {
                        last_auth = None;
                        publish(
                            &state_tx,
                            &events_tx,
                            AgentState::Idle,
                            "heuristic:quiescence",
                            None,
                        );
                    }
                }
            }
        }
    }
}

fn scan(emu: &Arc<Mutex<Emulator>>, rules: &RuleSet) -> Option<AgentState> {
    // A freshly spawned TUI draws top-aligned, leaving blank rows below —
    // the prompt lives at the bottom of the content, not of the grid. Trim
    // trailing blank rows before taking the scan window.
    let rows = emu.lock().unwrap().bottom_rows(u16::MAX);
    let content_end = rows
        .iter()
        .rposition(|r| !r.trim().is_empty())
        .map_or(0, |i| i + 1);
    let start = content_end.saturating_sub(rules.scan_rows as usize);
    rules.classify(&rows[start..content_end])
}

fn overlay_subagents(base: AgentState, subagents: i64) -> AgentState {
    if base == AgentState::Working && subagents > 0 {
        AgentState::WaitingSubagents
    } else {
        base
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_heuristic_view(
    view: Option<AgentState>,
    source: &str,
    params: &EngineParams,
    last_auth: &Option<(AgentState, Instant)>,
    subagents: i64,
    state_tx: &watch::Sender<StateSnapshot>,
    events_tx: &broadcast::Sender<StateChanged>,
) {
    let Some(view) = view else { return };
    match last_auth {
        // No hook has ever reported: heuristics own the state.
        None => {
            let effective = overlay_subagents(view, subagents);
            publish(state_tx, events_tx, effective, source, None);
        }
        Some((auth_state, at)) => {
            // Override 1: permission dialog the hooks did not report.
            if view == AgentState::Blocked
                && *auth_state == AgentState::Working
                && !params.trust_blocked_from_hooks
                && at.elapsed() > AUTH_FRESH
            {
                publish(state_tx, events_tx, AgentState::Blocked, source, None);
            }
            // (Override 2 — quiescence — runs on its own timer.)
        }
    }
}

pub fn publish(
    state_tx: &watch::Sender<StateSnapshot>,
    events_tx: &broadcast::Sender<StateChanged>,
    next: AgentState,
    source: &str,
    detail: Option<serde_json::Value>,
) {
    let prev = state_tx.borrow().state;
    if prev == next {
        return;
    }
    let now = chrono::Utc::now().to_rfc3339();
    let _ = state_tx.send(StateSnapshot {
        state: next,
        since: now.clone(),
        source: source.to_string(),
        detail: detail.clone(),
    });
    let _ = events_tx.send(StateChanged {
        state: next,
        prev,
        source: source.to_string(),
        ts: now,
        detail,
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spin the engine and hand back the signal sender + state receiver.
    fn engine(rules: RuleSet) -> (mpsc::Sender<StateSignal>, watch::Receiver<StateSnapshot>) {
        let emu = Arc::new(Mutex::new(Emulator::new(24, 80, 0)));
        let (state_tx, state_rx) = watch::channel(StateSnapshot::initial());
        let (events_tx, _keep) = broadcast::channel(16);
        let (signals_tx, signals_rx) = mpsc::channel(16);
        let (activity_tx, activity_rx) = watch::channel(std::time::Instant::now());
        std::mem::forget((events_tx.clone(), activity_tx));
        tokio::spawn(engine_loop(
            EngineParams {
                rules,
                trust_blocked_from_hooks: true,
            },
            emu,
            signals_rx,
            activity_rx,
            state_tx,
            events_tx,
        ));
        (signals_tx, state_rx)
    }

    async fn settle() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    async fn propose(tx: &mpsc::Sender<StateSignal>, source: &str, proposed: AgentState) {
        tx.send(StateSignal::Proposal {
            source: source.into(),
            proposed,
            detail: None,
        })
        .await
        .unwrap();
        settle().await;
    }

    /// An unauthenticated harness keeps reporting itself idle, so `auth`
    /// latches: nothing but a human moves it.
    #[tokio::test]
    async fn auth_latches_until_a_human_clears_it() {
        let (tx, rx) = engine(heuristics::fallback(None));

        propose(&tx, "output:auth", AgentState::Auth).await;
        assert_eq!(rx.borrow().state, AgentState::Auth);

        // Hook traffic cannot dislodge it, however authoritative.
        for reported in [AgentState::Idle, AgentState::Working, AgentState::Blocked] {
            propose(&tx, "hook:claude:Stop", reported).await;
            assert_eq!(
                rx.borrow().state,
                AgentState::Auth,
                "{reported:?} must not clear a latched login"
            );
        }

        // Neither can injected input — mail/chat delivery and nudges all
        // arrive this way, and none of them logged anybody in.
        tx.send(StateSignal::Input { user: false }).await.unwrap();
        settle().await;
        assert_eq!(rx.borrow().state, AgentState::Auth);

        // A person typing at the terminal does.
        tx.send(StateSignal::Input { user: true }).await.unwrap();
        settle().await;
        assert_eq!(rx.borrow().state, AgentState::Working);
        assert_eq!(rx.borrow().source, "input:auth-recovery");

        // …and afterwards ordinary reporting owns the state again.
        propose(&tx, "hook:claude:Stop", AgentState::Idle).await;
        assert_eq!(rx.borrow().state, AgentState::Idle);
    }

    #[tokio::test]
    async fn clear_auth_unlatches_without_touching_the_terminal() {
        let (tx, rx) = engine(heuristics::fallback(None));

        propose(&tx, "output:auth", AgentState::Auth).await;
        assert_eq!(rx.borrow().state, AgentState::Auth);

        tx.send(StateSignal::ClearAuth).await.unwrap();
        settle().await;
        assert_eq!(rx.borrow().state, AgentState::Working);
        assert_eq!(rx.borrow().source, "auth:cleared");

        propose(&tx, "hook:claude:Stop", AgentState::Idle).await;
        assert_eq!(rx.borrow().state, AgentState::Idle);
    }

    /// A headless agent has no terminal to type at, so ClearAuth is the only
    /// route — and it must be a no-op when nothing is latched.
    #[tokio::test]
    async fn clear_auth_is_inert_when_not_latched() {
        let (tx, rx) = engine(heuristics::fallback(None));
        propose(&tx, "hook:claude:Stop", AgentState::Idle).await;
        tx.send(StateSignal::ClearAuth).await.unwrap();
        settle().await;
        assert_eq!(rx.borrow().state, AgentState::Idle);
    }

    #[tokio::test]
    async fn input_starts_recovery_from_an_output_error() {
        let emu = Arc::new(Mutex::new(Emulator::new(24, 80, 0)));
        let (state_tx, state_rx) = watch::channel(StateSnapshot::initial());
        let (events_tx, _keep) = broadcast::channel(16);
        let (signals_tx, signals_rx) = mpsc::channel(16);
        let (_activity_tx, activity_rx) = watch::channel(std::time::Instant::now());

        tokio::spawn(engine_loop(
            EngineParams {
                rules: heuristics::fallback(None),
                trust_blocked_from_hooks: true,
            },
            emu,
            signals_rx,
            activity_rx,
            state_tx,
            events_tx,
        ));

        signals_tx
            .send(StateSignal::Proposal {
                source: "output:error".into(),
                proposed: AgentState::Error,
                detail: Some(serde_json::json!({"kind": "terminal_error"})),
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(state_rx.borrow().state, AgentState::Error);

        // Claude commonly follows the visible expiry message with an idle
        // Stop hook. The login-required error must remain visible.
        signals_tx
            .send(StateSignal::Proposal {
                source: "hook:claude:Stop".into(),
                proposed: AgentState::Idle,
                detail: None,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(state_rx.borrow().state, AgentState::Error);

        signals_tx
            .send(StateSignal::Input { user: true })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(state_rx.borrow().state, AgentState::Working);
        assert_eq!(state_rx.borrow().source, "input:error-recovery");

        // Once recovery has started, normal hook state can take ownership.
        signals_tx
            .send(StateSignal::Proposal {
                source: "hook:claude:Stop".into(),
                proposed: AgentState::Idle,
                detail: None,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert_eq!(state_rx.borrow().state, AgentState::Idle);
    }

    #[tokio::test]
    async fn heuristic_blocked_then_idle() {
        let emu = Arc::new(Mutex::new(Emulator::new(24, 80, 0)));
        let (state_tx, state_rx) = watch::channel(StateSnapshot::initial());
        let (events_tx, _keep) = broadcast::channel(16);
        let (signals_tx, signals_rx) = mpsc::channel(16);
        let (activity_tx, activity_rx) = watch::channel(std::time::Instant::now());

        let mut rules = heuristics::fallback(None);
        rules.debounce_ms = 50;
        tokio::spawn(engine_loop(
            EngineParams {
                rules,
                trust_blocked_from_hooks: false,
            },
            Arc::clone(&emu),
            signals_rx,
            activity_rx,
            state_tx,
            events_tx,
        ));

        // Blocked dialog appears at the bottom of the screen.
        emu.lock()
            .unwrap()
            .feed(b"\x1b[2J\x1b[20;1HDo you want to proceed?\r\n\xe2\x9d\xaf 1. Yes");
        activity_tx.send(std::time::Instant::now()).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            state_rx.borrow().state,
            AgentState::Blocked,
            "blocked dialog detected"
        );

        // Idle prompt replaces it.
        emu.lock()
            .unwrap()
            .feed(b"\x1b[2J\x1b[20;1H > \r\n? for shortcuts");
        activity_tx.send(std::time::Instant::now()).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            state_rx.borrow().state,
            AgentState::Idle,
            "idle prompt detected"
        );

        // Authoritative working beats heuristics.
        signals_tx
            .send(StateSignal::Proposal {
                source: "hook:test:UserPromptSubmit".into(),
                proposed: AgentState::Working,
                detail: None,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(state_rx.borrow().state, AgentState::Working);

        // Subagent tracking overlays working.
        signals_tx
            .send(StateSignal::SubagentDelta {
                source: "hook:test:Task".into(),
                delta: 1,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(state_rx.borrow().state, AgentState::WaitingSubagents);
        signals_tx
            .send(StateSignal::SubagentDelta {
                source: "hook:test:SubagentStop".into(),
                delta: -1,
            })
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(state_rx.borrow().state, AgentState::Working);
    }

    #[tokio::test]
    async fn top_aligned_prompt_above_blank_rows_is_scanned() {
        // A fresh 24-row headless session: the harness draws its banner and
        // prompt in the top rows and never touches the bottom half. The scan
        // window must follow the content, not the grid bottom.
        let emu = Arc::new(Mutex::new(Emulator::new(24, 80, 0)));
        let (state_tx, state_rx) = watch::channel(StateSnapshot::initial());
        let (events_tx, _keep) = broadcast::channel(16);
        let (_signals_tx, signals_rx) = mpsc::channel(16);
        let (activity_tx, activity_rx) = watch::channel(std::time::Instant::now());
        let mut rules = heuristics::fallback(None);
        rules.debounce_ms = 50;
        tokio::spawn(engine_loop(
            EngineParams {
                rules,
                trust_blocked_from_hooks: true,
            },
            Arc::clone(&emu),
            signals_rx,
            activity_rx,
            state_tx,
            events_tx,
        ));

        emu.lock()
            .unwrap()
            .feed(b"\x1b[2J\x1b[1;1HBanner v1.0\r\n\r\n > \r\n");
        activity_tx.send(std::time::Instant::now()).unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(
            state_rx.borrow().state,
            AgentState::Idle,
            "prompt at the top of an otherwise blank screen must be seen"
        );
    }

    #[tokio::test]
    async fn quiescent_idle_prompt_recovers_a_lost_stop_hook() {
        let emu = Arc::new(Mutex::new(Emulator::new(24, 80, 0)));
        let (state_tx, state_rx) = watch::channel(StateSnapshot::initial());
        let (events_tx, _keep) = broadcast::channel(16);
        let (signals_tx, signals_rx) = mpsc::channel(16);
        let (activity_tx, activity_rx) = watch::channel(std::time::Instant::now());
        let mut rules = heuristics::fallback(None);
        rules.debounce_ms = 50;
        rules.idle_after_ms = 1000;
        tokio::spawn(engine_loop(
            EngineParams {
                rules,
                trust_blocked_from_hooks: true,
            },
            Arc::clone(&emu),
            signals_rx,
            activity_rx,
            state_tx,
            events_tx,
        ));

        signals_tx
            .send(StateSignal::Proposal {
                source: "hook:claude:UserPromptSubmit".into(),
                proposed: AgentState::Working,
                detail: None,
            })
            .await
            .unwrap();
        emu.lock()
            .unwrap()
            .feed(b"\x1b[2J\x1b[20;1H > \r\n bypass permissions on");
        activity_tx.send(std::time::Instant::now()).unwrap();

        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(state_rx.borrow().state, AgentState::Idle);
        assert_eq!(state_rx.borrow().source, "heuristic:quiescence");
    }
}
