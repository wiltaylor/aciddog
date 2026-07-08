//! Agent-facing control channel. A local unix socket that the in-container
//! `webui` CLI connects to; commands it sends are turned into UI events and
//! broadcast to the browser over the SSE stream. Local-only (not proxied by
//! nginx), so it needs no auth.

use std::path::PathBuf;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::broadcast;

/// Listen forever, translating NDJSON agent commands into `ui.*` broadcast
/// messages. Returns only if the socket can't be bound.
pub async fn serve(socket: PathBuf, ui_tx: broadcast::Sender<String>) {
    if let Some(parent) = socket.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::remove_file(&socket); // clear a stale socket

    let listener = match UnixListener::bind(&socket) {
        Ok(l) => l,
        Err(e) => {
            tracing::error!("agent socket bind {} failed: {e}", socket.display());
            return;
        }
    };
    tracing::info!("agent control socket at {}", socket.display());

    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let tx = ui_tx.clone();
                tokio::spawn(handle(stream, tx));
            }
            Err(e) => tracing::warn!("agent socket accept error: {e}"),
        }
    }
}

async fn handle(stream: tokio::net::UnixStream, ui_tx: broadcast::Sender<String>) {
    let mut lines = BufReader::new(stream).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let Ok(cmd) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(event) = to_ui_event(&cmd) {
            let _ = ui_tx.send(event.to_string());
        }
    }
}

/// Map an agent command to the UI event the browser understands.
fn to_ui_event(cmd: &Value) -> Option<Value> {
    match cmd.get("cmd").and_then(Value::as_str)? {
        "open_url" => {
            let url = cmd.get("url").and_then(Value::as_str)?;
            Some(json!({
                "type": "ui.open_url",
                "url": url,
                "workspace_id": cmd.get("workspace_id").and_then(Value::as_str).unwrap_or(""),
            }))
        }
        _ => None,
    }
}
