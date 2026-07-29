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
    /// Whether an applied swap has gone unconfirmed past its deadline and must
    /// be reverted. Split out from the timer so the rule is testable without
    /// a docker daemon: this decision is the entire auto-rollback guarantee,
    /// and it has to survive an updater restart (hence `deadline` being an
    /// absolute unix time on disk rather than an in-memory countdown).
    pub fn swap_expired(&self, now: u64) -> bool {
        self.pending.as_ref().is_some_and(|p| now > p.deadline)
    }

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

    /// `Staged` is a wire type: the bridge reads it out of `status` to record
    /// which image a swap is heading for, and the CLI and the web UI render it.
    /// None of them can see this struct, so a field rename here is a silent
    /// break on all three — it already cost the swap path its audit trail once.
    /// The bridge pins the same name from its side
    /// (`selfupdate::updater::tests::the_staged_candidate_is_read_by_the_name_the_updater_sends`).
    #[test]
    fn the_staged_record_keeps_the_field_names_its_consumers_read() {
        let staged = Staged {
            image_ref: "ghcr.io/wiltaylor/aciddog-web:abc1234".into(),
            repository: "ghcr.io/wiltaylor/aciddog-web".into(),
            pin: "abc1234".into(),
            digest: None,
            preflight_ok: true,
            preflight_report: "PASS bridge answers /api/health".into(),
            staged_at: 1,
            actor: "user".into(),
        };
        let wire = serde_json::to_value(&staged).unwrap();
        assert_eq!(wire["image_ref"], "ghcr.io/wiltaylor/aciddog-web:abc1234");
        assert_eq!(wire["preflight_ok"], true);
        assert_eq!(wire["pin"], "abc1234");
        // The bridge once looked for `ref`, and nothing ever sent it.
        assert!(wire.get("ref").is_none());
    }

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
    fn an_unconfirmed_swap_expires_at_its_deadline_and_survives_a_restart() {
        let temp = tempfile::tempdir().unwrap();
        let mut state = State::default();
        // Nothing pending is never expired — otherwise a quiet updater would
        // "roll back" a container nobody swapped.
        assert!(!state.swap_expired(u64::MAX));

        state.pending = Some(Pending {
            run: "up-1".into(),
            previous_repository: "ghcr.io/wiltaylor/aciddog-web".into(),
            previous_pin: "old".into(),
            repository: "ghcr.io/wiltaylor/aciddog-web".into(),
            pin: "new".into(),
            swapped_at: 100,
            deadline: 400,
            actor: "user".into(),
        });
        assert!(!state.swap_expired(400), "not expired at the deadline");
        assert!(state.swap_expired(401));

        // The whole point of persisting it: an updater restarted inside the
        // confirmation window still expires the swap on the original clock,
        // not on a countdown that started again.
        save(temp.path(), &state).unwrap();
        assert!(load(temp.path()).swap_expired(401));

        // Confirming clears it, so a confirmed image is never reverted.
        state.pending = None;
        assert!(!state.swap_expired(u64::MAX));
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
