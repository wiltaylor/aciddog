use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::dirs::{Dirs, ensure_private_dir};
use crate::provider::ProviderId;

/// Active-account pointers, `<data>/state.json`. Absent key = no active
/// account for that provider.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct State {
    #[serde(default = "one")]
    pub version: u32,
    #[serde(default)]
    pub active: BTreeMap<String, String>,
    /// Which global pi/omp credential entries subman wrote: harness →
    /// provider → account. An entry NOT recorded here belongs to the user's
    /// own login and is never overwritten by switch/sync fan-out.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub harness_entries: BTreeMap<String, BTreeMap<String, String>>,
}

fn one() -> u32 {
    1
}

/// Per-account metadata, `<data>/store/<provider>/<name>/meta.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meta {
    pub name: String,
    pub provider: String,
    pub created_at: String,
    pub last_used_at: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub plan: Option<String>,
    /// Models this subscription carries (agent-definition dropdowns feed
    /// from it). Empty = fall back to the provider's defaults; pre-models
    /// accounts migrate without a rewrite.
    #[serde(default)]
    pub models: Vec<String>,
    /// Harnesses this subscription is enabled for. Empty = home harness
    /// only (pre-multi-harness accounts migrate without a rewrite).
    #[serde(default)]
    pub harnesses: Vec<String>,
}

/// Holds an exclusive flock on `<data>/.lock` for the guard's lifetime.
/// Every mutation takes this — subman is invoked concurrently (bridge,
/// aciddog-run --subscription, the user's shell).
pub struct LockGuard {
    _file: std::fs::File,
}

pub fn lock(dirs: &Dirs) -> Result<LockGuard> {
    ensure_private_dir(&dirs.data)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dirs.lock_file())
        .with_context(|| format!("failed to open {}", dirs.lock_file().display()))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(std::io::Error::last_os_error()).context("failed to lock the account store");
    }
    Ok(LockGuard { _file: file })
}

/// Kebab-case, ≤64 chars. Mirrors the bridge's validation; structurally
/// excludes a leading `-` (option injection) and path separators.
pub fn validate_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !ok {
        anyhow::bail!("invalid account name '{name}' (lowercase kebab-case, max 64 chars)");
    }
    Ok(())
}

/// Model ids reach harness `--model` flags; keep them flag-safe.
pub fn validate_model(model: &str) -> Result<()> {
    let ok = !model.is_empty()
        && model.len() <= 128
        && !model.starts_with('-')
        && !model.chars().any(char::is_control)
        && !model.chars().any(char::is_whitespace);
    if !ok {
        anyhow::bail!(
            "invalid model '{model}' (non-empty, max 128 chars, no whitespace/control, no leading '-')"
        );
    }
    Ok(())
}

/// The account's model list, falling back to the provider defaults when the
/// stored list is empty.
pub fn effective_models(meta: &Meta) -> Vec<String> {
    if !meta.models.is_empty() {
        return meta.models.clone();
    }
    ProviderId::parse(&meta.provider)
        .map(|id| {
            crate::provider::default_models(id)
                .iter()
                .map(|s| s.to_string())
                .collect()
        })
        .unwrap_or_default()
}

/// The harnesses this account is enabled for, falling back to the
/// provider's home harness when the stored list is empty. Entries the
/// capability map no longer supports are dropped, so metas written before
/// a capability was withdrawn (copilot once rode in pi/omp) self-heal.
pub fn effective_harnesses(meta: &Meta) -> Vec<String> {
    let id = ProviderId::parse(&meta.provider);
    if !meta.harnesses.is_empty() {
        let supported = id.map(|id| id.harnesses()).unwrap_or(&[]);
        return meta
            .harnesses
            .iter()
            .filter(|h| supported.contains(&h.as_str()))
            .cloned()
            .collect();
    }
    id.and_then(|id| id.home_harness())
        .map(|h| vec![h.to_string()])
        .unwrap_or_default()
}

pub fn load_state(dirs: &Dirs) -> Result<State> {
    let path = dirs.state_file();
    if !path.exists() {
        return Ok(State {
            version: 1,
            active: BTreeMap::new(),
            harness_entries: BTreeMap::new(),
        });
    }
    let bytes =
        std::fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("failed to parse {}", path.display()))
}

pub fn save_state(dirs: &Dirs, state: &State) -> Result<()> {
    ensure_private_dir(&dirs.data)?;
    write_json_atomic(&dirs.state_file(), state)
}

pub fn active_name(state: &State, provider: ProviderId) -> Option<&str> {
    state.active.get(provider.name()).map(String::as_str)
}

pub fn meta_path(dirs: &Dirs, provider: ProviderId, name: &str) -> PathBuf {
    dirs.account_dir(provider.name(), name).join("meta.json")
}

pub fn files_dir(dirs: &Dirs, provider: ProviderId, name: &str) -> PathBuf {
    dirs.account_dir(provider.name(), name).join("files")
}

