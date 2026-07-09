//! Agent-facing control channel. A local unix socket that the in-container
//! `webui` CLI connects to. Local-only (not proxied by nginx), so no auth.
//!
//! Two kinds of message:
//!   * fire-and-forget commands (e.g. `open_url`) → the session store opens or
//!     focuses a web pane, then a `ui.open_url` hint goes out over SSE.
//!   * request/response queries (e.g. `display`) → answered on the same
//!     connection (used by shells to learn/ensure their workspace's X display).

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

use crate::config::Config;
use crate::desktop::{self, Desktops};
use crate::sessions::Sessions;

pub async fn serve(socket: PathBuf, sessions: Arc<Sessions>, cfg: Arc<Config>, desktops: Desktops) {
    use std::os::unix::fs::PermissionsExt;

    if let Some(parent) = socket.parent() {
        let _ = std::fs::create_dir_all(parent);
        // The socket is unauthenticated by design (local trust); keep it and
        // its dir private to this user rather than trusting the umask.
        let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
    }
    let _ = std::fs::remove_file(&socket);

    let listener = match UnixListener::bind(&socket) {
        Ok(l) => l,
        Err(e) => {
            tracing::error!("agent socket bind {} failed: {e}", socket.display());
            return;
        }
    };
    let _ = std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o600));
    tracing::info!("agent control socket at {}", socket.display());

    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(handle(
                    stream,
                    sessions.clone(),
                    cfg.clone(),
                    desktops.clone(),
                ));
            }
            Err(e) => tracing::warn!("agent socket accept error: {e}"),
        }
    }
}

async fn handle(
    stream: tokio::net::UnixStream,
    sessions: Arc<Sessions>,
    cfg: Arc<Config>,
    desktops: Desktops,
) {
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(cmd) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        match cmd.get("cmd").and_then(Value::as_str) {
            // request/response: which X display for this workspace? (ensures it)
            Some("display") => {
                let ws = cmd
                    .get("workspace_id")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let reply = match desktop::ensure_for_workspace(
                    cfg.clone(),
                    &desktops,
                    &sessions,
                    ws,
                )
                .await
                {
                    Some(n) => json!({ "display": format!(":{n}") }),
                    None => json!({ "display": "" }),
                };
                let mut buf = reply.to_string();
                buf.push('\n');
                if let Err(e) = write_half.write_all(buf.as_bytes()).await {
                    tracing::warn!("agent socket reply failed: {e}");
                }
            }
            // fire-and-forget: open/reuse a web pane, then hint the browsers.
            Some("open_url") => {
                let Some(url) = cmd.get("url").and_then(Value::as_str) else {
                    continue;
                };
                let ws = match cmd.get("workspace_id").and_then(Value::as_str) {
                    Some(w) if !w.is_empty() => w.to_string(),
                    _ => match sessions.first_workspace_id() {
                        Some(w) => w,
                        None => continue,
                    },
                };
                let ws = ws.as_str();
                match sessions.open_or_focus_web(ws, url) {
                    Ok((tab_id, pane_id)) => sessions.emit_ui(json!({
                        "type": "ui.open_url",
                        "url": url,
                        "workspace_id": ws,
                        "tab_id": tab_id,
                        "pane_id": pane_id,
                    })),
                    Err(e) => tracing::warn!("open_url for {ws}: {e}"),
                }
            }
            _ => {}
        }
    }
}
