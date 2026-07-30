//! Shared subscription credential workspaces, backed by `aciddog-subman
//! materialize`/`sync`.
//!
//! Every live session using the same provider/account is pointed at one
//! `<runtime>/creds/<provider>/<account>/` tree holding one home-shaped
//! subtree per harness (`<ws>/claude/.claude/…`, `<ws>/pi/.pi/agent/…`).
//! Same-harness siblings literally share their subtree's credential files,
//! so a token refresh is visible to them immediately; cross-harness
//! propagation is `aciddog-subman sync` — freshest token wins — invoked by
//! a per-session file watcher (`SyncWatcher`) and on session exit.
//!
//! Per-process lease files (JSON: pid + harness) keep the workspace alive
//! while any session uses it. The last session out syncs refreshed
//! credentials into subman's persistent store and removes the runtime
//! workspace. A startup sweep prunes dead leases and performs the same
//! persist/remove recovery after crashes. Markers/workspaces written by
//! older binaries (single-harness root layout, `env` in the marker) keep
//! working for same-harness joins and are reclaimed via legacy `collect`.

use std::collections::BTreeMap;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use crate::dirs::{Dirs, ensure_private_dir};

const MARKER: &str = ".aciddog-session.json";
const LEASES: &str = ".aciddog-leases";
const LOCK: &str = ".lock";

fn subman_bin() -> String {
    std::env::var("ACIDDOG_RUN_SUBMAN_BIN").unwrap_or_else(|_| "aciddog-subman".into())
}

/// The subman providers whose subscriptions this harness can run under an
/// isolated, shared per-account workspace. Copilot stays 1:1 with its own
/// CLI (which has no config-dir env var and keeps the global
/// switch-at-spawn path). Mirrors aciddog-subman's provider::harnesses()
/// capability map.
pub fn isolated_providers(harness: &str) -> &'static [&'static str] {
    match harness {
        "claude" => &["claude"],
        "codex" => &["openai"],
        "pi" | "omp" => &["claude", "openai", "zai"],
        _ => &[],
    }
}

/// The provider whose *globally active* subman account a harness flips at
/// spawn instead of running under an isolated workspace — the complement of
/// [`isolated_providers`], and the sole owner of that mapping (used by
/// `select_subscription` in main.rs and by [`resolve_global_switch`]).
pub fn global_switch_provider(harness: &str) -> Option<&'static str> {
    match harness {
        "copilot" => Some("copilot"),
        _ => None,
    }
}

/// Resolve a `--subscription` spec on the global-switch path to
/// (provider, account) — [`resolve_subscription`]'s contract for the
/// harnesses that have no isolated providers. A qualified `provider/name` is
/// validated against the one provider the harness switches; a bare name takes
/// that provider.
///
/// Both forms are accepted because callers disagree: agent definitions saved
/// by the web UI always store the qualified form, while a hand-written
/// `--subscription main` is still legal. Resolving here means session metadata
/// reports the qualified `provider/name` on this path too, so consumers of
/// `sessions --json` (the web UI keys its per-account agent counts on that
/// string) never see a bare name.
pub fn resolve_global_switch(harness: &str, spec: &str) -> Result<(String, String)> {
    let provider = global_switch_provider(harness)
        .with_context(|| format!("--subscription is not supported for harness '{harness}'"))?;
    let name = match spec.split_once('/') {
        Some((named, name)) => {
            anyhow::ensure!(
                named == provider,
                "'{named}' subscriptions cannot run on harness '{harness}' \
                 (supported: {provider})"
            );
            name
        }
        None => spec,
    };
    validate_account_name(name)?;
    Ok((provider.to_string(), name.to_string()))
}

