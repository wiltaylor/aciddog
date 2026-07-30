//! One NDJSON JSON-RPC 2.0 client for the unix-socket siblings the bridge
//! talks to (#15).
//!
//! The bridge grew three hand-rolled copies of this — `taskman::call`,
//! `memory::admin_call` and `remote_control::raw_call` — and they disagreed on
//! nearly everything that matters when a daemon misbehaves: whether there is a
//! connect timeout, whether there is a call timeout, whether the response id is
//! matched, whether an interleaved notification is skipped, whether the
//! `"jsonrpc"` field is sent at all, and whether a failure is typed or collapses
//! into a generic 500. The task daemon's was the only one that got all of it
//! right, so it is the one that became shared; #29 moved the other two callers
//! onto this module and deleted theirs. All three siblings now speak the same
//! framing, on the same budgets, with the same four failure modes.
//!
//! **Failure modes are four, and they are not interchangeable.** Which one it
//! is decides the HTTP status the UI sees (`error.rs`): the daemon is not there
//! (503 — normal, the daemon may simply not be installed), it did not answer in
//! time (504), it answered with something that is not the protocol (502), or it
//! answered properly and *refused the call* (400 — the caller's fault, and the
//! rpc code says why). Collapsing them, which memory and remote control both
//! did before #29, turns "the daemon is off" into "the bridge is broken".
//!
//! All three siblings now carry that distinction the whole way to the status:
//! `taskman` through `From<TaskdError>`, `remote_control` through its own
//! `api_error`, and `memory` through `memory::api_error` — the last of which
//! also has to sort *refusals* on message text, because that daemon issues one
//! rpc code for all of them (its own header says why, and what would end it).
//!
//! **Framing.** One request per connection, newline-delimited JSON both ways.
//! A fresh connection per call is deliberate: a unix connect is microseconds,
//! and it keeps the request path free of shared mutable connection state (no
//! pooling, no reconnect logic, no half-written request to recover from).
//! Concurrent callers therefore never contend, which is why the request id can
//! be the constant `REQUEST_ID` and id matching only has to reject the
//! daemon's *notifications* rather than another caller's reply.

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

/// How a call to a sibling daemon failed. Four variants because four different
/// things went wrong and each wants a different answer — see the module header
/// and the `From<TaskdError>` impl in `error.rs`, which is the mapping these
/// exist to feed.
///
/// Variant names are the task daemon's originals: `taskman::TaskdError` is an
/// alias of this type, so `error.rs` maps it unchanged (#15 is a lift, not a
/// behaviour change).
#[derive(Debug)]
pub enum RpcError {
    /// The daemon is not there — the socket is missing, refused, or the
    /// connect budget expired. Not an error condition of the *call*: a
    /// sibling daemon may legitimately not be running.
    Unavailable,
    /// Connected, but no complete response inside the call budget.
    Timeout,
    /// Spoke, but not the protocol: an i/o failure mid-exchange, or the
    /// connection closed before a matching response arrived.
    Protocol(String),
    /// The daemon answered properly and refused the call (validation,
    /// transition rules, unknown method …). The code is the daemon's.
    Rpc { code: i64, message: String },
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            // No daemon is named: one module serves three of them, and the
            // caller knows which one it dialled. `error.rs` supplies the
            // user-facing wording per daemon; this is for logs and `anyhow`
            // call sites that only ever `{e:#}` it.
            Self::Unavailable => write!(f, "daemon is not listening on its socket"),
            Self::Timeout => write!(f, "daemon did not respond in time"),
            Self::Protocol(m) => write!(f, "daemon spoke badly: {m}"),
            Self::Rpc { code, message } => write!(f, "{message} (rpc {code})"),
        }
    }
}

// So an `RpcError` can travel *inside* an `anyhow::Error` and be recovered by
// `downcast_ref`. #29 converted the clients bottom-up and this is what let it
// stop halfway; `memory`'s wrappers have since dropped the `anyhow` face
// entirely (an `RpcError` that reached a route as prose could only ever be a
// 500), leaving `remote_control`'s grant helpers as the last callers that lean
// on it, because theirs still hand `anyhow` upwards.
impl std::error::Error for RpcError {}

