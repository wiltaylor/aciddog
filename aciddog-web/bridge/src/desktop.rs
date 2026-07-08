//! Per-workspace isolated desktops. Each herdr workspace gets its own X server
//! (`Xvfb :N` + openbox + `x11vnc :5900+N`, where N is the workspace number),
//! spawned lazily via `desktop-up`. One websockify (TokenFile plugin) fans out
//! to the right VNC by `?token=N`; we keep its token file in sync here.

use std::collections::HashSet;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::sync::Mutex;

use crate::config::Config;
use crate::herdr;

const VNC_BASE: u32 = 5900;

/// Tracks which display numbers are currently up.
pub type Desktops = Arc<Mutex<HashSet<u32>>>;

pub fn new_tracker() -> Desktops {
    Arc::new(Mutex::new(HashSet::new()))
}

/// Ensure the isolated desktop for a workspace is running; returns its number.
pub async fn ensure_for_workspace(
    cfg: &Config,
    desktops: &Desktops,
    workspace_id: &str,
) -> Option<u32> {
    let n = workspace_number(cfg, workspace_id).await?;
    ensure_display(cfg, desktops, n).await;
    Some(n)
}

async fn workspace_number(cfg: &Config, workspace_id: &str) -> Option<u32> {
    let result = herdr::rpc(&cfg.socket_path, "workspace.list", json!({}))
        .await
        .ok()?;
    result
        .get("workspaces")?
        .as_array()?
        .iter()
        .find(|w| w.get("workspace_id").and_then(Value::as_str) == Some(workspace_id))
        .and_then(|w| w.get("number"))
        .and_then(Value::as_u64)
        .map(|n| n as u32)
}

/// Spawn `desktop-up <n>` (idempotent) if we haven't already, then refresh the
/// websockify token file.
async fn ensure_display(cfg: &Config, desktops: &Desktops, n: u32) {
    let mut set = desktops.lock().await;
    if set.contains(&n) {
        return;
    }
    match tokio::process::Command::new("desktop-up")
        .arg(n.to_string())
        .status()
        .await
    {
        Ok(status) if status.success() => {
            set.insert(n);
            write_tokens(cfg, &set);
            tracing::info!("desktop up for display :{n}");
        }
        Ok(status) => tracing::warn!("desktop-up {n} exited: {status}"),
        Err(e) => tracing::error!("desktop-up {n} failed to run: {e}"),
    }
}

fn write_tokens(cfg: &Config, set: &HashSet<u32>) {
    if let Some(parent) = cfg.vnc_tokens.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let mut body = String::new();
    for &n in set {
        body.push_str(&format!("{n}: localhost:{}\n", VNC_BASE + n));
    }
    if let Err(e) = std::fs::write(&cfg.vnc_tokens, body) {
        tracing::error!("write vnc tokens: {e}");
    }
}
