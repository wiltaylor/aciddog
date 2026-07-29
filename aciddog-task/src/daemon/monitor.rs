//! Live-state telemetry: follow each registered agent's aciddog-run socket
//! and mirror its state (idle|working|blocked|…) onto the agent record so the
//! board shows live badges. Lifecycle decisions stay with the taskbridge on
//! the aciddog-run side — this module is telemetry only.

use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use super::Shared;

/// How long a route probe waits for the recorded socket to answer.
const ROUTE_PROBE: Duration = Duration::from_millis(300);

pub fn pid_alive(pid: u32) -> bool {
    let rc = unsafe { libc::kill(pid as i32, 0) };
    rc == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Is a recorded `(run_pid, run_socket)` route still a real session? Both
/// halves must hold — the pid alive *and* its socket answering. Requiring
/// both is what keeps this from wedging a record: a recycled pid whose socket
/// is gone does not count as live, so a genuinely dead session can always be
/// replaced. Used by `agent.register` to decide whether a caller may move an
/// existing agent's route onto itself.
pub async fn route_alive(pid: u32, socket: &str) -> bool {
    if !pid_alive(pid) {
        return false;
    }
    matches!(
        tokio::time::timeout(ROUTE_PROBE, UnixStream::connect(socket)).await,
        Ok(Ok(_))
    )
}

/// Follow an agent's aciddog-run socket and mirror its live state onto the
/// agent record (`agent.changed` events → web badges).
pub async fn monitor_state(shared: Shared, agent_id: String, socket: String) {
    // One monitor per agent; re-registration reuses the running one.
    {
        let mut monitors = shared.monitors.lock().unwrap();
        if !monitors.insert(agent_id.clone()) {
            return;
        }
    }
    let mut socket = socket;
    loop {
        let result = monitor_state_inner(&shared, &agent_id, &socket).await;
        if let Err(e) = result {
            tracing::debug!(agent = %agent_id, error = %e, "state monitor ended");
        }
        // The record may have been re-pointed at a new session while this
        // monitor was following the old socket — the dedupe above means that
        // register spawned no monitor of its own, so offlining here would flip
        // a live agent Offline and leave it unwatched. Follow the new route
        // instead; this monitor still holds the agent's slot.
        let current = shared.read(|s| s.agent(&agent_id).and_then(|a| a.run_socket.clone()));
        match current {
            Some(next) if next != socket => {
                tracing::debug!(agent = %agent_id, %next, "agent re-pointed; following it");
                socket = next;
            }
            _ => break,
        }
    }
    shared.monitors.lock().unwrap().remove(&agent_id);
    // The socket is gone: the runner session ended, so the agent is offline.
    let _ = shared.mutate(|s| s.set_agent_offline(&agent_id));
}

async fn monitor_state_inner(shared: &Shared, agent_id: &str, socket: &str) -> anyhow::Result<()> {
    let mut budget = Duration::from_secs(20);
    loop {
        let Some(stream) = connect_with_backoff(socket, budget).await else {
            anyhow::bail!("socket never became connectable");
        };
        match follow(shared, agent_id, stream).await {
            FollowEnd::SessionExited => return Ok(()),
            FollowEnd::AgentGone => return Ok(()),
            FollowEnd::Disconnected => {
                // Transient error while the runner may still be alive.
                if shared.read(|s| s.agent(agent_id).is_none()) {
                    return Ok(());
                }
                budget = Duration::from_secs(5);
            }
        }
    }
}

async fn connect_with_backoff(path: &str, budget: Duration) -> Option<UnixStream> {
    let deadline = tokio::time::Instant::now() + budget;
    let mut delay = Duration::from_millis(100);
    loop {
        match UnixStream::connect(path).await {
            Ok(s) => return Some(s),
            Err(_) => {
                if tokio::time::Instant::now() + delay > deadline {
                    return None;
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(1));
            }
        }
    }
}

enum FollowEnd {
    SessionExited,
    AgentGone,
    Disconnected,
}

/// Handshake (`state.get` for the current value + `state.subscribe` for the
/// stream) and mirror updates until the runner exits or the socket drops.
async fn follow(shared: &Shared, agent_id: &str, mut stream: UnixStream) -> FollowEnd {
    let handshake = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"state.get\"}\n\
                     {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"state.subscribe\"}\n";
    if stream.write_all(handshake.as_bytes()).await.is_err() {
        return FollowEnd::Disconnected;
    }
    let mut lines = BufReader::new(stream).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(line)) => {
                let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                match message_state(&msg) {
                    Msg::State(state) => {
                        if shared
                            .mutate(|s| s.set_agent_run_state(agent_id, Some(state.clone())))
                            .is_err()
                        {
                            return FollowEnd::AgentGone;
                        }
                    }
                    Msg::Exited => return FollowEnd::SessionExited,
                    Msg::Other => {}
                }
            }
            Ok(None) | Err(_) => return FollowEnd::Disconnected,
        }
    }
}

enum Msg {
    State(String),
    Exited,
    Other,
}

/// Extract the agent state from either the `state.get` response
/// (`{"id":1,"result":{"state":…}}`) or a `state.changed` notification
/// (`{"method":"state.changed","params":{"state":…}}`). Mirrors
/// `bridge/src/agentmon.rs`.
fn message_state(msg: &serde_json::Value) -> Msg {
    match msg.get("method").and_then(|m| m.as_str()) {
        Some("state.changed") => msg
            .pointer("/params/state")
            .and_then(|s| s.as_str())
            .map(|s| Msg::State(s.to_string()))
            .unwrap_or(Msg::Other),
        Some("session.exited") => Msg::Exited,
        Some(_) => Msg::Other,
        None => msg
            .pointer("/result/state")
            .and_then(|s| s.as_str())
            .map(|s| Msg::State(s.to_string()))
            .unwrap_or(Msg::Other),
    }
}

/// Startup sweep after a daemon restart: re-attach monitors to agents whose
/// runner is still alive; flip the rest Offline.
pub async fn recover(shared: &Shared) {
    let agents = shared.read(|s| s.agents().to_vec());
    for agent in agents {
        let alive = agent.run_pid.is_some_and(pid_alive);
        if alive {
            if let Some(socket) = agent.run_socket.clone() {
                tokio::spawn(monitor_state(shared.clone(), agent.id.clone(), socket));
            }
        } else if agent.status == crate::model::AgentStatus::Online {
            let _ = shared.mutate(|s| s.set_agent_offline(&agent.id));
        }
    }
}
