//! Per-session credential isolation, backed by `aciddog-subman
//! materialize`/`collect`. The chosen account is materialized into
//! `<runtime>/creds/<pid>/` and the harness pointed at it via the env vars
//! subman reports (CLAUDE_CONFIG_DIR / CODEX_HOME), so concurrent sessions
//! can run different accounts without touching the global active pointer.
//! Refreshed tokens are collected back into the store when the session
//! ends; a sweep reclaims dirs left behind by killed hosts.

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::dirs::Dirs;

const MARKER: &str = ".aciddog-session.json";

fn subman_bin() -> String {
    std::env::var("ACIDDOG_RUN_SUBMAN_BIN").unwrap_or_else(|_| "aciddog-subman".into())
}

/// The subman provider for a harness whose credentials can be isolated
/// per-session. Copilot is absent by design: its CLI has no config-dir env
/// var, so it keeps the global switch-at-spawn path (see main.rs).
pub fn isolated_provider(harness: &str) -> Option<&'static str> {
    match harness {
        "claude" => Some("claude"),
        "codex" => Some("openai"),
        _ => None,
    }
}

pub fn creds_root(dirs: &Dirs) -> PathBuf {
    dirs.runtime.join("creds")
}

/// Written next to the materialized files so the sweep knows the owner and
/// where to collect back to.
#[derive(serde::Serialize, serde::Deserialize)]
struct Marker {
    provider: String,
    name: String,
    pid: u32,
}

/// Reclaim session dirs whose owning host died without a collect (SIGKILL,
/// power loss): best-effort collect, then remove. Dirs without a readable
/// marker are left alone.
pub fn sweep(dirs: &Dirs) {
    let Ok(entries) = std::fs::read_dir(creds_root(dirs)) else {
        return;
    };
    for item in entries.flatten() {
        let dir = item.path();
        let Ok(bytes) = std::fs::read(dir.join(MARKER)) else {
            continue;
        };
        let Ok(marker) = serde_json::from_slice::<Marker>(&bytes) else {
            continue;
        };
        if pid_alive(marker.pid) {
            continue;
        }
        tracing::info!(
            dir = %dir.display(), provider = %marker.provider, account = %marker.name,
            "sweeping stale credential session"
        );
        collect(&marker.provider, &marker.name, &dir);
        if let Err(e) = std::fs::remove_dir_all(&dir) {
            tracing::warn!("failed to remove stale creds dir {}: {e}", dir.display());
        }
    }
}

fn pid_alive(pid: u32) -> bool {
    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    alive || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn collect(provider: &str, name: &str, dir: &std::path::Path) {
    let result = std::process::Command::new(subman_bin())
        .args(["collect", provider, name, "--dir"])
        .arg(dir)
        .output();
    match result {
        Ok(out) if out.status.success() => {}
        Ok(out) => tracing::warn!(
            "aciddog-subman collect {provider} {name} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ),
        Err(e) => tracing::warn!("failed to run aciddog-subman collect: {e}"),
    }
}

/// A materialized account for one session. `finish()` (or Drop, on early
/// error paths) collects refreshed tokens back and removes the dir — it
/// must never fail the session's exit path.
pub struct CredSession {
    dir: PathBuf,
    provider: String,
    name: String,
    done: bool,
}

/// Materialize `name` for this session; returns the env pairs to inject
/// into the harness child.
pub fn materialize(
    dirs: &Dirs,
    harness: &str,
    name: &str,
    pid: u32,
) -> Result<(CredSession, Vec<(String, String)>)> {
    let provider = isolated_provider(harness)
        .with_context(|| format!("harness '{harness}' has no isolated-credentials provider"))?;
    let dir = creds_root(dirs).join(pid.to_string());
    // A leftover dir under our own pid is from a previous boot (pid reuse);
    // the sweep skipped it because the pid looks alive. It is ours to drop.
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .with_context(|| format!("failed to clear stale creds dir {}", dir.display()))?;
    }
    let bin = subman_bin();
    let out = std::process::Command::new(&bin)
        .args(["materialize", provider, name, "--json", "--dir"])
        .arg(&dir)
        .output()
        .map_err(|e| {
            anyhow::anyhow!("failed to run '{bin}' (is aciddog-subman installed?): {e}")
        })?;
    if !out.status.success() {
        anyhow::bail!(
            "aciddog-subman materialize {provider} {name} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let v: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("invalid materialize --json output")?;
    let env: Vec<(String, String)> = v["env"]
        .as_object()
        .map(|o| {
            o.iter()
                .filter_map(|(k, val)| val.as_str().map(|s| (k.clone(), s.to_string())))
                .collect()
        })
        .unwrap_or_default();
    if env.is_empty() {
        anyhow::bail!("materialize output carried no env for {provider}/{name}");
    }
    let marker = Marker {
        provider: provider.to_string(),
        name: name.to_string(),
        pid,
    };
    std::fs::write(dir.join(MARKER), serde_json::to_vec(&marker)?)
        .with_context(|| format!("failed to write session marker in {}", dir.display()))?;
    Ok((
        CredSession {
            dir,
            provider: provider.to_string(),
            name: name.to_string(),
            done: false,
        },
        env,
    ))
}

impl CredSession {
    pub fn finish(&mut self) {
        if self.done {
            return;
        }
        self.done = true;
        collect(&self.provider, &self.name, &self.dir);
        if let Err(e) = std::fs::remove_dir_all(&self.dir) {
            tracing::warn!("failed to remove creds dir {}: {e}", self.dir.display());
        }
    }
}

impl Drop for CredSession {
    fn drop(&mut self) {
        self.finish();
    }
}
