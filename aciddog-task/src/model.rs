use serde::{Deserialize, Serialize};

/// Actor strings used in `from`/`to`/`author` fields on the wire:
/// `"user"`, `"system"`, or an agent id (`a-…`). Agent ids are prefixed so the
/// three are unambiguous in one string field.
pub const ACTOR_USER: &str = "user";
pub const ACTOR_SYSTEM: &str = "system";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Offline,
    Online,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailboxStatus {
    Active,
    Archived,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Agent {
    pub id: String,
    pub name: String,
    /// Workspace agent-definition name for task-launched instances.
    #[serde(default)]
    pub definition: Option<String>,
    /// Present for the stable mailbox owned by a workspace agent definition.
    /// Ticket-specific and ad-hoc runtime agents leave this unset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mailbox_status: Option<MailboxStatus>,
    /// The web workspace (== board id) this agent belongs to. `None` for
    /// manually registered CLI agents, which stay assignable on any board.
    #[serde(default)]
    pub workspace: Option<String>,
    pub status: AgentStatus,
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
    pub registered_at: String,
    pub last_seen_at: String,
}

/// One kanban board per web workspace; the id IS the workspace id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Board {
    pub id: String,
    pub created_at: String,
}

/// The core workflow status a column maps to. Custom column names stay purely
/// cosmetic for agent automation: entering a `done` column completes the task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ColumnStatus {
    Todo,
    InProgress,
    Done,
}

impl ColumnStatus {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "todo" => Ok(ColumnStatus::Todo),
            "in_progress" => Ok(ColumnStatus::InProgress),
            "done" => Ok(ColumnStatus::Done),
            other => Err(format!(
                "invalid status '{other}' (todo | in_progress | done)"
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Column {
    pub id: String,
    /// The board (workspace) this column belongs to.
    pub board: String,
    pub name: String,
    pub order: u32,
    pub status: ColumnStatus,
}

/// A column blueprint applied to newly created boards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DefaultColumn {
    pub name: String,
    pub status: ColumnStatus,
}

/// A colored label available to tasks on one workspace board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tag {
    pub id: String,
    pub board: String,
    pub name: String,
    pub color: String,
}

/// A tag blueprint copied into newly created boards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DefaultTag {
    pub name: String,
    pub color: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorklogEntry {
    pub at: String,
    /// `"user"`, `"system"`, or an agent id.
    pub author: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachment: Option<WorklogAttachment>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum WorklogAttachment {
    ChatLog { id: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    /// The board (workspace) this task lives on.
    pub board: String,
    /// Subtask nesting by parent pointer (same board only).
    #[serde(default)]
    pub parent: Option<String>,
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub column: String,
    /// Assigned agent id.
    #[serde(default)]
    pub assignee: Option<String>,
    /// Workspace repo name from workspace.wcl. The daemon reconciles this
    /// against names supplied by the web bridge.
    #[serde(default)]
    pub repository: Option<String>,
    /// Stable ids of tags belonging to this task's board.
    #[serde(default)]
    pub tags: Vec<String>,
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
/// `c-` column, `m-` message.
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

/// Board ids are web workspace ids (`ws3`, store slugs, …) — not kebab-cased,
/// so only structural safety is enforced.
pub fn validate_board_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('-')
        && id.chars().all(|c| !c.is_control());
    if !ok {
        return Err(format!(
            "invalid board id '{id}' (1-128 chars, no control characters, no leading '-')"
        ));
    }
    Ok(())
}

/// Default-columns blueprint seeded into fresh daemon state.
pub fn default_column_seed() -> Vec<DefaultColumn> {
    let col = |name: &str, status: ColumnStatus| DefaultColumn {
        name: name.into(),
        status,
    };
    vec![
        col("Backlog", ColumnStatus::Todo),
        col("Ready", ColumnStatus::Todo),
        col("In Progress", ColumnStatus::InProgress),
        col("Review", ColumnStatus::InProgress),
        col("Done", ColumnStatus::Done),
    ]
}

pub fn default_tag_seed() -> Vec<DefaultTag> {
    Vec::new()
}

/// Deliberately constrained so tag chips remain legible in both themes.
pub const TAG_COLORS: &[&str] = &[
    "slate", "blue", "cyan", "green", "amber", "orange", "red", "pink", "violet",
];

pub fn validate_tag(name: &str, color: &str) -> Result<(), String> {
    if name.trim().is_empty() || name.len() > 32 {
        return Err("tag name must be 1-32 chars".into());
    }
    if !TAG_COLORS.contains(&color) {
        return Err(format!("invalid tag color '{color}'"));
    }
    Ok(())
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
    fn board_id_validation() {
        for ok in ["ws1", "my workspace", "a-b_c.d", &"x".repeat(128)] {
            assert!(validate_board_id(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-x", "a\nb", "a\tb", &"x".repeat(129)] {
            assert!(validate_board_id(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn default_seed_shape() {
        let seed = default_column_seed();
        assert_eq!(seed.len(), 5);
        assert_eq!(seed[0].name, "Backlog");
        assert_eq!(
            seed.iter()
                .filter(|c| c.status == ColumnStatus::Done)
                .count(),
            1
        );
    }

    #[test]
    fn wire_shapes_are_snake_case() {
        let agent = Agent {
            id: "a-1".into(),
            name: "dev".into(),
            definition: None,
            mailbox_status: None,
            workspace: Some("ws1".into()),
            status: AgentStatus::Online,
            harness: Some("claude".into()),
            cwd: None,
            run_pid: Some(42),
            run_socket: None,
            run_state: Some("idle".into()),
            registered_at: now_iso(),
            last_seen_at: now_iso(),
        };
        let v = serde_json::to_value(&agent).unwrap();
        assert_eq!(v["workspace"], "ws1");
        assert_eq!(v["status"], "online");
        assert_eq!(v["run_pid"], 42);

        let col = Column {
            id: "c-1".into(),
            board: "ws1".into(),
            name: "In Progress".into(),
            order: 2,
            status: ColumnStatus::InProgress,
        };
        let v = serde_json::to_value(&col).unwrap();
        assert_eq!(v["board"], "ws1");
        assert_eq!(v["status"], "in_progress");

        assert_eq!(ColumnStatus::parse("done"), Ok(ColumnStatus::Done));
        assert!(ColumnStatus::parse("terminal").is_err());
    }
}