/// Connect budget. Short on purpose: a unix connect either happens at once or
/// the daemon is not there, and every ordinary request path pays this before
/// it can report `Unavailable`.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
/// Whole-exchange budget, measured after connect. Nothing these daemons do on
/// an ordinary request/response method is long-running — the one method that
/// is (`endpoint.install_ssh`, which runs a whole ssh session on another host)
/// raises its own with [`Rpc::with_call_timeout`].
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// The id every request carries. Constant is safe because a connection serves
/// exactly one call — see the framing note in the module header.
const REQUEST_ID: u64 = 1;

/// A daemon endpoint: the socket to dial, and the credential (if any) to
/// present.
///
/// Auth is on the *client*, not on `call`, because it is a property of the
/// endpoint rather than of the request: the memory and remote-control daemons
/// want a token on every call, the task daemon accepts none. Threading it here
/// is what keeps #29 from having to reshape this interface — a token added to
/// `call`'s signature later would touch all ~30 task-daemon call sites for a
/// parameter they always pass `None` to.
pub struct Rpc<'a> {
    socket: &'a Path,
    auth: Option<&'a str>,
    connect_timeout: Duration,
    call_timeout: Duration,
}

impl<'a> Rpc<'a> {
    /// An unauthenticated endpoint (the task daemon).
    pub fn at(socket: &'a Path) -> Self {
        Self {
            socket,
            auth: None,
            connect_timeout: CONNECT_TIMEOUT,
            call_timeout: CALL_TIMEOUT,
        }
    }

    /// Present `token` as the request's `auth` field — the shape both
    /// token-taking daemons already expect (a sibling of `params`, not a
    /// member of it). Used by `memory` and `remote_control` since #29; it was
    /// built ahead of them because it is the one extension that cannot be
    /// added later without reshaping every call site (see the type's own
    /// note).
    pub fn with_auth(mut self, token: &'a str) -> Self {
        self.auth = Some(token);
        self
    }

    /// Raise the call budget for a method that is genuinely long-running.
    ///
    /// Additive, and deliberately so: the default is right for every ordinary
    /// request/response method and reshaping no call site was the condition
    /// for adding this at all (#29). Exactly one method needs it today —
    /// `remote_control`'s `endpoint.install_ssh`, which does not compute an
    /// answer but *drives an ssh session on another machine*: connect (the
    /// daemon allows 15s for that alone), download the endpoint binary from
    /// this bridge, install a systemd unit, pair. Ten seconds is not a budget
    /// for that; timing it out would abandon a half-finished install on the
    /// far host while the daemon carried on regardless.
    ///
    /// The connect budget is *not* raised with it. A slow far-side install
    /// says nothing about whether the local daemon is listening, and the two
    /// report differently on purpose.
    pub fn with_call_timeout(mut self, budget: Duration) -> Self {
        self.call_timeout = budget;
        self
    }

    /// Shrink the budgets so a timeout test finishes in milliseconds instead
    /// of the ten seconds the real one takes. Test-only: the timeout path is
    /// otherwise unobservable, and an untested `Timeout` is exactly the
    /// variant that quietly stops being reachable.
    #[cfg(test)]
    fn with_timeouts(mut self, connect: Duration, call: Duration) -> Self {
        self.connect_timeout = connect;
        self.call_timeout = call;
        self
    }

    /// One request/response exchange over a fresh connection.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, RpcError> {
        // Both arms are `Unavailable`: an expired connect budget and a refused
        // connect are the same fact to a caller — nothing is listening.
        let stream = tokio::time::timeout(self.connect_timeout, UnixStream::connect(self.socket))
            .await
            .map_err(|_| RpcError::Unavailable)?
            .map_err(|_| RpcError::Unavailable)?;
        // The budget starts after connect so a slow method cannot be charged
        // for a slow connect, and vice versa — they report differently.
        tokio::time::timeout(self.call_timeout, self.exchange(stream, method, params))
            .await
            .map_err(|_| RpcError::Timeout)?
    }

    async fn exchange(
        &self,
        stream: UnixStream,
        method: &str,
        params: Value,
    ) -> Result<Value, RpcError> {
        let (read_half, mut write_half) = stream.into_split();
        let request = request_line(REQUEST_ID, method, params, self.auth);
        write_half
            .write_all(request.as_bytes())
            .await
            .map_err(|e| RpcError::Protocol(e.to_string()))?;
        let mut lines = BufReader::new(read_half).lines();
        loop {
            let line = lines
                .next_line()
                .await
                .map_err(|e| RpcError::Protocol(e.to_string()))?
                // EOF with no reply. Protocol, not Unavailable: the daemon
                // was there and accepted the connection.
                .ok_or_else(|| RpcError::Protocol("daemon closed the connection".into()))?;
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                // A line that is not JSON is not ours to interpret; keep
                // reading rather than failing the call on a stray log line.
                continue;
            };
            // Anything not carrying our id is a notification (these daemons
            // multiplex their event stream onto the same connection) — skip it
            // and keep waiting for the response.
            if value.get("id").and_then(Value::as_u64) != Some(REQUEST_ID) {
                continue;
            }
            // `"error": null` is a *successful* response in the wild; only a
            // populated error object is a refusal.
            if let Some(err) = value.get("error").filter(|e| !e.is_null()) {
                return Err(RpcError::Rpc {
                    code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                    message: err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error")
                        .to_string(),
                });
            }
            // A method whose result is genuinely empty answers `null`, which
            // is not an error — the caller decides what it wanted.
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }
}