pub fn account_exists(dirs: &Dirs, provider: ProviderId, name: &str) -> bool {
    meta_path(dirs, provider, name).exists()
}

pub fn load_meta(dirs: &Dirs, provider: ProviderId, name: &str) -> Result<Meta> {
    let path = meta_path(dirs, provider, name);
    let bytes = std::fs::read(&path)
        .with_context(|| format!("no account '{name}' for provider {provider}"))?;
    serde_json::from_slice(&bytes).with_context(|| format!("failed to parse {}", path.display()))
}

pub fn save_meta(dirs: &Dirs, meta: &Meta) -> Result<()> {
    let provider = ProviderId::parse(&meta.provider)
        .ok_or_else(|| anyhow::anyhow!("bad provider in meta: {}", meta.provider))?;
    let path = meta_path(dirs, provider, &meta.name);
    ensure_private_dir(path.parent().unwrap())?;
    write_json_atomic(&path, meta)
}

/// All accounts, sorted by (provider, name); optionally one provider only.
pub fn list_accounts(dirs: &Dirs, provider: Option<ProviderId>) -> Result<Vec<Meta>> {
    let mut out = Vec::new();
    for id in ProviderId::ALL {
        if provider.is_some_and(|p| p != id) {
            continue;
        }
        let dir = dirs.store().join(id.name());
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for item in entries.flatten() {
            let meta_file = item.path().join("meta.json");
            let Ok(bytes) = std::fs::read(&meta_file) else {
                continue;
            };
            match serde_json::from_slice::<Meta>(&bytes) {
                Ok(meta) => out.push(meta),
                Err(_) => eprintln!(
                    "aciddog-subman: warning: skipping unreadable {}",
                    meta_file.display()
                ),
            }
        }
    }
    out.sort_by(|a, b| {
        (a.provider.as_str(), a.name.as_str()).cmp(&(b.provider.as_str(), b.name.as_str()))
    });
    Ok(out)
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

fn write_json_atomic<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(value)?)
        .with_context(|| format!("failed to write {}", tmp.display()))?;
    let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Copy `src` over `dst` atomically-per-file: write to a sibling tmp on the
/// destination filesystem, chmod 0600, rename. Parent dirs created 0700.
pub fn copy_file_private(src: &Path, dst: &Path) -> Result<()> {
    let bytes = std::fs::read(src).with_context(|| format!("failed to read {}", src.display()))?;
    if let Some(parent) = dst.parent() {
        ensure_private_dir(parent)?;
    }
    let tmp = tmp_sibling(dst);
    std::fs::write(&tmp, &bytes).with_context(|| format!("failed to write {}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, dst)?;
    Ok(())
}

/// Write raw bytes to a path with 0600 permissions (atomic tmp+rename).
pub fn write_private(dst: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = dst.parent() {
        ensure_private_dir(parent)?;
    }
    let tmp = tmp_sibling(dst);
    std::fs::write(&tmp, bytes).with_context(|| format!("failed to write {}", tmp.display()))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, dst)?;
    Ok(())
}

fn tmp_sibling(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".subman-tmp");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_validation() {
        for ok in ["work", "a", "my-acct-2", "x-1"] {
            assert!(validate_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "-x",
            "x-",
            "a--b",
            "Work",
            "a b",
            "a/b",
            "a.b",
            &"x".repeat(65),
        ] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn state_roundtrip() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dirs = Dirs {
            home: tmp.path().to_path_buf(),
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
        };
        let mut st = load_state(&dirs).unwrap();
        assert!(st.active.is_empty());
        st.active.insert("claude".into(), "work".into());
        save_state(&dirs, &st).unwrap();
        let st2 = load_state(&dirs).unwrap();
        assert_eq!(st2.active.get("claude").map(String::as_str), Some("work"));
        assert_eq!(st2.version, 1);
    }

    #[test]
    fn meta_roundtrip_and_list() {
        let tmp = tempfile::TempDir::new().unwrap();
        let dirs = Dirs {
            home: tmp.path().to_path_buf(),
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
        };
        let meta = Meta {
            name: "work".into(),
            provider: "claude".into(),
            models: Vec::new(),
            harnesses: Vec::new(),
            created_at: now_iso(),
            last_used_at: now_iso(),
            label: Some("me@example.com".into()),
            plan: Some("max".into()),
        };
        save_meta(&dirs, &meta).unwrap();
        let got = load_meta(&dirs, ProviderId::Claude, "work").unwrap();
        assert_eq!(got.label.as_deref(), Some("me@example.com"));
        let all = list_accounts(&dirs, None).unwrap();
        assert_eq!(all.len(), 1);
        assert!(
            list_accounts(&dirs, Some(ProviderId::Zai))
                .unwrap()
                .is_empty()
        );
    }
}
