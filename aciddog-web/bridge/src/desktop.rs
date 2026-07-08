//! Per-workspace isolated desktops. Each herdr workspace gets its own X server
//! (`Xvfb :N` + openbox + `x11vnc :5900+N`, where N is the workspace number),
//! spawned lazily via `desktop-up`. One websockify (TokenFile plugin) fans out
//! to the right VNC by `?token=N`; we keep its token file in sync here. When a
//! desktop comes up we also watch it for new windows and broadcast
//! `ui.open_desktop` so the browser reveals the app.

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::Arc;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::{broadcast, Mutex};

use crate::config::Config;
use crate::herdr;

const VNC_BASE: u32 = 5900;

/// Tracks which display numbers are up, and which are mid-`desktop-up` (so two
/// ensures for the same display don't race while others proceed in parallel).
#[derive(Default)]
pub struct DesktopSet {
    live: HashSet<u32>,
    starting: HashSet<u32>,
}

pub type Desktops = Arc<Mutex<DesktopSet>>;

pub fn new_tracker() -> Desktops {
    Arc::new(Mutex::new(DesktopSet::default()))
}

/// Ensure the isolated desktop for a workspace is running; returns its number.
pub async fn ensure_for_workspace(
    cfg: Arc<Config>,
    desktops: &Desktops,
    ui_tx: &broadcast::Sender<String>,
    workspace_id: &str,
) -> Option<u32> {
    let n = workspace_number(&cfg, workspace_id).await?;
    ensure_display(cfg, desktops, ui_tx, n).await;
    Some(n)
}

/// Fetch `workspace.list` and return the first workspace matching `pred`.
async fn find_workspace(cfg: &Config, pred: impl Fn(&Value) -> bool) -> Option<Value> {
    let result = herdr::rpc(&cfg.socket_path, "workspace.list", json!({}))
        .await
        .ok()?;
    result
        .get("workspaces")?
        .as_array()?
        .iter()
        .find(|w| pred(w))
        .cloned()
}

async fn workspace_number(cfg: &Config, workspace_id: &str) -> Option<u32> {
    find_workspace(cfg, |w| {
        w.get("workspace_id").and_then(Value::as_str) == Some(workspace_id)
    })
    .await?
    .get("number")
    .and_then(Value::as_u64)
    .map(|n| n as u32)
}

async fn workspace_for_number(cfg: &Config, n: u32) -> Option<String> {
    find_workspace(cfg, |w| {
        w.get("number").and_then(Value::as_u64) == Some(n as u64)
    })
    .await?
    .get("workspace_id")
    .and_then(Value::as_str)
    .map(String::from)
}

/// Spawn `desktop-up <n>` (idempotent) if we haven't already, refresh the
/// websockify token file, and start watching the display for new windows.
///
/// We run desktop-up every time — it's idempotent and self-heals a desktop
/// whose X server/x11vnc died — but only spawn the window watcher (and log)
/// the first time we see this display. The subprocess runs *outside* the lock
/// (a per-display `starting` marker prevents same-display races) so one slow
/// start doesn't serialize every other workspace's desktop.
async fn ensure_display(
    cfg: Arc<Config>,
    desktops: &Desktops,
    ui_tx: &broadcast::Sender<String>,
    n: u32,
) {
    loop {
        let mut set = desktops.lock().await;
        if !set.starting.contains(&n) {
            set.starting.insert(n);
            break;
        }
        // Another task is starting this display; wait for it, then run our own
        // desktop-up anyway (cheap when already up, and it self-heals).
        drop(set);
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }

    let result = tokio::process::Command::new("desktop-up")
        .arg(n.to_string())
        .status()
        .await;

    let mut set = desktops.lock().await;
    set.starting.remove(&n);
    match result {
        Ok(status) if status.success() => {
            let already = set.live.contains(&n);
            set.live.insert(n);
            write_tokens(&cfg, &set.live);
            if !already {
                tracing::info!("desktop up for display :{n}");
                tokio::spawn(watch_display(cfg.clone(), ui_tx.clone(), n));
            }
        }
        Ok(status) => tracing::warn!("desktop-up {n} exited: {status}"),
        Err(e) => tracing::error!("desktop-up {n} failed to run: {e}"),
    }
}

/// Read `desktop-watch <n>` and, when a window appears, broadcast a request to
/// open that workspace's Desktop tab.
async fn watch_display(cfg: Arc<Config>, ui_tx: broadcast::Sender<String>, n: u32) {
    let mut child = match tokio::process::Command::new("desktop-watch")
        .arg(n.to_string())
        .stdout(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("desktop-watch {n} failed to start: {e}");
            return;
        }
    };
    let Some(stdout) = child.stdout.take() else {
        return;
    };
    let mut lines = BufReader::new(stdout).lines();
    loop {
        match lines.next_line().await {
            Ok(Some(_)) => {
                if let Some(ws) = workspace_for_number(&cfg, n).await {
                    let ev = json!({ "type": "ui.open_desktop", "workspace_id": ws, "number": n });
                    // send() only fails with no SSE clients connected — normal.
                    if ui_tx.send(ev.to_string()).is_err() {
                        tracing::debug!(
                            "desktop-watch {n}: window event with no browser connected"
                        );
                    }
                }
            }
            Ok(None) => break,
            Err(e) => {
                tracing::warn!("desktop-watch {n} read failed: {e}");
                break;
            }
        }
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
