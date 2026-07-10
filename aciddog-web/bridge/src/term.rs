//! Per-pane terminal WebSocket, speaking the Forge widget wire protocol so the
//! `@forge/term` `<Terminal>` component drives it unmodified — but backed by the
//! bridge's *persistent* per-pane PTY (ring-buffer scrollback, gap-free
//! reattach) rather than forge's ephemeral one-PTY-per-socket engine.
//!
//! Handshake: the client sends `{"type":"start",cols,rows}` on open; the server
//! replies `{"type":"ready"}`, then replays the scrollback (prefixed with an
//! ANSI full reset `\x1bc` so a reconnect can't duplicate earlier output — the
//! component does not reset xterm on connect), then streams raw PTY bytes.
//! Text `{"type":"resize",cols,rows}` resizes; on shell exit the server sends
//! `{"type":"exit"}` and closes.
//!
//! Auth is checked manually (browsers can't set headers on WebSockets, and a
//! rejected handshake carries no close code) so a rejected handshake can carry
//! app close codes: 4401 (log in again) and 4404 (pane is gone).

use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, RawQuery, State};
use axum::response::Response;
use bytes::Bytes;
use std::sync::Arc;
use std::time::Duration;

use crate::auth;
use crate::routes::AppState;
use crate::sessions::pty::PtySession;

/// Application close codes (4000-4999 are free for applications).
const CLOSE_UNAUTHORIZED: u16 = 4401;
const CLOSE_NO_PANE: u16 = 4404;
/// Cloudflare drops streams idle ~100s; keep quiet PTYs alive.
const PING_INTERVAL: Duration = Duration::from_secs(30);

#[derive(serde::Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Control {
    /// First frame from `@forge/term`; carries the initial terminal size.
    Start {
        #[serde(default)]
        cols: Option<u16>,
        #[serde(default)]
        rows: Option<u16>,
    },
    Resize {
        cols: u16,
        rows: u16,
    },
}

pub async fn term_ws(
    Path(pane_id): Path<String>,
    RawQuery(query): RawQuery,
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> Response {
    let token = auth::query_param(query.as_deref().unwrap_or(""), "token");
    let authed = match &state.cfg.jwt_secret {
        Some(_) => token.is_some_and(|t| auth::check(&state.cfg, &t)),
        None => true, // open mode
    };
    let pty = state.sessions.pty(&pane_id);

    ws.on_upgrade(move |socket| async move {
        if !authed {
            close(socket, CLOSE_UNAUTHORIZED, "unauthorized").await;
            return;
        }
        let Some(pty) = pty else {
            close(socket, CLOSE_NO_PANE, "no such terminal pane").await;
            return;
        };
        handle(socket, pty).await;
    })
}

async fn close(mut socket: WebSocket, code: u16, reason: &str) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: Utf8Bytes::from(reason),
        })))
        .await;
}

fn text(s: &'static str) -> Message {
    Message::Text(Utf8Bytes::from_static(s))
}

async fn handle(mut socket: WebSocket, pty: Arc<PtySession>) {
    let (snapshot, mut out_rx, client_id) = pty.attach();
    let mut exited = pty.exited();

    // Wait for the opening `start` frame (forge widget contract). A binary or
    // missing first frame means a non-conforming client — just drop.
    match socket.recv().await {
        Some(Ok(Message::Text(t))) => {
            if let Ok(Control::Start { cols, rows }) = serde_json::from_str::<Control>(t.as_str()) {
                if let (Some(cols), Some(rows)) = (cols, rows) {
                    pty.client_resize(client_id, cols, rows);
                }
            }
        }
        Some(Ok(Message::Close(_))) | None => {
            pty.detach(client_id);
            return;
        }
        _ => {}
    }

    if socket.send(text(r#"{"type":"ready"}"#)).await.is_err() {
        pty.detach(client_id);
        return;
    }

    // Reset + scrollback in one frame: the reset makes replay idempotent across
    // reconnects (the component keeps xterm mounted and does not clear it).
    let mut replay = Vec::with_capacity(snapshot.len() + 2);
    replay.extend_from_slice(b"\x1bc");
    replay.extend_from_slice(&snapshot);
    if socket
        .send(Message::Binary(Bytes::from(replay)))
        .await
        .is_err()
    {
        pty.detach(client_id);
        return;
    }
    // Already-exited pane (raced a close): tell the client and stop.
    if *exited.borrow() {
        let _ = socket.send(text(r#"{"type":"exit"}"#)).await;
        close(socket, 1000, "exited").await;
        pty.detach(client_id);
        return;
    }

    let mut ping = tokio::time::interval(PING_INTERVAL);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ping.reset(); // don't ping immediately after the replay

    loop {
        tokio::select! {
            chunk = out_rx.recv() => match chunk {
                Ok(bytes) => {
                    if socket.send(Message::Binary(Bytes::from(bytes.to_vec()))).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                    // Too slow to keep up: closing makes the client reconnect
                    // and get a clean ring-buffer replay instead of a gap.
                    tracing::debug!("terminal client lagged {n} chunks; closing for replay");
                    break;
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            },

            msg = socket.recv() => match msg {
                Some(Ok(Message::Binary(data))) => {
                    if pty.write_input(&data).is_err() {
                        break;
                    }
                }
                Some(Ok(Message::Text(t))) => {
                    // Start (re-sent) and unknown control types are ignored.
                    if let Ok(Control::Resize { cols, rows }) =
                        serde_json::from_str::<Control>(t.as_str())
                    {
                        pty.client_resize(client_id, cols, rows);
                    }
                }
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => {} // pongs and pings are handled by axum
                Some(Err(_)) => break,
            },

            changed = exited.changed() => {
                if changed.is_err() || *exited.borrow() {
                    let _ = socket.send(text(r#"{"type":"exit"}"#)).await;
                    close(socket, 1000, "exited").await;
                    pty.detach(client_id);
                    return;
                }
            }

            _ = ping.tick() => {
                if socket.send(Message::Ping(Bytes::new())).await.is_err() {
                    break;
                }
            }
        }
    }
    pty.detach(client_id);
}
