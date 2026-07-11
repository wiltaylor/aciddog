//! Agent-facing control channel. A local unix socket that the in-container
//! `webui` CLI connects to. Local-only (not proxied by nginx), so no auth.
//!
//! Two kinds of message:
//!   * fire-and-forget commands (e.g. `open_url`) → loopback-hosted urls open
//!     or focus a web pane (`ui.open_url` hint over SSE); anything else is
//!     handed to the user's own browser via a `ui.open_external` event — the
//!     preview proxy's iframe breaks OAuth flows and frame-hostile sites, and
//!     external pages don't need the container-local proxy anyway.
//!   * request/response queries (e.g. `display`) → answered on the same
//!     connection (used by shells to learn/ensure their workspace's X display).

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

use crate::desktop::{self, Desktops};
use crate::sessions::Sessions;

pub async fn serve(socket: PathBuf, sessions: Arc<Sessions>, desktops: Desktops) {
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
                tokio::spawn(handle(stream, sessions.clone(), desktops.clone()));
            }
            Err(e) => tracing::warn!("agent socket accept error: {e}"),
        }
    }
}

async fn handle(stream: tokio::net::UnixStream, sessions: Arc<Sessions>, desktops: Desktops) {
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
                let reply = match desktop::ensure_for_workspace(&desktops, &sessions, ws).await {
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
                // Non-loopback urls go to the user's own browser as a new
                // tab: no pane, no proxy. (Broadcast — every connected
                // browser gets it, same semantics as the reveal hints.)
                if !is_loopback_url(url) {
                    sessions.emit_ui(json!({ "type": "ui.open_external", "url": url }));
                    continue;
                }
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

/// Is this url served from the container itself? Loopback hosts (localhost
/// and *.localhost, 127/8, ::1, 0.0.0.0) get a proxied web pane — that's the
/// dev-server preview case. Unparseable urls also stay on the pane path
/// (previous behavior; the pane surfaces the load error visibly).
fn is_loopback_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return true;
    };
    match url.host() {
        Some(url::Host::Domain(d)) => {
            let d = d.to_ascii_lowercase();
            d == "localhost" || d.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback() || ip.is_unspecified(),
        // No host (file:, data:, …): keep the pane path, as before.
        None => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_urls_stay_in_panes() {
        for u in [
            "http://localhost:5173/",
            "https://app.localhost/x",
            "http://127.0.0.1:8080/preview",
            "http://127.5.5.5/",
            "http://[::1]:3000/",
            "http://0.0.0.0:4000/",
            "not a url",
        ] {
            assert!(is_loopback_url(u), "{u}");
        }
    }

    #[test]
    fn external_urls_go_to_the_host_browser() {
        for u in [
            "https://github.com/login/device",
            "https://claude.ai/oauth/authorize?x=1",
            "http://192.168.1.10:3000/",
            "http://myhost.lan/",
        ] {
            assert!(!is_loopback_url(u), "{u}");
        }
    }
}
