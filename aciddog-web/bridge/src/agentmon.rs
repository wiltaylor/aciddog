//! Follows an agent pane's aciddog-run status socket and mirrors its state
//! into the session model (badge in the UI, `agent_state` bus events).
//!
//! aciddog-run exposes newline-delimited JSON-RPC 2.0 on a per-session unix
//! socket keyed by the runner's pid — which is exactly the PTY child the
//! bridge spawned. The socket binds a beat after the process starts (harness
//! adapters may materialize assets first), so we poll-connect with backoff
//! rather than watching the registry file (which is written *before* the
//! socket binds and therefore proves nothing).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::watch;

use crate::sessions::Sessions;

/// Where aciddog-run puts its per-session socket. Mirrors
/// `aciddog-run/src/dirs.rs`: `$ACIDDOG_RUN_RUNTIME_DIR`, else
/// `$XDG_RUNTIME_DIR/aciddog-run`, else `/tmp/aciddog-run-<uid>`. The runner
/// is our PTY child and inherits the bridge's env, so both sides resolve the
/// same directory.
pub fn socket_path(pid: u32) -> PathBuf {
    runtime_dir().join(format!("{pid}.sock"))
}

fn runtime_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("ACIDDOG_RUN_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(dir);
    }
    match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        Some(dir) => PathBuf::from(dir).join("aciddog-run"),
        None => PathBuf::from(format!("/tmp/aciddog-run-{}", unsafe { libc::getuid() })),
    }
}

/// Total connect budget on first attach — harness adapters can take a while
/// to bring the socket up.
const CONNECT_BUDGET: Duration = Duration::from_secs(20);
/// Budget when re-connecting after a mid-session read error.
const RECONNECT_BUDGET: Duration = Duration::from_secs(5);

/// Follow one agent pane until its runner exits. Termination is tied to the
/// PTY's exit watch — no join-handle bookkeeping anywhere: pane close kills
/// the child, the waiter thread flips `exited`, and this task returns.
pub async fn monitor(
    pane_id: String,
    child_pid: u32,
    sessions: Arc<Sessions>,
    mut exited: watch::Receiver<bool>,
) {
    let path = socket_path(child_pid);
    let mut budget = CONNECT_BUDGET;
    loop {
        let Some(stream) = connect_with_backoff(&path, budget, &mut exited).await else {
            return; // child exited (normal pane-exit path handles the UI)
        };
        match follow(stream, &pane_id, &sessions, &mut exited).await {
            FollowEnd::SessionExited | FollowEnd::PaneExited => return,
            // Transient socket error while the runner is still alive:
            // reconnect with a shorter budget.
            FollowEnd::Disconnected => budget = RECONNECT_BUDGET,
        }
    }
}

async fn connect_with_backoff(
    path: &PathBuf,
    budget: Duration,
    exited: &mut watch::Receiver<bool>,
) -> Option<UnixStream> {
    let deadline = tokio::time::Instant::now() + budget;
    let mut delay = Duration::from_millis(100);
    loop {
        if *exited.borrow() {
            return None;
        }
        match UnixStream::connect(path).await {
            Ok(s) => return Some(s),
            Err(_) => {
                if tokio::time::Instant::now() + delay > deadline {
                    tracing::warn!(path = %path.display(), "agent socket never became connectable");
                    return None;
                }
                tokio::select! {
                    _ = tokio::time::sleep(delay) => {}
                    _ = exited.changed() => {}
                }
                delay = (delay * 2).min(Duration::from_secs(1));
            }
        }
    }
}

enum FollowEnd {
    SessionExited,
    PaneExited,
    Disconnected,
}

/// Subscribe and stream state changes until the runner reports exit, the PTY
/// dies, or the socket drops.
async fn follow(
    mut stream: UnixStream,
    pane_id: &str,
    sessions: &Sessions,
    exited: &mut watch::Receiver<bool>,
) -> FollowEnd {
    // state.get gives the current state (subscribe only streams *changes*);
    // state.subscribe keeps the connection fed; session.info carries the
    // session's model/subscription for the pane-header badges.
    let handshake = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"state.get\"}\n\
                     {\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"state.subscribe\"}\n\
                     {\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"session.info\"}\n";
    if stream.write_all(handshake.as_bytes()).await.is_err() {
        return FollowEnd::Disconnected;
    }

    let mut lines = BufReader::new(stream).lines();
    loop {
        let line = tokio::select! {
            line = lines.next_line() => line,
            _ = exited.changed() => {
                if *exited.borrow() {
                    return FollowEnd::PaneExited;
                }
                continue;
            }
        };
        match line {
            Ok(Some(line)) => {
                let Ok(msg) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                match message_state(&msg) {
                    Msg::State(state) => sessions.set_agent_state(pane_id, &state),
                    Msg::Meta {
                        model,
                        subscription,
                    } => sessions.set_agent_meta(pane_id, model, subscription),
                    Msg::Exited => return FollowEnd::SessionExited,
                    Msg::Other => {}
                }
            }
            Ok(None) | Err(_) => {
                return if *exited.borrow() {
                    FollowEnd::PaneExited
                } else {
                    FollowEnd::Disconnected
                };
            }
        }
    }
}

