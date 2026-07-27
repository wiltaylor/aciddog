use std::path::PathBuf;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::dirs::Dirs;

/// One `<pid>.json` per running session, next to its `<pid>.sock`. There is
/// deliberately no "latest" symlink — it races with concurrent sessions.
/// Clients list entries, sweep the stale ones, and pick.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEntry {
    pub pid: u32,
    pub harness: String,
    pub cwd: String,
    pub socket: String,
    pub started_at: String,
    pub aciddog_run_version: String,
    /// `run --model` value; None = the harness's own default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// subman account from `run --subscription`; None = the active login.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<String>,
    /// Workspace agent-definition tag from `run --agent-name`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Workspace-supervised always-on instance (not merely an instance of a
    /// definition that happens to be pinned).
    #[serde(default)]
    pub pinned: bool,
    /// Temporary definition-owned instance whose only job is draining mail.
    #[serde(default)]
    pub mail_worker: bool,
    /// Chat-session participant spawned for the duration of one open chat;
    /// the bridge supervisor stops it when that chat closes.
    #[serde(default)]
    pub chat: bool,
    /// The chat this participant instance serves. One instance per open chat,
    /// independent of the definition's mail/ticket instances.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_id: Option<String>,
}

pub fn socket_path(dirs: &Dirs, pid: u32) -> PathBuf {
    dirs.runtime.join(format!("{pid}.sock"))
}

fn entry_path(dirs: &Dirs, pid: u32) -> PathBuf {
    dirs.runtime.join(format!("{pid}.json"))
}

pub fn write(dirs: &Dirs, entry: &SessionEntry) -> Result<()> {
    dirs.ensure_runtime()?;
    let path = entry_path(dirs, entry.pid);
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(entry)?)
        .with_context(|| format!("failed to write {}", tmp.display()))?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

pub fn cleanup(dirs: &Dirs, pid: u32) {
    let _ = std::fs::remove_file(entry_path(dirs, pid));
    let _ = std::fs::remove_file(socket_path(dirs, pid));
}

fn pid_alive(pid: u32) -> bool {
    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    alive || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// List live sessions, unlinking registry files whose process is gone.
pub fn list(dirs: &Dirs) -> Result<Vec<SessionEntry>> {
    let mut out = Vec::new();
    let dir = match std::fs::read_dir(&dirs.runtime) {
        Ok(d) => d,
        Err(_) => return Ok(out),
    };
    for item in dir.flatten() {
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(entry) = serde_json::from_slice::<SessionEntry>(&bytes) else {
            continue;
        };
        if pid_alive(entry.pid) {
            out.push(entry);
        } else {
            cleanup(dirs, entry.pid);
        }
    }
    out.sort_by(|a, b| a.started_at.cmp(&b.started_at));
    Ok(out)
}

/// Pick a session: explicit pid, else one whose cwd matches ours, else the
/// newest.
pub fn pick(dirs: &Dirs, pid: Option<u32>) -> Result<SessionEntry> {
    let sessions = list(dirs)?;
    if sessions.is_empty() {
        anyhow::bail!("no running aciddog-run sessions");
    }
    if let Some(pid) = pid {
        return sessions
            .into_iter()
            .find(|s| s.pid == pid)
            .ok_or_else(|| anyhow::anyhow!("no session with pid {pid}"));
    }
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(s) = sessions.iter().rev().find(|s| s.cwd == cwd) {
        return Ok(s.clone());
    }
    Ok(sessions.into_iter().next_back().unwrap())
}
