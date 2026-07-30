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
/// Server → client control frames (forge widget wire protocol).
const READY: &str = r#"{"type":"ready"}"#;
const EXIT: &str = r#"{"type":"exit"}"#;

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
    // Agent capabilities are accepted here too: the policy layer has already
    // resolved and scope-checked this token against the pane's workspace, so
    // reaching the handler means the caller is allowed on this pane.
    let authed = authorized(state.cfg.jwt_secret.is_some(), query.as_deref(), |t| {
        auth::check(&state.cfg, t) || state.api_tokens.lookup(t).is_some()
    });
    let pty = state.sessions.pty(&pane_id);

    ws.on_upgrade(move |socket| async move {
        match admit(authed, pty) {
            Ok(pty) => handle(socket, pty).await,
            Err((code, reason)) => close(socket, code, reason).await,
        }
    })
}

/// The handshake auth decision. Browsers can't set headers on WebSockets, so
/// the token rides in `?token=`; `check` validates it. No secret configured =
/// open mode, allowed before any token is even looked at.
fn authorized(
    secret_configured: bool,
    query: Option<&str>,
    check: impl FnOnce(&str) -> bool,
) -> bool {
    if !secret_configured {
        return true; // open mode
    }
    auth::query_param(query.unwrap_or(""), "token").is_some_and(|t| check(&t))
}

