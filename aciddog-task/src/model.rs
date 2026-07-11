use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Actor strings used in `from`/`to`/`author` fields on the wire:
/// `"user"`, `"system"`, or an agent id (`a-…`). Agent ids are prefixed so the
/// three are unambiguous in one string field.
pub const ACTOR_USER: &str = "user";
pub const ACTOR_SYSTEM: &str = "system";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentKind {
    Persistent,
    Ephemeral,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Offline,
    Online,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    pub kind: AgentKind,
    pub status: AgentStatus,
    /// Ephemeral only: the template this instance was spawned from.
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub harness: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// The aciddog-run session wrapping this agent, reported on register.
    #[serde(default)]
    pub run_pid: Option<u32>,
    #[serde(default)]
    pub run_socket: Option<String>,
    /// Live aciddog-run state (idle|working|blocked|waiting_subagents|error),
    /// mirrored by the daemon's monitor.
    #[serde(default)]
    pub run_state: Option<String>,
    /// Ephemeral only: pid of the detached `aciddog-run` process the daemon spawned.
    #[serde(default)]
    pub spawned_pid: Option<u32>,
    /// Ephemeral only: set once the crash path has respawned this assignment.
    #[serde(default)]
    pub respawned: bool,
    pub registered_at: String,
    pub last_seen_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentTemplate {
    pub id: String,
    pub name: String,
    pub harness: String,
    /// Working directory for spawned sessions.
    pub cwd: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    /// Delivered to the new agent's mailbox on spawn.
    #[serde(default)]
    pub boot_message: Option<String>,
    #[serde(default)]
    pub restart_on_crash: bool,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Column {
    pub id: String,
    pub name: String,
    pub order: u32,
    /// Columns tasks here may move to. Empty = no moves out.
    #[serde(default)]
    pub transitions_to: Vec<String>,
    /// Entering this column completes the task (tears down an ephemeral assignee).
    #[serde(default)]
    pub terminal: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorklogEntry {
    pub at: String,
    /// `"user"`, `"system"`, or an agent id.
    pub author: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    /// Subtask nesting by parent pointer.
    #[serde(default)]
    pub parent: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub column: String,
    /// Assigned agent id.
    #[serde(default)]
    pub assignee: Option<String>,
    /// Set when the assignee was spawned from a template.
    #[serde(default)]
    pub origin_template: Option<String>,
    #[serde(default)]
    pub worklog: Vec<WorklogEntry>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Message {
    pub id: String,
    /// `"user"`, `"system"`, or an agent id.
    pub from: String,
    /// `"user"` or an agent id.
    pub to: String,
    #[serde(default)]
    pub task: Option<String>,
    pub body: String,
    pub sent_at: String,
    /// Unread while `None`.
    #[serde(default)]
    pub acked_at: Option<String>,
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// `<prefix>-<12 hex chars>` from /dev/urandom: `t-` task, `a-` agent,
/// `tpl-` template, `c-` column, `m-` message.
pub fn gen_id(prefix: &str) -> String {
    use std::io::Read;
    let mut buf = [0u8; 6];
    // /dev/urandom always exists on the platforms we support; fall back to a
    // clock-derived value rather than panicking if it somehow doesn't.
    let ok = std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_ok();
    if !ok {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.subsec_nanos() as u64 ^ d.as_secs())
            .unwrap_or(0);
        buf.copy_from_slice(&nanos.to_le_bytes()[..6]);
    }
    let hex: String = buf.iter().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}-{hex}")
}

/// Kebab-case, ≤64 chars. Mirrors subman's validation; structurally excludes a
/// leading `-` (option injection) and path separators.
pub fn validate_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--")
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    if !ok {
        return Err(format!(
            "invalid name '{name}' (lowercase kebab-case, max 64 chars)"
        ));
    }
    Ok(())
}

/// Enforce the board's transition rules. Moving a task to its own column is a
/// no-op and always allowed.
pub fn can_move(columns: &[Column], from: &str, to: &str) -> Result<(), String> {
    if from == to {
        return Ok(());
    }
    let from_col = columns
        .iter()
        .find(|c| c.id == from)
        .ok_or_else(|| format!("unknown column '{from}'"))?;
    if !columns.iter().any(|c| c.id == to) {
        return Err(format!("unknown column '{to}'"));
    }
    if !from_col.transitions_to.iter().any(|t| t == to) {
        return Err(format!(
            "transition not allowed: '{}' does not allow moves to '{to}'",
            from_col.name
        ));
    }
    Ok(())
}

/// Default board seeded on first run.
pub fn default_board() -> Vec<Column> {
    let col = |id: &str, name: &str, order: u32, to: &[&str], terminal: bool| Column {
        id: id.into(),
        name: name.into(),
        order,
        transitions_to: to.iter().map(|s| s.to_string()).collect(),
        terminal,
    };
    vec![
        col("c-backlog", "Backlog", 0, &["c-ready"], false),
        col(
            "c-ready",
            "Ready",
            1,
            &["c-in-progress", "c-backlog"],
            false,
        ),
        col(
            "c-in-progress",
            "In Progress",
            2,
            &["c-review", "c-ready"],
            false,
        ),
        col("c-review", "Review", 3, &["c-done", "c-in-progress"], false),
        col("c-done", "Done", 4, &[], true),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_have_prefix_and_are_unique() {
        let a = gen_id("t");
        let b = gen_id("t");
        assert!(a.starts_with("t-") && a.len() == 14, "{a}");
        assert_ne!(a, b);
    }

    #[test]
    fn name_validation() {
        for ok in ["work", "a", "my-agent-2", "x-1"] {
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
            &"x".repeat(65),
        ] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn default_board_transitions() {
        let cols = default_board();
        // Forward path.
        assert!(can_move(&cols, "c-backlog", "c-ready").is_ok());
        assert!(can_move(&cols, "c-ready", "c-in-progress").is_ok());
        assert!(can_move(&cols, "c-in-progress", "c-review").is_ok());
        assert!(can_move(&cols, "c-review", "c-done").is_ok());
        // Backward steps that are allowed.
        assert!(can_move(&cols, "c-review", "c-in-progress").is_ok());
        // Skips and exits from terminal are rejected.
        assert!(can_move(&cols, "c-backlog", "c-done").is_err());
        assert!(can_move(&cols, "c-done", "c-backlog").is_err());
        // Same column is a no-op.
        assert!(can_move(&cols, "c-done", "c-done").is_ok());
        // Unknown columns are rejected.
        assert!(can_move(&cols, "c-nope", "c-done").is_err());
        assert!(can_move(&cols, "c-backlog", "c-nope").is_err());
        // Exactly one terminal column.
        assert_eq!(cols.iter().filter(|c| c.terminal).count(), 1);
    }

    #[test]
    fn wire_shapes_are_snake_case() {
        let agent = Agent {
            id: "a-1".into(),
            name: "dev".into(),
            kind: AgentKind::Ephemeral,
            status: AgentStatus::Online,
            template: Some("tpl-1".into()),
            harness: Some("claude".into()),
            cwd: None,
            run_pid: Some(42),
            run_socket: None,
            run_state: Some("idle".into()),
            spawned_pid: None,
            respawned: false,
            registered_at: now_iso(),
            last_seen_at: now_iso(),
        };
        let v = serde_json::to_value(&agent).unwrap();
        assert_eq!(v["kind"], "ephemeral");
        assert_eq!(v["status"], "online");
        assert_eq!(v["run_pid"], 42);
    }
}