/// One framed request, newline included.
///
/// Public because the task daemon's long-lived subscriber writes its
/// `subscribe` request by hand (it then reads an unbounded event stream, so it
/// is not a `call`) and must not drift from this framing — a hand-written line
/// is precisely how remote control ended up omitting `"jsonrpc"` altogether.
pub fn request_line(id: u64, method: &str, params: Value, auth: Option<&str>) -> String {
    let mut request = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
    if let Some(token) = auth {
        // Top-level sibling of `params`: the shape memory and remote control
        // already send, so #29 changes no daemon.
        request["auth"] = json!(token);
    }
    format!("{request}\n")
}

/// The in-test daemon, shared by every module that dials one.
///
/// It lives here rather than in each caller's `mod tests` because all three
/// siblings now speak the *same* protocol, so a second copy would be a second
/// opinion about what that protocol is — which is exactly the divergence #15
/// and #29 exist to end. `memory` and `remote_control` got their first RPC
/// tests against it (#29).
#[cfg(test)]
pub mod testing {
    use super::*;
    use serde_json::json;
    use tokio::net::UnixListener;

    /// For each request line, run `reply` and write back whatever it returns
    /// (zero lines is a daemon that says nothing; several is a daemon
    /// interleaving notifications with the response). The real seam — no fake
    /// framework, and the protocol under test is exercised over a real unix
    /// socket, byte for byte.
    pub fn serve<F>(sock: &Path, reply: F)
    where
        F: Fn(Value) -> Vec<String> + Send + Sync + 'static,
    {
        let listener = UnixListener::bind(sock).unwrap();
        let reply = std::sync::Arc::new(reply);
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let reply = reply.clone();
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: Value = serde_json::from_str(&line).unwrap();
                        for out in reply(request) {
                            let _ = w.write_all(format!("{out}\n").as_bytes()).await;
                        }
                    }
                });
            }
        });
    }

    /// A daemon that hands the request straight back as its result, so a test
    /// can assert on the bytes that actually went over the wire — including
    /// the ones a caller is not supposed to send.
    pub fn serve_echo(sock: &Path) {
        serve(sock, |request| {
            vec![json!({"jsonrpc": "2.0", "id": request["id"], "result": request}).to_string()]
        });
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{serve, serve_echo};
    use super::*;
    use serde_json::json;
    use std::path::PathBuf;
    use tokio::net::UnixListener;

    fn sock(dir: &tempfile::TempDir, name: &str) -> PathBuf {
        dir.path().join(name)
    }

    #[tokio::test]
    async fn a_call_round_trips_its_result() {
        let dir = tempfile::tempdir().unwrap();
        let path = sock(&dir, "d.sock");
        serve(&path, |request| {
            vec![json!({"jsonrpc": "2.0", "id": request["id"],
                        "result": {"columns": []}})
            .to_string()]
        });
        let result = Rpc::at(&path).call("board.get", json!({})).await.unwrap();
        assert_eq!(result["columns"], json!([]));
    }

    /// The framing every caller inherits: 2.0, our id, the method, the params
    /// — and *no* `auth` key unless one was asked for, because the task daemon
    /// takes none and must not start receiving one.
    #[tokio::test]
    async fn a_request_carries_the_protocol_version_and_no_auth_by_default() {
        let dir = tempfile::tempdir().unwrap();
        let path = sock(&dir, "d.sock");
        serve_echo(&path);
        let seen = Rpc::at(&path)
            .call("task.move", json!({"id": "t-1"}))
            .await
            .unwrap();
        assert_eq!(seen["jsonrpc"], "2.0");
        assert_eq!(seen["id"], REQUEST_ID);
        assert_eq!(seen["method"], "task.move");
        assert_eq!(seen["params"], json!({"id": "t-1"}));
        assert!(
            seen.get("auth").is_none(),
            "an unauthenticated endpoint sent a credential: {seen}"
        );
    }

    /// The extension #29 needs: a token rides as a top-level `auth` sibling of
    /// `params`, which is what the memory and remote-control daemons read.
    #[tokio::test]
    async fn an_authenticated_endpoint_presents_its_token() {
        let dir = tempfile::tempdir().unwrap();
        let path = sock(&dir, "d.sock");
        serve_echo(&path);
        let seen = Rpc::at(&path)
            .with_auth("s3cret")
            .call("vault.list", json!({}))
            .await
            .unwrap();
        assert_eq!(seen["auth"], "s3cret");
        assert_eq!(seen["params"], json!({}));
        assert_eq!(seen["jsonrpc"], "2.0");
    }

    /// A refusal is the daemon working correctly, so it keeps its code — that
    /// is what makes it a 400 with a reason instead of a 500.
    #[tokio::test]
    async fn a_refusal_keeps_the_daemons_code_and_message() {
        let dir = tempfile::tempdir().unwrap();
        let path = sock(&dir, "d.sock");
        serve(&path, |request| {
            vec![json!({"jsonrpc": "2.0", "id": request["id"],
                        "error": {"code": -32020, "message": "transition not allowed"}})
            .to_string()]
        });
        match Rpc::at(&path).call("task.move", json!({})).await {
            Err(RpcError::Rpc { code, message }) => {
                assert_eq!(code, -32020);
                assert!(message.contains("transition"));
            }
            other => panic!("expected an rpc refusal, got {other:?}"),
        }
    }

    /// The distinction the three old clients lost: nothing listening is not a
    /// server error, it is a daemon that is not running.
    #[tokio::test]
    async fn a_socket_nobody_listens_on_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        match Rpc::at(&sock(&dir, "gone.sock")).call("x", json!({})).await {
            Err(RpcError::Unavailable) => {}
            other => panic!("expected unavailable, got {other:?}"),
        }
    }

    /// These daemons push their event stream down the same socket, so a reply
    /// is whatever carries our id — not whatever arrives first.
    #[tokio::test]
    async fn notifications_and_foreign_ids_are_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = sock(&dir, "d.sock");
        serve(&path, |request| {
            vec![
                // A notification (no id at all).
                json!({"jsonrpc": "2.0", "method": "event", "params": {"kind": "task.moved"}})
                    .to_string(),
                // Somebody else's reply, id and all.
                json!({"jsonrpc": "2.0", "id": 99, "result": {"wrong": true}}).to_string(),
                // Not JSON — a stray log line must not fail the call.
                "daemon: reloading config".to_string(),
                json!({"jsonrpc": "2.0", "id": request["id"], "result": {"right": true}})
                    .to_string(),
            ]
        });
        let result = Rpc::at(&path).call("board.get", json!({})).await.unwrap();
        assert_eq!(result, json!({"right": true}));
    }

    /// A daemon that accepts the connection and then says nothing is a
    /// different failure from one that is not there: it burns the caller's
    /// request budget, and the answer is 504 rather than 503.
    #[tokio::test]
    async fn a_silent_daemon_times_out_rather_than_hanging() {
        let dir = tempfile::tempdir().unwrap();
        let path = sock(&dir, "d.sock");
        serve(&path, |_| Vec::new());
        let started = std::time::Instant::now();
        match Rpc::at(&path)
            .with_timeouts(Duration::from_millis(200), Duration::from_millis(50))
            .call("board.get", json!({}))
            .await
        {
            Err(RpcError::Timeout) => {}
            other => panic!("expected a timeout, got {other:?}"),
        }
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the call outlived its budget"
        );
    }

    /// A raised budget is the whole reason `endpoint.install_ssh` can go
    /// through this client at all: the daemon takes minutes over it, and on
    /// the default ten seconds the bridge would report a timeout for an
    /// install that was going to succeed. Same server, same silence — only
    /// the budget differs, so the pair pins that the override is honoured
    /// rather than ignored.
    #[tokio::test]
    async fn a_raised_call_budget_outlives_the_default_one() {
        let dir = tempfile::tempdir().unwrap();
        let path = sock(&dir, "d.sock");
        // A daemon that answers, but takes its time about it — the shape of a
        // push-install, not of a hung socket. Hand-rolled rather than
        // `serve`'d because the delay has to be an *async* sleep: a blocking
        // one in the reply closure would stall the test runtime's timer and
        // the client would never notice its own budget expiring.
        let listener = UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let request: Value = serde_json::from_str(&line).unwrap();
                        tokio::time::sleep(Duration::from_millis(120)).await;
                        let reply = json!({"jsonrpc": "2.0", "id": request["id"], "result": {"paired": true}});
                        let _ = w.write_all(format!("{reply}\n").as_bytes()).await;
                    }
                });
            }
        });
        let tight = Rpc::at(&path)
            .with_timeouts(Duration::from_millis(500), Duration::from_millis(20))
            .call("endpoint.install_ssh", json!({}))
            .await;
        assert!(
            matches!(tight, Err(RpcError::Timeout)),
            "expected the default-shaped budget to give up, got {tight:?}"
        );
        let patient = Rpc::at(&path)
            .with_timeouts(Duration::from_millis(500), Duration::from_millis(20))
            .with_call_timeout(Duration::from_secs(5))
            .call("endpoint.install_ssh", json!({}))
            .await
            .unwrap();
        assert_eq!(patient, json!({"paired": true}));
    }

    /// Half a conversation is a protocol fault, not an absent daemon — the
    /// connection was accepted and the request was taken, so "not running"
    /// would be a lie and the 503 it produces would send the reader to
    /// `supervisorctl` instead of the daemon's log.
    #[tokio::test]
    async fn a_daemon_that_hangs_up_mid_call_is_a_protocol_fault() {
        let dir = tempfile::tempdir().unwrap();
        let path = sock(&dir, "d.sock");
        let listener = UnixListener::bind(&path).unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    // Take the request, then hang up without answering — the
                    // client sees EOF on a connection it was mid-exchange on.
                    let mut lines = BufReader::new(stream).lines();
                    let _ = lines.next_line().await;
                });
            }
        });
        match Rpc::at(&path).call("board.get", json!({})).await {
            Err(RpcError::Protocol(message)) => assert!(
                message.contains("closed the connection"),
                "unhelpful protocol detail: {message}"
            ),
            other => panic!("expected a protocol fault, got {other:?}"),
        }
    }

    /// `"error": null` alongside a result is a success on the wire; treating a
    /// present-but-null error as a refusal would fail every such call.
    #[tokio::test]
    async fn a_null_error_field_is_not_a_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let path = sock(&dir, "d.sock");
        serve(&path, |request| {
            vec![json!({"jsonrpc": "2.0", "id": request["id"],
                        "error": null, "result": {"ok": true}})
            .to_string()]
        });
        let result = Rpc::at(&path).call("mail.ack", json!({})).await.unwrap();
        assert_eq!(result, json!({"ok": true}));
        // …and a response with neither is `null`, not an error.
        let path = sock(&dir, "empty.sock");
        serve(&path, |request| {
            vec![json!({"jsonrpc": "2.0", "id": request["id"]}).to_string()]
        });
        assert_eq!(
            Rpc::at(&path).call("mail.ack", json!({})).await.unwrap(),
            Value::Null
        );
    }

    /// The subscriber writes its own request line rather than calling `call`,
    /// so the framing it shares with `call` is pinned here: same version, same
    /// shape, newline-terminated.
    #[test]
    fn the_shared_framing_is_one_newline_terminated_object() {
        let line = request_line(1, "subscribe", json!({}), None);
        assert!(line.ends_with('\n'));
        assert_eq!(line.matches('\n').count(), 1);
        let parsed: Value = serde_json::from_str(line.trim_end()).unwrap();
        assert_eq!(parsed["jsonrpc"], "2.0");
        assert_eq!(parsed["id"], 1);
        assert_eq!(parsed["method"], "subscribe");
        assert_eq!(parsed["params"], json!({}));
        assert!(parsed.get("auth").is_none());
    }
}
