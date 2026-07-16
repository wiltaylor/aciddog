//! Shared subscription credential workspaces, backed by `aciddog-subman
//! materialize`/`collect`.
//!
//! Every live session using the same provider/account is pointed at one
//! `<runtime>/creds/<provider>/<account>/` tree. Credentials are real shared
//! files, so a token refresh performed by one Claude/Codex process is visible
//! to its siblings immediately. Non-credential config remains the symlink /
//! merged-file farm produced by subman.
//!
//! Per-process lease files keep the workspace alive while any session uses it.
//! The last session collects refreshed credentials into subman's persistent
//! store and removes the runtime workspace. A startup sweep prunes dead leases
//! and performs the same collect/remove recovery after crashes.

use std::collections::BTreeMap;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::dirs::{Dirs, ensure_private_dir};

const MARKER: &str = ".aciddog-session.json";
const LEASES: &str = ".aciddog-leases";
const LOCK: &str = ".lock";

fn subman_bin() -> String {
    std::env::var("ACIDDOG_RUN_SUBMAN_BIN").unwrap_or_else(|_| "aciddog-subman".into())
}

/// The subman provider for a harness whose credentials can be isolated and
/// shared by account. Copilot has no config-dir environment variable and
/// therefore retains its global switch-at-spawn behavior.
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

fn validate_account_name(name: &str) -> Result<()> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name.chars().all(|character| {
            character.is_ascii_lowercase() || character.is_ascii_digit() || character == '-'
        });
    if !valid {
        anyhow::bail!("invalid subscription name '{name}' (lowercase kebab-case, max 64 chars)");
    }
    Ok(())
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Marker {
    provider: String,
    name: String,
    /// Present only on the legacy `<creds>/<pid>` layout, retained so the
    /// sweep can safely migrate leftovers created by older binaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pid: Option<u32>,
    /// Exact environment returned by subman materialize. Reusing a shared
    /// workspace must reproduce the same harness configuration pointer.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
}

struct CredLock(std::fs::File);

fn lock(dirs: &Dirs) -> Result<CredLock> {
    let root = creds_root(dirs);
    ensure_private_dir(&root)
        .with_context(|| format!("failed to create credentials root {}", root.display()))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(LOCK))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error())
            .context("failed to lock credential workspaces");
    }
    Ok(CredLock(file))
}

