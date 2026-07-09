//! Per-workspace isolated desktops. Each workspace gets its own X server
//! (TigerVNC `Xvnc :N` serving VNC on 5900+N + icewm, where N is the workspace
//! number), spawned lazily via `desktop-up`. Xvnc accepts SetDesktopSize, so
//! the X session tracks the browser pane's size. One websockify (TokenFile
//! plugin) fans out to the right VNC by `?token=N`; we keep its token file in
//! sync here. When a desktop comes up we also watch it for new windows and
//! reveal the workspace's desktop pane (creating one if needed) via
//! `ui.open_desktop`.

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::Arc;

use serde_json::json;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::Mutex;

use crate::config::Config;
use crate::sessions::Sessions;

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
    sessions: &Arc<Sessions>,
    workspace_id: &str,
) -> Option<u32> {
    let n = sessions.workspace_number(workspace_id)?;
    ensure_display(cfg, desktops, sessions, n).await;
    Some(n)
}

/// Spawn `desktop-up <n>` (idempotent) if we haven't already, refresh the
/// websockify token file, and start watching the display for new windows.
///
/// We run desktop-up every time — it's idempotent and self-heals a desktop
/// whose X server/x11vnc died — but only spawn the window watcher (and log)
/// the first time we see this display. The subprocess runs *outside* the lock
/// (a per-display `starting` marker prevents same-display races) so one slow
/// start doesn't serialize every other workspace's desktop.
async fn ensure_display(cfg: Arc<Config>, desktops: &Desktops, sessions: &Arc<Sessions>, n: u32) {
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
                tokio::spawn(watch_display(sessions.clone(), n));
            }
        }
        Ok(status) => tracing::warn!("desktop-up {n} exited: {status}"),
        Err(e) => tracing::error!("desktop-up {n} failed to run: {e}"),
    }
}

/// Read `desktop-watch <n>` and, when a window appears, reveal the workspace's
/// desktop pane (creating a tab with one if needed) so the browser shows it.
async fn watch_display(sessions: Arc<Sessions>, n: u32) {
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
                let Some(ws) = sessions.workspace_for_number(n) else {
                    continue;
                };
                match sessions.open_or_focus_desktop(&ws) {
                    Ok((tab_id, pane_id)) => sessions.emit_ui(json!({
                        "type": "ui.open_desktop",
                        "workspace_id": ws,
                        "tab_id": tab_id,
                        "pane_id": pane_id,
                        "number": n,
                    })),
                    Err(e) => tracing::warn!("desktop-watch {n}: reveal failed: {e}"),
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