/// Handshake gate, auth checked first — a bad token yields 4401 whether or not
/// the pane exists. `Err` carries the app close code + reason for the reject.
fn admit(
    authed: bool,
    pty: Option<Arc<PtySession>>,
) -> Result<Arc<PtySession>, (u16, &'static str)> {
    if !authed {
        return Err((CLOSE_UNAUTHORIZED, "unauthorized"));
    }
    pty.ok_or((CLOSE_NO_PANE, "no such terminal pane"))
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

/// Reset + scrollback in one binary frame: the leading ANSI full reset
/// (`\x1bc`) makes the replay idempotent across reconnects (the component
/// keeps xterm mounted and does not clear it on connect).
fn replay_frame(snapshot: &[u8]) -> Vec<u8> {
    let mut replay = Vec::with_capacity(snapshot.len() + 2);
    replay.extend_from_slice(b"\x1bc");
    replay.extend_from_slice(snapshot);
    replay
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

    if socket.send(text(READY)).await.is_err() {
        pty.detach(client_id);
        return;
    }

    if socket
        .send(Message::Binary(Bytes::from(replay_frame(&snapshot))))
        .await
        .is_err()
    {
        pty.detach(client_id);
        return;
    }
    // Already-exited pane (raced a close): tell the client and stop.
    if *exited.borrow() {
        let _ = socket.send(text(EXIT)).await;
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
                    let _ = socket.send(text(EXIT)).await;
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

#[cfg(test)]
mod tests {
    use super::*;
    use forge_server::auth::jwt::{decode_token, encode_token, unix_now, Claims};

    fn claims(ttl_secs: i64) -> Claims {
        let now = unix_now();
        Claims {
            sub: "tester".into(),
            roles: Vec::new(),
            iat: now,
            exp: now + ttl_secs,
            iss: None,
        }
    }

    // -- client → server control frames ------------------------------------

    #[test]
    fn control_start_parses_with_and_without_size() {
        match serde_json::from_str::<Control>(r#"{"type":"start","cols":80,"rows":24}"#) {
            Ok(Control::Start { cols, rows }) => {
                assert_eq!(cols, Some(80));
                assert_eq!(rows, Some(24));
            }
            other => panic!("expected Start, got {:?}", other.is_ok()),
        }
        // The size is optional on the wire — a bare start is still valid.
        match serde_json::from_str::<Control>(r#"{"type":"start"}"#) {
            Ok(Control::Start { cols, rows }) => {
                assert_eq!(cols, None);
                assert_eq!(rows, None);
            }
            other => panic!("expected Start, got {:?}", other.is_ok()),
        }
    }

    #[test]
    fn control_resize_parses_and_requires_both_dimensions() {
        match serde_json::from_str::<Control>(r#"{"type":"resize","cols":132,"rows":43}"#) {
            Ok(Control::Resize { cols, rows }) => {
                assert_eq!((cols, rows), (132, 43));
            }
            other => panic!("expected Resize, got {:?}", other.is_ok()),
        }
        // Unlike start, resize sizes are mandatory.
        assert!(serde_json::from_str::<Control>(r#"{"type":"resize","cols":132}"#).is_err());
        assert!(serde_json::from_str::<Control>(r#"{"type":"resize"}"#).is_err());
    }

    #[test]
    fn control_rejects_unknown_and_malformed_frames() {
        // exit/ready are server → client only; the client must not send them.
        assert!(serde_json::from_str::<Control>(r#"{"type":"exit"}"#).is_err());
        assert!(serde_json::from_str::<Control>(r#"{"type":"ready"}"#).is_err());
        assert!(serde_json::from_str::<Control>(r#"{"type":"nonsense"}"#).is_err());
        assert!(serde_json::from_str::<Control>("not json").is_err());
        assert!(serde_json::from_str::<Control>("{}").is_err());
        assert!(serde_json::from_str::<Control>("").is_err());
    }

    // -- server → client frames ---------------------------------------------

    #[test]
    fn ready_and_exit_frames_are_type_tagged_json_text() {
        for (frame, tag) in [(READY, "ready"), (EXIT, "exit")] {
            let v: serde_json::Value = serde_json::from_str(frame).unwrap();
            assert_eq!(v["type"], tag);
            // and they go out as WebSocket text frames
            match text(frame) {
                Message::Text(t) => assert_eq!(t.as_str(), frame),
                other => panic!("expected text frame, got {other:?}"),
            }
        }
    }

    #[test]
    fn replay_frame_prefixes_ansi_reset() {
        assert_eq!(replay_frame(b""), b"\x1bc");
        assert_eq!(replay_frame(b"hello"), b"\x1bchello");
        // binary scrollback passes through untouched
        let snap = [0u8, 27, 91, 255];
        assert_eq!(replay_frame(&snap)[2..], snap);
    }

    // -- handshake auth + close-code decisions -------------------------------

    #[test]
    fn authorized_open_mode_allows_without_looking_at_tokens() {
        assert!(authorized(false, None, |_| panic!("must not validate")));
        assert!(authorized(false, Some("token=whatever"), |_| panic!(
            "must not validate"
        )));
    }

    #[test]
    fn authorized_requires_a_token_param_when_secret_is_set() {
        // No query / no token param: rejected without ever calling the check.
        assert!(!authorized(true, None, |_| panic!("must not validate")));
        assert!(!authorized(true, Some(""), |_| panic!("must not validate")));
        assert!(!authorized(true, Some("auth=abc"), |_| panic!(
            "must not validate"
        )));
        // Present token is handed to the validator verbatim (percent-decoded).
        assert!(authorized(true, Some("token=a%2Bb"), |t| t == "a+b"));
        assert!(!authorized(true, Some("token=bad"), |_| false));
    }

    #[test]
    fn authorized_accepts_a_real_forge_jwt_and_rejects_forgeries() {
        let secret = "0123456789abcdef0123456789abcdef";
        // Same validation auth::check performs (forge decode, no iss check).
        let check = |t: &str| decode_token(t, secret, None).is_ok();

        let good = encode_token(&claims(3600), secret).unwrap();
        assert!(authorized(true, Some(&format!("token={good}")), check));

        let wrong_secret = encode_token(&claims(3600), "another-secret-that-is-32-chars!").unwrap();
        assert!(!authorized(
            true,
            Some(&format!("token={wrong_secret}")),
            check
        ));

        let expired = encode_token(&claims(-3600), secret).unwrap();
        assert!(!authorized(true, Some(&format!("token={expired}")), check));

        assert!(!authorized(true, Some("token=garbage"), check));
    }

    #[test]
    fn admit_maps_rejections_to_app_close_codes_auth_first() {
        // Bad token wins over a missing pane: 4401, never 4404.
        assert_eq!(admit(false, None).err(), Some((4401, "unauthorized")));
        assert_eq!(
            admit(true, None).err(),
            Some((4404, "no such terminal pane"))
        );
    }

    #[tokio::test]
    async fn admit_hands_back_the_pty_when_authed_and_present() {
        let (exit_tx, _exit_rx) = tokio::sync::mpsc::unbounded_channel();
        // An inert session (#17): `admit` only ever hands the handle back, so
        // what this needs is a `PtySession`, not a child process. It used to
        // fork a real shell, which is also how it acquired an opinion about
        // `PtySession::spawn`'s argument list — one it lost when the pane
        // spawn moved onto the workspace-spawn module (#25).
        let pty = Arc::new(PtySession::inert("p-term-test".into(), 1024, None, exit_tx));
        // An unauthorized socket never reaches the pane even when it exists.
        assert!(admit(false, Some(pty.clone())).is_err());
        let admitted = admit(true, Some(pty.clone())).expect("admitted");
        assert!(Arc::ptr_eq(&admitted, &pty));
        pty.kill();
    }
}
