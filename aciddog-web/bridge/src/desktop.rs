//! Per-workspace isolated desktops. Each workspace gets its own X server
//! (TigerVNC `Xvnc :N` serving VNC on 5900+N + icewm, where N is the workspace
//! number), spawned lazily via `desktop-up`. forge-server's VNC widget
//! (`WS /api/desktop/vnc`) connects straight to `127.0.0.1:5900+N` and decodes
//! RFB server-side — no websockify in the path anymore. When a desktop comes
//! up we also watch it for new windows and reveal the workspace's desktop pane
//! (creating one if needed) via `ui.open_desktop`.

use std::collections::HashSet;
use std::process::Stdio;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::Mutex;

use crate::sessions::{SessionError, Sessions};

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
    desktops: &Desktops,
    sessions: &Arc<Sessions>,
    workspace_id: &str,
) -> Option<u32> {
    let n = sessions.workspace_number(workspace_id)?;
    ensure_display(desktops, sessions, n).await;
    Some(n)
}

/// Spawn `desktop-up <n>` (idempotent) if we haven't already, and start
/// watching the display for new windows.
///
/// We run desktop-up every time — it's idempotent and self-heals a desktop
/// whose X server/x11vnc died — but only spawn the window watcher (and log)
/// the first time we see this display. The subprocess runs *outside* the lock
/// (a per-display `starting` marker prevents same-display races) so one slow
/// start doesn't serialize every other workspace's desktop.
async fn ensure_display(desktops: &Desktops, sessions: &Arc<Sessions>, n: u32) {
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
            // Resolving the workspace, opening-or-reusing its desktop pane and
            // publishing the hint were three store calls here until #37; two
            // of them take the state lock, so the sequence belongs on the
            // store's synchronous side and this loop just reports.
            Ok(Some(_)) => match sessions.reveal_desktop(n) {
                Ok(()) => {}
                // The workspace can close while its X server keeps running, so
                // a display with no workspace behind it is ordinary, not a
                // fault — and warning per window would flood the log.
                Err(SessionError::NotFound(_)) => {}
                Err(e) => tracing::warn!("desktop-watch {n}: reveal failed: {e}"),
            },
            Ok(None) => break,
            Err(e) => {
                tracing::warn!("desktop-watch {n} read failed: {e}");
                break;
            }
        }
    }
}