enum Msg {
    State(String),
    Meta {
        model: Option<String>,
        subscription: Option<String>,
    },
    Exited,
    Other,
}

/// Classify a socket message: the `state.get` response
/// (`{"id":1,"result":{"state":…}}`), a `state.changed` notification
/// (`{"method":"state.changed","params":{"state":…}}`), or the
/// `session.info` response (id 3 — it also carries a `state` field, so it
/// must be matched by id before the generic result-state fallback).
fn message_state(msg: &serde_json::Value) -> Msg {
    match msg.get("method").and_then(|m| m.as_str()) {
        Some("state.changed") => msg
            .pointer("/params/state")
            .and_then(|s| s.as_str())
            .map(|s| Msg::State(s.to_string()))
            .unwrap_or(Msg::Other),
        Some("session.exited") => Msg::Exited,
        Some(_) => Msg::Other,
        None if msg.get("id").and_then(|i| i.as_u64()) == Some(3) => {
            let field = |key: &str| {
                msg.pointer(&format!("/result/{key}"))
                    .and_then(|v| v.as_str())
                    .map(str::to_string)
            };
            Msg::Meta {
                model: field("model"),
                subscription: field("subscription"),
            }
        }
        None => msg
            .pointer("/result/state")
            .and_then(|s| s.as_str())
            .map(|s| Msg::State(s.to_string()))
            .unwrap_or(Msg::Other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_server::EventBus;
    use tokio::io::AsyncWriteExt;
    use tokio::net::UnixListener;

    fn sessions_with_agent_pane() -> (Arc<Sessions>, String) {
        let (sessions, _rx) = Sessions::new(
            "/bin/sh".into(),
            4096,
            PathBuf::from("/"),
            PathBuf::from("/"),
            "aciddog-run".into(),
            "aciddog-subman".into(),
            EventBus::new(),
        );
        sessions.create_workspace(None, None).unwrap();
        let snap = sessions.snapshot();
        let pane_id = snap.panes[0].id.clone();
        sessions.mark_agent_for_test(&pane_id);
        (sessions, pane_id)
    }

    #[test]
    fn socket_path_honours_env_overrides() {
        // Serialized within this test (no parallel env users in this file).
        unsafe { std::env::set_var("ACIDDOG_RUN_RUNTIME_DIR", "/tmp/agentmon-test") };
        assert_eq!(socket_path(42), PathBuf::from("/tmp/agentmon-test/42.sock"));
        unsafe { std::env::remove_var("ACIDDOG_RUN_RUNTIME_DIR") };
    }

    #[tokio::test]
    async fn monitor_follows_state_until_session_exit() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sock");
        let (sessions, pane_id) = sessions_with_agent_pane();
        let (_tx, exited) = watch::channel(false);

        let listener = UnixListener::bind(&path).unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            // Read the handshake lines, then answer + notify + exit.
            let mut buf = [0u8; 1024];
            use tokio::io::AsyncReadExt;
            let _ = stream.read(&mut buf).await.unwrap();
            stream
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"state\":\"working\",\"since\":\"x\",\"source\":\"boot\"}}\n\
                      {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"subscribed\":true}}\n\
                      {\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"harness\":\"claude\",\"state\":\"working\",\"model\":\"fable\",\"subscription\":\"work\",\"attachments\":0}}\n\
                      {\"jsonrpc\":\"2.0\",\"method\":\"state.changed\",\"params\":{\"state\":\"idle\",\"prev\":\"working\",\"source\":\"screen\",\"ts\":\"x\"}}\n\
                      {\"jsonrpc\":\"2.0\",\"method\":\"session.exited\",\"params\":{\"exit_code\":0}}\n",
                )
                .await
                .unwrap();
        });

        // Drive `follow` directly against the socket (monitor() would derive
        // the path from a pid; the protocol handling is what matters here).
        let stream = UnixStream::connect(&path).await.unwrap();
        let mut exited = exited;
        let end = follow(stream, &pane_id, &sessions, &mut exited).await;
        assert!(matches!(end, FollowEnd::SessionExited));
        server.await.unwrap();

        let snap = sessions.snapshot();
        let pane = snap.panes.iter().find(|p| p.id == pane_id).unwrap();
        assert_eq!(pane.agent_state.as_deref(), Some("idle"));
        // session.info's model/subscription land on the pane (badges).
        assert_eq!(pane.agent_model.as_deref(), Some("fable"));
        assert_eq!(pane.agent_subscription.as_deref(), Some("work"));
    }

    #[tokio::test]
    async fn connect_gives_up_when_pane_exits_first() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("never-bound.sock");
        let (tx, mut exited) = watch::channel(false);
        tx.send(true).unwrap();
        let got = connect_with_backoff(&path, Duration::from_secs(5), &mut exited).await;
        assert!(got.is_none());
    }

    #[tokio::test]
    async fn connect_survives_a_late_bind() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("late.sock");
        let (_tx, mut exited) = watch::channel(false);
        let bind_path = path.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            // Keep the listener alive until the test ends.
            let listener = UnixListener::bind(&bind_path).unwrap();
            let _ = listener.accept().await;
        });
        let got = connect_with_backoff(&path, Duration::from_secs(5), &mut exited).await;
        assert!(got.is_some());
    }
}
