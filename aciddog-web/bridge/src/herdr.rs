//! Thin client for herdr's newline-delimited-JSON unix-socket API.
//!
//! Two access patterns, each on its own short-lived connection so a bad request
//! (herdr resets the whole connection on an invalid method/param) can never take
//! down an unrelated caller:
//!
//!   * [`rpc`] — one request, one response.
//!   * [`open_event_stream`] — subscribe once, then read pushed events forever.
//!     On subscribe herdr replays the current world as `*_created`/`*_focused`
//!     events, so a fresh stream is also a state bootstrap.

use std::path::Path;
use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::OwnedReadHalf;
use tokio::net::UnixStream;

/// Lifecycle event variants that accept a type-only subscription filter
/// (verified against herdr 0.7 / protocol 14). Agent-status changes need a
/// per-pane `pane_id`, so they are added dynamically from the live pane list.
pub const LIFECYCLE_EVENTS: &[&str] = &[
    "workspace.created",
    "workspace.updated",
    "workspace.renamed",
    "workspace.closed",
    "workspace.focused",
    "worktree.created",
    "worktree.opened",
    "worktree.removed",
    "tab.created",
    "tab.closed",
    "tab.focused",
    "tab.renamed",
    "pane.created",
    "pane.closed",
    "pane.focused",
    "pane.moved",
    "pane.exited",
    "pane.agent_detected",
];

#[derive(Debug)]
pub enum HerdrError {
    /// Could not reach the socket at all.
    Unavailable(String),
    /// herdr answered with an `error` frame.
    Herdr { code: String, message: String },
    /// Malformed / timed-out exchange.
    Protocol(String),
}

impl std::fmt::Display for HerdrError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HerdrError::Unavailable(m) => write!(f, "herdr unavailable: {m}"),
            HerdrError::Herdr { code, message } => write!(f, "herdr error {code}: {message}"),
            HerdrError::Protocol(m) => write!(f, "protocol error: {m}"),
        }
    }
}

/// Issue a single request and return the `result` object.
pub async fn rpc(sock: &Path, method: &str, params: Value) -> Result<Value, HerdrError> {
    let fut = async {
        let stream = UnixStream::connect(sock)
            .await
            .map_err(|e| HerdrError::Unavailable(e.to_string()))?;
        let (read_half, mut write_half) = stream.into_split();

        let line = serde_json::to_string(&json!({
            "id": "1",
            "method": method,
            "params": params,
        }))
        .map_err(|e| HerdrError::Protocol(e.to_string()))?;
        write_half
            .write_all(line.as_bytes())
            .await
            .map_err(|e| HerdrError::Unavailable(e.to_string()))?;
        write_half
            .write_all(b"\n")
            .await
            .map_err(|e| HerdrError::Unavailable(e.to_string()))?;

        let mut lines = BufReader::new(read_half).lines();
        loop {
            match lines.next_line().await {
                Ok(Some(l)) if l.trim().is_empty() => continue,
                Ok(Some(l)) => return parse_response(&l),
                Ok(None) => {
                    return Err(HerdrError::Protocol("connection closed with no response".into()))
                }
                Err(e) => return Err(HerdrError::Unavailable(e.to_string())),
            }
        }
    };

    match tokio::time::timeout(Duration::from_secs(10), fut).await {
        Ok(r) => r,
        Err(_) => Err(HerdrError::Protocol("request timed out".into())),
    }
}

fn parse_response(line: &str) -> Result<Value, HerdrError> {
    let v: Value =
        serde_json::from_str(line).map_err(|e| HerdrError::Protocol(e.to_string()))?;
    if let Some(err) = v.get("error") {
        let code = err
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("error")
            .to_string();
        let message = err
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        return Err(HerdrError::Herdr { code, message });
    }
    Ok(v.get("result").cloned().unwrap_or(v))
}

/// True if a `ping` succeeds right now.
pub async fn is_up(sock: &Path) -> bool {
    rpc(sock, "ping", json!({})).await.is_ok()
}

/// Connect, subscribe to lifecycle events plus per-pane agent-status changes,
/// and return the reader half streaming NDJSON event lines. The caller pumps
/// lines to the browser as SSE.
///
/// Note: herdr resets the connection on a *second* `events.subscribe` (verified
/// against 0.7), so subscriptions can't be extended in place — callers reopen
/// the stream when the pane set changes.
pub async fn open_event_stream(
    sock: &Path,
    pane_ids: &[String],
) -> Result<tokio::io::Lines<BufReader<OwnedReadHalf>>, HerdrError> {
    match tokio::time::timeout(Duration::from_secs(10), open_stream_inner(sock, pane_ids)).await {
        Ok(r) => r,
        Err(_) => Err(HerdrError::Protocol("event subscribe timed out".into())),
    }
}

async fn open_stream_inner(
    sock: &Path,
    pane_ids: &[String],
) -> Result<tokio::io::Lines<BufReader<OwnedReadHalf>>, HerdrError> {
    let stream = UnixStream::connect(sock)
        .await
        .map_err(|e| HerdrError::Unavailable(e.to_string()))?;
    let (read_half, mut write_half) = stream.into_split();

    let mut subs: Vec<Value> = LIFECYCLE_EVENTS
        .iter()
        .map(|t| json!({ "type": t }))
        .collect();
    for id in pane_ids {
        subs.push(json!({ "type": "pane.agent_status_changed", "pane_id": id }));
    }

    let line = serde_json::to_string(&json!({
        "id": "sub",
        "method": "events.subscribe",
        "params": { "subscriptions": subs },
    }))
    .map_err(|e| HerdrError::Protocol(e.to_string()))?;
    write_half
        .write_all(line.as_bytes())
        .await
        .map_err(|e| HerdrError::Unavailable(e.to_string()))?;
    write_half
        .write_all(b"\n")
        .await
        .map_err(|e| HerdrError::Unavailable(e.to_string()))?;
    // Drop the write half without shutting down the write direction, so herdr
    // keeps the subscription open while we only read from it.
    write_half.forget();

    Ok(BufReader::new(read_half).lines())
}

/// Best-effort list of every current pane id, used to seed agent-status
/// subscriptions. Failure just means we start with no per-pane subscriptions.
pub async fn all_pane_ids(sock: &Path) -> Vec<String> {
    match rpc(sock, "pane.list", json!({})).await {
        Ok(result) => result
            .get("panes")
            .and_then(Value::as_array)
            .map(|panes| {
                panes
                    .iter()
                    .filter_map(|p| p.get("pane_id").and_then(Value::as_str))
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    }
}