impl Drop for CredLock {
    fn drop(&mut self) {
        let _ = unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

fn read_marker(dir: &Path) -> Option<Marker> {
    serde_json::from_slice(&std::fs::read(dir.join(MARKER)).ok()?).ok()
}

fn write_marker(dir: &Path, marker: &Marker) -> Result<()> {
    std::fs::write(dir.join(MARKER), serde_json::to_vec(marker)?)
        .with_context(|| format!("failed to write credential marker in {}", dir.display()))
}

fn pid_alive(pid: u32) -> bool {
    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    alive || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

fn lease_dir(dir: &Path) -> PathBuf {
    dir.join(LEASES)
}

fn lease_path(dir: &Path, pid: u32) -> PathBuf {
    lease_dir(dir).join(pid.to_string())
}

/// Remove dead leases and return the remaining live owners. `own_pid` is
/// removed first because a PID-reused workspace cannot already belong to the
/// newly starting host process.
fn live_leases(dir: &Path, own_pid: Option<u32>) -> Vec<u32> {
    let leases = lease_dir(dir);
    if let Some(pid) = own_pid {
        let _ = std::fs::remove_file(lease_path(dir, pid));
    }
    let Ok(entries) = std::fs::read_dir(&leases) else {
        return Vec::new();
    };
    let mut live = Vec::new();
    for item in entries.flatten() {
        let Some(pid) = item.file_name().to_str().and_then(|name| name.parse().ok()) else {
            continue;
        };
        if pid_alive(pid) {
            live.push(pid);
        } else {
            let _ = std::fs::remove_file(item.path());
        }
    }
    live
}

fn add_lease(dir: &Path, pid: u32) -> Result<()> {
    ensure_private_dir(&lease_dir(dir))?;
    std::fs::write(lease_path(dir, pid), chrono::Utc::now().to_rfc3339())
        .with_context(|| format!("failed to create credential lease for pid {pid}"))
}

fn collect(provider: &str, name: &str, dir: &Path) -> bool {
    let result = std::process::Command::new(subman_bin())
        .args(["collect", provider, name, "--dir"])
        .arg(dir)
        .output();
    match result {
        Ok(out) if out.status.success() => true,
        Ok(out) => {
            tracing::warn!(
                "aciddog-subman collect {provider} {name} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
            false
        }
        Err(e) => {
            tracing::warn!("failed to run aciddog-subman collect: {e}");
            false
        }
    }
}

fn remove_after_collect(marker: &Marker, dir: &Path) {
    // Preserve the only refreshed credential copy if collection fails. A
    // later sweep retries it instead of silently reverting the account.
    if collect(&marker.provider, &marker.name, dir)
        && let Err(e) = std::fs::remove_dir_all(dir)
    {
        tracing::warn!("failed to remove creds dir {}: {e}", dir.display());
    }
}

/// Reclaim legacy PID workspaces and shared workspaces with no live leases.
pub fn sweep(dirs: &Dirs) {
    let Ok(_lock) = lock(dirs) else { return };
    let root = creds_root(dirs);
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    for item in entries.flatten() {
        let path = item.path();
        if path.file_name().and_then(|name| name.to_str()) == Some(LOCK) || !path.is_dir() {
            continue;
        }

        // Legacy layout: <creds>/<pid>/.aciddog-session.json.
        if let Some(marker) = read_marker(&path)
            && let Some(pid) = marker.pid
        {
            if !pid_alive(pid) {
                tracing::info!(dir = %path.display(), "sweeping legacy credential session");
                remove_after_collect(&marker, &path);
            }
            continue;
        }

        // Shared layout: <creds>/<provider>/<account>/.
        let Ok(accounts) = std::fs::read_dir(&path) else {
            continue;
        };
        for account in accounts.flatten() {
            let dir = account.path();
            let Some(marker) = read_marker(&dir).filter(|marker| marker.pid.is_none()) else {
                continue;
            };
            if live_leases(&dir, None).is_empty() {
                tracing::info!(
                    dir = %dir.display(), provider = %marker.provider, account = %marker.name,
                    "sweeping unused shared credential workspace"
                );
                remove_after_collect(&marker, &dir);
            }
        }
    }
}

/// A lease on one provider/account workspace. `finish()` (or Drop on early
/// errors) releases this process, collects refreshed credentials, and removes
/// the workspace only when no sibling sessions remain.
pub struct CredSession {
    dirs: Dirs,
    dir: PathBuf,
    provider: String,
    name: String,
    pid: u32,
    done: bool,
}

/// Attach this process to the account's shared credential workspace.
pub fn materialize(
    dirs: &Dirs,
    harness: &str,
    name: &str,
    pid: u32,
) -> Result<(CredSession, Vec<(String, String)>)> {
    let provider = isolated_provider(harness)
        .with_context(|| format!("harness '{harness}' has no isolated-credentials provider"))?;
    validate_account_name(name)?;
    let _lock = lock(dirs)?;
    let dir = creds_root(dirs).join(provider).join(name);

    let existing = read_marker(&dir).filter(|marker| {
        marker.pid.is_none() && marker.provider == provider && marker.name == name
    });
    let live = existing
        .as_ref()
        .map(|_| live_leases(&dir, Some(pid)))
        .unwrap_or_default();

    let marker = if let Some(marker) = existing.filter(|_| !live.is_empty()) {
        if marker.env.is_empty() {
            anyhow::bail!(
                "shared credential workspace {} has no environment",
                dir.display()
            );
        }
        marker
    } else {
        // No live user owns this tree. Collect any recoverable credentials,
        // then rebuild so global settings and subscription package overlays
        // are current for the new group of sessions.
        if let Some(marker) = read_marker(&dir) {
            remove_after_collect(&marker, &dir);
        } else if dir.exists() {
            std::fs::remove_dir_all(&dir)
                .with_context(|| format!("failed to reset creds dir {}", dir.display()))?;
        }
        if dir.exists() {
            anyhow::bail!(
                "could not refresh credential workspace {} after collection failed",
                dir.display()
            );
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
            let _ = std::fs::remove_dir_all(&dir);
            anyhow::bail!(
                "aciddog-subman materialize {provider} {name} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let value: serde_json::Value =
            serde_json::from_slice(&out.stdout).context("invalid materialize --json output")?;
        let env: BTreeMap<String, String> = value["env"]
            .as_object()
            .map(|object| {
                object
                    .iter()
                    .filter_map(|(key, value)| {
                        value.as_str().map(|value| (key.clone(), value.to_string()))
                    })
                    .collect()
            })
            .unwrap_or_default();
        if env.is_empty() {
            let _ = std::fs::remove_dir_all(&dir);
            anyhow::bail!("materialize output carried no env for {provider}/{name}");
        }
        let marker = Marker {
            provider: provider.to_string(),
            name: name.to_string(),
            pid: None,
            env,
        };
        if let Err(error) = write_marker(&dir, &marker) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(error);
        }
        marker
    };

    add_lease(&dir, pid)?;
    let env = marker.env.clone().into_iter().collect();
    Ok((
        CredSession {
            dirs: dirs.clone(),
            dir,
            provider: provider.to_string(),
            name: name.to_string(),
            pid,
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
        let Ok(_lock) = lock(&self.dirs) else {
            return;
        };
        if !self.dir.exists() {
            return;
        }

        // Collect while the shared tree still contains this process's latest
        // token. Sibling harnesses keep using the same files throughout.
        let collected = collect(&self.provider, &self.name, &self.dir);
        let _ = std::fs::remove_file(lease_path(&self.dir, self.pid));
        let live = live_leases(&self.dir, None);
        if live.is_empty()
            && collected
            && let Err(e) = std::fs::remove_dir_all(&self.dir)
        {
            tracing::warn!("failed to remove creds dir {}: {e}", self.dir.display());
        }
    }
}

impl Drop for CredSession {
    fn drop(&mut self) {
        self.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_names_are_safe_path_segments() {
        assert!(validate_account_name("work-main").is_ok());
        assert!(validate_account_name("../escape").is_err());
        assert!(validate_account_name("Work").is_err());
        assert!(validate_account_name("-flag").is_err());
        assert!(validate_account_name("two--dashes").is_err());
    }
}