/// Resolve a `--subscription` spec to (provider, account). Qualified
/// `provider/name` is validated against the harness's capability list; a
/// bare name resolves through the single candidate provider, or — for
/// multi-provider harnesses (pi/omp) — via `subman list --json`, requiring
/// exactly one enabled match.
pub fn resolve_subscription(harness: &str, spec: &str) -> Result<(String, String)> {
    let providers = isolated_providers(harness);
    anyhow::ensure!(
        !providers.is_empty(),
        "harness '{harness}' has no isolated-credentials provider"
    );
    if let Some((provider, name)) = spec.split_once('/') {
        if !providers.contains(&provider) {
            anyhow::bail!(
                "'{provider}' subscriptions cannot run on harness '{harness}' (supported: {})",
                providers.join(", ")
            );
        }
        validate_account_name(name)?;
        return Ok((provider.to_string(), name.to_string()));
    }
    validate_account_name(spec)?;
    if providers.len() == 1 {
        return Ok((providers[0].to_string(), spec.to_string()));
    }

    let bin = subman_bin();
    let out = std::process::Command::new(&bin)
        .args(["list", "--json"])
        .output()
        .map_err(|e| {
            anyhow::anyhow!("failed to run '{bin}' (is aciddog-subman installed?): {e}")
        })?;
    if !out.status.success() {
        anyhow::bail!(
            "aciddog-subman list failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("invalid subman list --json output")?;
    let mut hits: Vec<String> = Vec::new();
    for row in value["accounts"].as_array().into_iter().flatten() {
        let provider = row["provider"].as_str().unwrap_or_default();
        if row["name"].as_str() != Some(spec) || !providers.contains(&provider) {
            continue;
        }
        let enabled = row["harnesses"]
            .as_array()
            .is_some_and(|list| list.iter().any(|h| h.as_str() == Some(harness)));
        if enabled {
            hits.push(provider.to_string());
        }
    }
    match hits.len() {
        0 => anyhow::bail!(
            "no subscription '{spec}' is enabled for harness '{harness}' (candidates: {}; \
             enable one with 'aciddog-subman harnesses <provider> {spec} --set {harness}')",
            providers.join(", ")
        ),
        1 => Ok((hits.remove(0), spec.to_string())),
        _ => anyhow::bail!(
            "subscription name '{spec}' is ambiguous for harness '{harness}'; qualify it: {}",
            hits.iter()
                .map(|p| format!("{p}/{spec}"))
                .collect::<Vec<_>>()
                .join(" | ")
        ),
    }
}

/// The provider id pi/omp key their credentials and models by. Mirrors
/// aciddog-subman's `harness::pi_provider_key` — keep the two in sync.
pub fn pi_provider_key(provider: &str) -> &'static str {
    match provider {
        "claude" => "anthropic",
        "openai" => "openai-codex",
        "zai" => "zai",
        _ => "",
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
    /// v1 single-harness layout: the exact environment returned by subman
    /// materialize. Empty on v2 markers — old binaries bail loudly on that
    /// instead of joining a workspace whose layout they don't understand.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    env: BTreeMap<String, String>,
    /// v2 layout: per-harness subtree environments.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    env_by_harness: BTreeMap<String, BTreeMap<String, String>>,
}

impl Marker {
    fn is_v2(&self) -> bool {
        !self.env_by_harness.is_empty()
    }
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

struct Lease {
    /// None on leases written by older binaries (bare-timestamp content) —
    /// they count against every harness, which safely blocks subtree
    /// rebuilds while keeping the workspace alive.
    harness: Option<String>,
}

/// Remove dead leases and return the remaining live owners. `own_pid` is
/// removed first because a PID-reused workspace cannot already belong to the
/// newly starting host process.
fn live_leases(dir: &Path, own_pid: Option<u32>) -> Vec<Lease> {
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
        if !pid_alive(pid) {
            let _ = std::fs::remove_file(item.path());
            continue;
        }
        let harness = std::fs::read(item.path())
            .ok()
            .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
            .and_then(|v| v["harness"].as_str().map(str::to_string));
        live.push(Lease { harness });
    }
    live
}

fn add_lease(dir: &Path, pid: u32, harness: &str) -> Result<()> {
    ensure_private_dir(&lease_dir(dir))?;
    let content = serde_json::json!({
        "harness": harness,
        "at": chrono::Utc::now().to_rfc3339(),
    });
    std::fs::write(lease_path(dir, pid), serde_json::to_vec(&content)?)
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

/// Persist the workspace's freshest token into the subman store (snapshot,
/// sibling subtrees, live copies where applicable). Returns false when the
/// shell-out failed — callers must then keep the workspace (it may hold the
/// only refreshed credential copy). `locked` = this process already holds
/// the creds-root flock (finish/sweep/rebuild); subman must not re-take it.
fn sync_ws(provider: &str, name: &str, dir: &Path, from: Option<&str>, locked: bool) -> bool {
    let mut cmd = std::process::Command::new(subman_bin());
    cmd.args(["sync", provider, name, "--dir"]).arg(dir);
    if let Some(from) = from {
        cmd.args(["--from", from]);
    }
    if locked {
        cmd.arg("--locked");
    }
    match cmd.output() {
        Ok(out) if out.status.success() => true,
        Ok(out) => {
            tracing::warn!(
                "aciddog-subman sync {provider} {name} failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
            false
        }
        Err(e) => {
            tracing::warn!("failed to run aciddog-subman sync: {e}");
            false
        }
    }
}

/// Persist a workspace's credentials (v1: collect, v2: sync), then remove
/// it. Kept on persist failure so a later sweep retries instead of silently
/// reverting the account.
fn remove_after_persist(marker: &Marker, dir: &Path) {
    let persisted = if marker.is_v2() {
        sync_ws(&marker.provider, &marker.name, dir, None, true)
    } else {
        collect(&marker.provider, &marker.name, dir)
    };
    if persisted && let Err(e) = std::fs::remove_dir_all(dir) {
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
                remove_after_persist(&marker, &path);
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
                remove_after_persist(&marker, &dir);
            }
        }
    }
}

/// Which workspace layout a session attached to — exit paths differ.
#[derive(Clone, Copy, PartialEq)]
enum Layout {
    /// Root-layout workspace created by an older binary; legacy collect.
    V1,
    /// Per-harness subtrees; freshest-wins sync.
    V2,
}

/// A lease on one provider/account workspace. `finish()` (or Drop on early
/// errors) releases this process, persists refreshed credentials, and
/// removes the workspace only when no sibling sessions remain.
pub struct CredSession {
    dirs: Dirs,
    dir: PathBuf,
    provider: String,
    name: String,
    harness: String,
    layout: Layout,
    pid: u32,
    done: bool,
}

/// Run `subman materialize --harness` into the shared workspace and return
/// the env map for this harness's subtree.
fn subman_materialize(
    provider: &str,
    name: &str,
    harness: &str,
    dir: &Path,
) -> Result<BTreeMap<String, String>> {
    let bin = subman_bin();
    let out = std::process::Command::new(&bin)
        .args([
            "materialize",
            provider,
            name,
            "--harness",
            harness,
            "--json",
            "--dir",
        ])
        .arg(dir)
        .output()
        .map_err(|e| {
            anyhow::anyhow!("failed to run '{bin}' (is aciddog-subman installed?): {e}")
        })?;
    if !out.status.success() {
        anyhow::bail!(
            "aciddog-subman materialize {provider} {name} --harness {harness} failed: {}",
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
        anyhow::bail!("materialize output carried no env for {provider}/{name} ({harness})");
    }
    Ok(env)
}

/// Attach this process to the account's shared credential workspace,
/// lazily materializing this harness's subtree.
pub fn materialize(
    dirs: &Dirs,
    harness: &str,
    provider: &str,
    name: &str,
    pid: u32,
) -> Result<(CredSession, Vec<(String, String)>)> {
    if !isolated_providers(harness).contains(&provider) {
        anyhow::bail!("harness '{harness}' cannot run {provider} subscriptions");
    }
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

    let (marker, layout) = match existing.filter(|_| !live.is_empty()) {
        None => {
            // No live user owns this tree. Persist any recoverable
            // credentials, then rebuild so global settings and subscription
            // package overlays are current for the new group of sessions.
            if let Some(marker) = read_marker(&dir) {
                remove_after_persist(&marker, &dir);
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
            let env = subman_materialize(provider, name, harness, &dir)?;
            let marker = Marker {
                provider: provider.to_string(),
                name: name.to_string(),
                pid: None,
                env: BTreeMap::new(),
                env_by_harness: BTreeMap::from([(harness.to_string(), env)]),
            };
            if let Err(error) = write_marker(&dir, &marker) {
                let _ = std::fs::remove_dir_all(&dir);
                return Err(error);
            }
            (marker, Layout::V2)
        }
        Some(mut marker) if marker.is_v2() => {
            let harness_live = live
                .iter()
                .any(|lease| lease.harness.as_deref() == Some(harness) || lease.harness.is_none());
            let subtree = dir.join(harness);
            if !marker.env_by_harness.contains_key(harness) || !subtree.exists() {
                // Lazy per-harness materialization into the live workspace.
                let env = subman_materialize(provider, name, harness, &dir)?;
                marker.env_by_harness.insert(harness.to_string(), env);
                write_marker(&dir, &marker)?;
            } else if !harness_live {
                // The subtree exists but all its sessions exited: persist
                // the freshest token, then rebuild it so global settings
                // and package overlays are current for the new session.
                sync_ws(provider, name, &dir, None, true);
                std::fs::remove_dir_all(&subtree).with_context(|| {
                    format!("failed to reset harness subtree {}", subtree.display())
                })?;
                let env = subman_materialize(provider, name, harness, &dir)?;
                marker.env_by_harness.insert(harness.to_string(), env);
                write_marker(&dir, &marker)?;
            }
            (marker, Layout::V2)
        }
        Some(marker) => {
            // v1 workspace with live sessions (created by an older binary).
            // Same-harness joins keep working; other harnesses can't be
            // added to a layout that has no subtrees.
            let expected_var = match harness {
                "claude" => "CLAUDE_CONFIG_DIR",
                "codex" => "CODEX_HOME",
                _ => "",
            };
            if expected_var.is_empty() || !marker.env.contains_key(expected_var) {
                anyhow::bail!(
                    "credential workspace {} was created by an older aciddog-run; \
                     stop those sessions first",
                    dir.display()
                );
            }
            (marker, Layout::V1)
        }
    };

    add_lease(&dir, pid, harness)?;
    let env: Vec<(String, String)> = match layout {
        Layout::V1 => marker.env.clone().into_iter().collect(),
        Layout::V2 => marker
            .env_by_harness
            .get(harness)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect(),
    };
    Ok((
        CredSession {
            dirs: dirs.clone(),
            dir,
            provider: provider.to_string(),
            name: name.to_string(),
            harness: harness.to_string(),
            layout,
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

        // Persist while the shared tree still contains this process's latest
        // token. Sibling sessions keep using the same files throughout.
        let persisted = match self.layout {
            Layout::V1 => collect(&self.provider, &self.name, &self.dir),
            Layout::V2 => sync_ws(
                &self.provider,
                &self.name,
                &self.dir,
                Some(&self.harness),
                true,
            ),
        };
        let _ = std::fs::remove_file(lease_path(&self.dir, self.pid));
        let live = live_leases(&self.dir, None);
        if live.is_empty()
            && persisted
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

/// Watches this session's own credential file(s) inside the shared
/// workspace and runs `subman sync` on changes, propagating token refreshes
/// to sibling harnesses without a restart. Dropped before `finish()` so no
/// sync spawns race the workspace removal (sync's marker re-check under the
/// creds lock covers stragglers anyway).
pub struct SyncWatcher {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    _watcher: notify::RecommendedWatcher,
}

impl Drop for SyncWatcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The workspace-relative dir to watch and the file names that count as
/// credential changes for a harness. Mirrors subman's subtree layout.
fn watch_spec(harness: &str) -> Option<(&'static str, &'static [&'static str])> {
    match harness {
        "claude" => Some(("claude/.claude", &[".credentials.json"])),
        "codex" => Some(("codex/.codex", &["auth.json"])),
        "pi" => Some(("pi/.pi/agent", &["auth.json"])),
        // omp's credentials live inside its sqlite db; WAL/SHM churn is
        // filtered downstream by sync's content comparison.
        "omp" => Some((
            "omp/.omp/agent",
            &["agent.db", "agent.db-wal", "agent.db-shm"],
        )),
        _ => None,
    }
}

pub fn spawn_watcher(session: &CredSession) -> Option<SyncWatcher> {
    use notify::Watcher as _;

    if session.layout == Layout::V1 {
        return None;
    }
    let (rel, files) = watch_spec(&session.harness)?;
    // Watch the parent dir, not the file: atomic tmp+rename replaces the
    // inode, which a file-level watch would silently lose.
    let watch_dir = session.dir.join(rel);

    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let Ok(event) = event else { return };
        let hit = event.paths.iter().any(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| files.contains(&name))
        });
        if hit {
            let _ = tx.send(());
        }
    })
    .map_err(|e| tracing::warn!("credential watcher unavailable: {e}"))
    .ok()?;
    watcher
        .watch(&watch_dir, notify::RecursiveMode::NonRecursive)
        .map_err(|e| tracing::warn!("failed to watch {}: {e}", watch_dir.display()))
        .ok()?;

    let stop = Arc::new(AtomicBool::new(false));
    let thread = {
        let stop = Arc::clone(&stop);
        let (provider, name, harness) = (
            session.provider.clone(),
            session.name.clone(),
            session.harness.clone(),
        );
        let dir = session.dir.clone();
        std::thread::spawn(move || {
            const QUIET: Duration = Duration::from_millis(500);
            const FLOOR: Duration = Duration::from_secs(2);
            let mut pending_since: Option<Instant> = None;
            let mut last_sync: Option<Instant> = None;
            loop {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                match rx.recv_timeout(Duration::from_millis(200)) {
                    Ok(()) => pending_since = Some(Instant::now()),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => return,
                }
                let Some(since) = pending_since else { continue };
                if since.elapsed() < QUIET || last_sync.is_some_and(|at| at.elapsed() < FLOOR) {
                    continue;
                }
                pending_since = None;
                last_sync = Some(Instant::now());
                sync_ws(&provider, &name, &dir, Some(&harness), false);
            }
        })
    };
    Some(SyncWatcher {
        stop,
        thread: Some(thread),
        _watcher: watcher,
    })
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

    #[test]
    fn qualified_subscription_specs_resolve_without_subman() {
        assert_eq!(
            resolve_subscription("claude", "work").unwrap(),
            ("claude".to_string(), "work".to_string())
        );
        assert_eq!(
            resolve_subscription("pi", "claude/work").unwrap(),
            ("claude".to_string(), "work".to_string())
        );
        assert_eq!(
            resolve_subscription("omp", "openai/main").unwrap(),
            ("openai".to_string(), "main".to_string())
        );
        // Copilot subscriptions stay 1:1 with the copilot harness.
        assert!(resolve_subscription("omp", "copilot/main").is_err());
        assert_eq!(
            resolve_subscription("pi", "zai/glm").unwrap(),
            ("zai".to_string(), "glm".to_string())
        );
        // Provider not valid for the harness.
        assert!(resolve_subscription("claude", "openai/work").is_err());
        // Injection-shaped names rejected in either form.
        assert!(resolve_subscription("pi", "claude/-x").is_err());
        assert!(resolve_subscription("copilot", "work").is_err());
    }

    #[test]
    fn global_switch_specs_resolve_to_the_qualified_pair() {
        // Both spellings land on the same pair: the web UI stores the
        // qualified ref, a hand-written `--subscription main` is still legal,
        // and session metadata must report `copilot/main` either way.
        assert_eq!(
            resolve_global_switch("copilot", "main").unwrap(),
            ("copilot".to_string(), "main".to_string())
        );
        assert_eq!(
            resolve_global_switch("copilot", "copilot/main").unwrap(),
            ("copilot".to_string(), "main".to_string())
        );
        // Another provider's subscription cannot run here.
        assert!(resolve_global_switch("copilot", "claude/main").is_err());
        // Injection-shaped names rejected in either form.
        assert!(resolve_global_switch("copilot", "../escape").is_err());
        assert!(resolve_global_switch("copilot", "copilot/Work").is_err());
        // Harnesses that isolate their credentials go through
        // resolve_subscription instead; this path refuses them.
        assert!(resolve_global_switch("claude", "work").is_err());
        assert!(resolve_global_switch("pi", "claude/work").is_err());
    }

    #[test]
    fn every_harness_has_exactly_one_credential_path() {
        // The two resolvers partition the subscription-capable harnesses: a
        // harness that isolates has no global switch and vice versa, which is
        // what run_host's branch relies on.
        for harness in ["claude", "codex", "pi", "omp", "copilot"] {
            assert_ne!(
                isolated_providers(harness).is_empty(),
                global_switch_provider(harness).is_none(),
                "harness '{harness}' has no single credential path"
            );
        }
    }
}
