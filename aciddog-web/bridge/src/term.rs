//! Per-pane terminal WebSocket: raw PTY bytes out (scrollback replay first),
//! keystrokes in, JSON text frames for control (resize).
//!
//! Auth is checked manually (browsers can't set headers on WebSockets, and a
//! rejected handshake carries no close code) so the client can distinguish
//! "log in again" (4401) and "pane is gone" (4404) from transient drops.

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, RawQuery, State};
use axum::response::Response;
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
    Resize { cols: u16, rows: u16 },
}

pub async fn term_ws(
    Path(pane_id): Path<String>,
    RawQuery(query): RawQuery,
    State(state): State<AppState>,
    ws: WebSocketUpgrade,
) -> Response {
    let token = auth::query_param(query.as_deref().unwrap_or(""), "token");
    let authed = token.is_some_and(|t| auth::check(&state.cfg, &t));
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
            reason: reason.to_string().into(),
        })))
        .await;
}

async fn handle(mut socket: WebSocket, pty: Arc<PtySession>) {
    let (snapshot, mut out_rx, client_id) = pty.attach();
    let mut exited = pty.exited();

    if !snapshot.is_empty() && socket.send(Message::Binary(snapshot)).await.is_err() {
        pty.detach(client_id);
        return;
    }
    // Already-exited pane (raced a close): tell the client and stop.
    if *exited.borrow() {
        let _ = socket
            .send(Message::Text(r#"{"type":"exit"}"#.into()))
            .await;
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
                    if socket.send(Message::Binary(bytes.to_vec())).await.is_err() {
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
                Some(Ok(Message::Text(text))) => {
                    match serde_json::from_str::<Control>(&text) {
                        Ok(Control::Resize { cols, rows }) => {
                            pty.client_resize(client_id, cols, rows);
                        }
                        // Unknown control types are ignored (forward compat).
                        Err(_) => {}
                    }
                }
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => {} // pongs and pings are handled by axum
                Some(Err(_)) => break,
            },

            changed = exited.changed() => {
                if changed.is_err() || *exited.borrow() {
                    let _ = socket.send(Message::Text(r#"{"type":"exit"}"#.into())).await;
                    close(socket, 1000, "exited").await;
                    pty.detach(client_id);
                    return;
                }
            }

            _ = ping.tick() => {
                if socket.send(Message::Ping(Vec::new())).await.is_err() {
                    break;
                }
            }
        }
    }
    pty.detach(client_id);
}
