//! Persisted updater state, on the sidecar's own volume.
//!
//! The pending-swap record is the part that must survive a restart. Without
//! it, an updater that is restarted inside the confirmation window forgets the
//! deadline — and the auto-rollback guarantee evaporates silently, which is
//! the worst possible way for a safety net to fail.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// A candidate that has been pulled and (per the bridge) preflighted.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Staged {
    /// The canonical reference, rebuilt from the parsed parts.
    pub image_ref: String,
    pub repository: String,
    /// The `ACIDDOG_IMAGE_TAG` value a swap would write.
    pub pin: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    pub preflight_ok: bool,
    #[serde(default)]
    pub preflight_report: String,
    pub staged_at: u64,
    #[serde(default)]
    pub actor: String,
}

/// A swap that has been applied but not yet confirmed by the new bridge.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pending {
    /// The bridge-side run id, echoed back so the run can be finished.
    #[serde(default)]
    pub run: String,
    pub previous_repository: String,
    pub previous_pin: String,
    pub repository: String,
    pub pin: String,
    pub swapped_at: u64,
    /// Unix seconds after which an unconfirmed swap is reverted.
    pub deadline: u64,
    #[serde(default)]
    pub actor: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct State {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub staged: Option<Staged>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<Pending>,
    /// What the pin was before the last applied swap — the rollback handle
    /// once a swap has been confirmed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_repository: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_pin: Option<String>,
    /// Newest first, capped.
    #[serde(default)]
    pub history: Vec<HistoryEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HistoryEntry {
    pub at: u64,
    /// `stage` | `swap` | `confirm` | `rollback`.
    pub action: String,
    pub actor: String,
    pub detail: String,
}

const MAX_HISTORY: usize = 100;

impl State {
    pub fn record(&mut self, action: &str, actor: &str, detail: impl Into<String>) {
        self.history.insert(
            0,
            HistoryEntry {
                at: now(),
                action: action.to_string(),
                actor: actor.to_string(),
                detail: detail.into(),
            },
        );
        self.history.truncate(MAX_HISTORY);
    }
}

pub fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn path(dir: &Path) -> PathBuf {
    dir.join("state.json")
}

pub fn load(dir: &Path) -> State {
    match std::fs::read_to_string(path(dir)) {
        Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
            tracing::warn!("state.json is unreadable ({e}) — starting from empty");
            State::default()
        }),
        Err(_) => State::default(),
    }
}

pub fn save(dir: &Path, state: &State) -> Result<(), String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
    let body = serde_json::to_string_pretty(state).map_err(|e| e.to_string())?;
    let tmp = dir.join(".state.json.tmp");
    std::fs::write(&tmp, body)
        .and_then(|()| std::fs::rename(&tmp, path(dir)))
        .map_err(|e| format!("write updater state: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pending_swap_survives_a_restart() {
        let temp = tempfile::tempdir().unwrap();
        let state = State {
            pending: Some(Pending {
                run: "up-1".into(),
                previous_repository: "ghcr.io/wiltaylor/aciddog-web".into(),
                previous_pin: "old".into(),
                repository: "ghcr.io/wiltaylor/aciddog-web".into(),
                pin: "new".into(),
                swapped_at: 100,
                deadline: 400,
                actor: "user".into(),
            }),
            ..State::default()
        };
        save(temp.path(), &state).unwrap();

        let reloaded = load(temp.path());
        let pending = reloaded.pending.expect("the deadline must survive");
        assert_eq!(pending.deadline, 400);
        assert_eq!(pending.run, "up-1");
    }

    #[test]
    fn a_corrupt_state_file_starts_empty_rather_than_crash_looping() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(path(temp.path()), "{not json").unwrap();
        assert!(load(temp.path()).pending.is_none());
    }

    #[test]
    fn history_is_newest_first_and_capped() {
        let mut state = State::default();
        for i in 0..(MAX_HISTORY + 10) {
            state.record("stage", "user", format!("entry {i}"));
        }
        assert_eq!(state.history.len(), MAX_HISTORY);
        assert_eq!(
            state.history[0].detail,
            format!("entry {}", MAX_HISTORY + 9)
        );
    }
}
