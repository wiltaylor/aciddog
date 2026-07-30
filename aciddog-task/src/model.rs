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
    /// The web workspace this agent belongs to (shared by all of that
    /// workspace's boards). `None` for manually registered CLI agents,
    /// which stay assignable on any board.
    #[serde(default)]
    pub workspace: Option<String>,
    /// The ticket this instance was *spawned for*, recorded once at
    /// registration and never rewritten. Deliberately not the same thing as
    /// `Task::assignee`, which is cleared on release and reclaimed by
    /// whichever agent picks the ticket up next: this says what the instance
    /// exists to do, so its owner can be stopped when that ticket completes.
    /// `None` for definition mailboxes, chat/mail workers and CLI agents.
    #[serde(default)]
    pub task: Option<String>,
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

/// A kanban board belonging to a web workspace. A workspace can have many
/// boards (one flow each). The workspace's *default* board keeps
/// `id == workspace` (the pre-multi-board layout, and what CLI callers get
/// when they address a board by workspace id); extra boards get `b-…` ids.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Board {
    pub id: String,
    /// The web workspace this board belongs to.
    #[serde(default)]
    pub workspace: String,
    #[serde(default)]
    pub name: String,
    pub created_at: String,
}

/// The name a workspace's lazily-created default board gets.
pub const DEFAULT_BOARD_NAME: &str = "Main";

pub fn validate_board_name(name: &str) -> Result<(), String> {
    if name.trim().is_empty() || name.len() > 64 {
        return Err("board name must be 1-64 chars".into());
    }
    Ok(())
}

/// The column a card sits in IS its status. The rightmost column (highest
/// `order`) on a board is implicitly the *done* column: entering it completes
/// the task.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Column {
    pub id: String,
    /// The board this column belongs to.
    pub board: String,
    pub name: String,
    pub order: u32,
    /// What this stage means. Rendered into agent prompts so an agent knows
    /// when a card belongs here and where to hand it next.
    #[serde(default)]
    pub description: String,
    /// Column ids a card may move to from here. `None` = the order-adjacent
    /// columns; `Some([])` = a dead end.
    #[serde(default)]
    pub transitions: Option<Vec<String>>,
    /// Workspace agent-definition name a task takes on when it enters this
    /// column (an unbound column unassigns the card). Bound to this column
    /// id, so same-named columns on other boards keep their own agent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Workspace script-definition name run when a task enters this column.
    /// Mutually exclusive with `agent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// Optional WIP limit: a task entering the column (move, create,
    /// reassign) beyond this count waits in a queued state until a slot
    /// frees up. Tasks already present are never evicted by a lowered limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tasks: Option<u32>,
}

/// A column blueprint applied to newly created boards.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DefaultColumn {
    pub name: String,
    #[serde(default)]
    pub description: String,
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
    ChatLog {
        id: String,
    },
    /// References an entry in the owning task's `attachments`; the blob is
    /// stored once on the task. `name` is denormalised for display and is
    /// kept in sync on rename.
    File {
        id: String,
        name: String,
    },
}

/// A file attached to a task. Blob bytes live on disk in the daemon's data
/// dir (`attachments/<task-id>/<attachment-id>`); this is the metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Attachment {
    pub id: String,
    /// Display/CLI name, unique per task (case-insensitive).
    pub name: String,
    pub mime: String,
    pub size: u64,
    /// `"user"`, `"system"`, or an agent id.
    pub author: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    Freetext,
    SingleSelect,
    MultiSelect,
    Boolean,
}

impl QuestionKind {
    pub fn parse(s: &str) -> Result<Self, String> {
        match s {
            "freetext" => Ok(QuestionKind::Freetext),
            "single_select" => Ok(QuestionKind::SingleSelect),
            "multi_select" => Ok(QuestionKind::MultiSelect),
            "boolean" => Ok(QuestionKind::Boolean),
            other => Err(format!(
                "invalid question kind '{other}' (freetext | single_select | multi_select | boolean)"
            )),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestionAnswer {
    /// Chosen options: exactly one for single_select, one or more for
    /// multi_select, `["yes"]`/`["no"]` for boolean, empty for freetext.
    #[serde(default)]
    pub selected: Vec<String>,
    /// Free-text answer; optional for every kind, the answer itself for
    /// freetext questions.
    #[serde(default)]
    pub text: Option<String>,
    pub answered_at: String,
    pub author: String,
}

/// A structured question an agent puts on its card for the human. Unanswered
/// questions keep the card blocked.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskQuestion {
    pub id: String,
    pub prompt: String,
    pub kind: QuestionKind,
    /// Choices for the select kinds (empty otherwise).
    #[serde(default)]
    pub options: Vec<String>,
    #[serde(default)]
    pub answer: Option<QuestionAnswer>,
    /// Optional follow-up question the user sends back with their answer.
    #[serde(default)]
    pub follow_up: Option<String>,
    pub asked_at: String,
    /// The agent id that asked.
    pub author: String,
}

/// Why a card is paused awaiting human attention.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Blocked {
    pub reason: String,
    /// `"user"`, `"system"`, or an agent id.
    pub by: String,
    pub at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    /// The board this task lives on.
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
    /// Stable worktree/branch name reserved for this task when it targets a
    /// repository. The bridge creates the checkout lazily when work starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    /// Stable ids of tags belonging to this task's board.
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub worklog: Vec<WorklogEntry>,
    /// Files attached to this task (worklog `File` attachments reference
    /// these by id).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    /// Set while the card awaits human attention (manual remediation or
    /// unanswered questions).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blocked: Option<Blocked>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<TaskQuestion>,
    /// Set while the card waits for a WIP slot in its column; dequeued FIFO
    /// by this timestamp (ties by id). `None` = active.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub queued_at: Option<String>,
    /// Filed off the board while `Some`: hidden from the board snapshot and
    /// from default listings, never deleted. The card keeps its column,
    /// worklog, attachments, questions and `worktree` reservation —
    /// archiving is a view concern, not a lifecycle one. `Message::archived_at`
    /// is the precedent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
    /// Harness-native session id per agent definition that worked this
    /// task — spawns of the same definition resume that session instead of
    /// starting cold when the card comes back.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub agent_sessions: std::collections::BTreeMap<String, String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatStatus {
    Open,
    Closed,
}

/// A multi-agent conversation on a workspace. Chat is its own delivery
/// channel: each participant carries a read cursor over the thread and
/// instances poll `chat.pending`/`chat.ack`. Nothing here touches a mailbox,
/// so a definition needs no mailbox to take part and chat traffic never
/// queues behind the definition's mail or ticket work.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatSession {
    pub id: String,
    /// The web workspace this chat belongs to.
    pub workspace: String,
    pub title: String,
    /// Workspace agent-definition names participating in this chat.
    pub participants: Vec<String>,
    /// Participant name → id of the last chat message delivered to it.
    /// Absent = nothing delivered yet, so the whole thread is pending.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub delivered: std::collections::BTreeMap<String, String>,
    pub status: ChatStatus,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: String,
    /// The chat session this message belongs to.
    pub chat: String,
    /// `"user"` or a participant definition name.
    pub from: String,
    pub body: String,
    pub sent_at: String,
}

pub fn validate_chat_title(title: &str) -> Result<(), String> {
    if title.trim().is_empty() || title.len() > 128 {
        return Err("chat title must be 1-128 chars".into());
    }
    Ok(())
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
    /// Email-style subject; readers fall back to a body preview when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    pub body: String,
    /// Files carried by this message; blobs live at
    /// `attachments/<message-id>/<attachment-id>` beside `state.json`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Attachment>,
    pub sent_at: String,
    /// Unread while `None`.
    #[serde(default)]
    pub acked_at: Option<String>,
    /// Filed out of the inbox view while `Some`. Archiving implies ack.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archived_at: Option<String>,
}

pub fn validate_subject(subject: &str) -> Result<(), String> {
    let ok = !subject.trim().is_empty()
        && subject.len() <= 200
        && subject.chars().all(|c| !c.is_control());
    if !ok {
        return Err("subject must be 1-200 chars with no control characters".into());
    }
    Ok(())
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// `<prefix>-<12 hex chars>` from /dev/urandom: `t-` task, `a-` agent,
/// `b-` board, `c-` column, `m-` message, `f-` attachment, `ch-` chat,
/// `cm-` chat message.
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

/// Attachment names are ordinary filenames: structural safety only (no path
/// separators, no control characters, no leading `-` for option injection).
pub fn validate_attachment_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('-')
        && name != "."
        && name != ".."
        && name
            .chars()
            .all(|c| !c.is_control() && c != '/' && c != '\\');
    if !ok {
        return Err(format!(
            "invalid attachment name '{name}' (1-128 chars, no path separators or control characters, no leading '-')"
        ));
    }
    Ok(())
}

/// Best-effort MIME from the file extension; the uploader may override.
pub fn guess_mime(name: &str) -> &'static str {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        Some("md") | Some("markdown") => "text/markdown",
        Some("txt") | Some("log") => "text/plain",
        Some("csv") => "text/csv",
        Some("html") | Some("htm") => "text/html",
        Some("json") => "application/json",
        Some("yaml") | Some("yml") => "application/yaml",
        Some("toml") => "text/plain",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// Whether the CLI can print this attachment straight to stdout.
pub fn mime_is_text(mime: &str) -> bool {
    mime.starts_with("text/")
        || mime == "application/json"
        || mime == "application/yaml"
        || mime.ends_with("+json")
        || mime.ends_with("+xml")
}

/// Default-columns blueprint seeded into fresh daemon state. The rightmost
/// entry is the board's done column.
pub fn default_column_seed() -> Vec<DefaultColumn> {
    let col = |name: &str, description: &str| DefaultColumn {
        name: name.into(),
        description: description.into(),
    };
    vec![
        col(
            "Backlog",
            "Unrefined ideas and requests not yet ready to work.",
        ),
        col("Ready", "Refined and ready to be picked up."),
        col("In Progress", "Actively being worked on."),
        col("Review", "Work finished, awaiting review."),
        col(
            "Done",
            "Completed work — entering this column completes the card.",
        ),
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
        // The rightmost column is the done column by position.
        assert_eq!(seed.last().unwrap().name, "Done");
        assert!(seed.iter().all(|c| !c.description.is_empty()));
    }

    #[test]
    fn wire_shapes_are_snake_case() {
        let agent = Agent {
            id: "a-1".into(),
            name: "dev".into(),
            definition: None,
            mailbox_status: None,
            workspace: Some("ws1".into()),
            task: Some("t-1".into()),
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
        assert_eq!(v["task"], "t-1");
        assert_eq!(v["status"], "online");
        assert_eq!(v["run_pid"], 42);
        // Records written before the field existed still load.
        let mut older = v.clone();
        older.as_object_mut().unwrap().remove("task");
        assert_eq!(
            serde_json::from_value::<Agent>(older).unwrap().task,
            None,
            "an agent persisted without 'task' must deserialize"
        );

        let col = Column {
            id: "c-1".into(),
            board: "ws1".into(),
            name: "In Progress".into(),
            order: 2,
            description: "Actively being worked on.".into(),
            transitions: Some(vec!["c-2".into()]),
            agent: None,
            script: None,
            max_tasks: None,
        };
        let v = serde_json::to_value(&col).unwrap();
        assert_eq!(v["board"], "ws1");
        assert_eq!(v["description"], "Actively being worked on.");
        assert_eq!(v["transitions"][0], "c-2");

        let q = TaskQuestion {
            id: "q-1".into(),
            prompt: "Which db?".into(),
            kind: QuestionKind::SingleSelect,
            options: vec!["sqlite".into(), "postgres".into()],
            answer: Some(QuestionAnswer {
                selected: vec!["sqlite".into()],
                text: None,
                answered_at: now_iso(),
                author: ACTOR_USER.into(),
            }),
            follow_up: None,
            asked_at: now_iso(),
            author: "a-1".into(),
        };
        let v = serde_json::to_value(&q).unwrap();
        assert_eq!(v["kind"], "single_select");
        assert_eq!(v["answer"]["selected"][0], "sqlite");

        assert_eq!(QuestionKind::parse("boolean"), Ok(QuestionKind::Boolean));
        assert_eq!(
            QuestionKind::parse("multi_select"),
            Ok(QuestionKind::MultiSelect)
        );
        assert!(QuestionKind::parse("status").is_err());

        let att = Attachment {
            id: "f-1".into(),
            name: "diagram.png".into(),
            mime: "image/png".into(),
            size: 1234,
            author: ACTOR_USER.into(),
            created_at: now_iso(),
            updated_at: now_iso(),
        };
        let v = serde_json::to_value(&att).unwrap();
        assert_eq!(v["name"], "diagram.png");
        assert_eq!(v["mime"], "image/png");
        assert_eq!(v["size"], 1234);

        let wa = WorklogAttachment::File {
            id: "f-1".into(),
            name: "diagram.png".into(),
        };
        let v = serde_json::to_value(&wa).unwrap();
        assert_eq!(v["kind"], "file");
        assert_eq!(v["id"], "f-1");
        assert_eq!(v["name"], "diagram.png");

        let msg = Message {
            id: "m-1".into(),
            from: ACTOR_USER.into(),
            to: "a-1".into(),
            task: None,
            subject: None,
            body: "hi".into(),
            attachments: vec![],
            sent_at: now_iso(),
            acked_at: None,
            archived_at: None,
        };
        let v = serde_json::to_value(&msg).unwrap();
        // Optional email fields are omitted, not null, when unset.
        assert!(v.get("subject").is_none());
        assert!(v.get("attachments").is_none());
        assert!(v.get("archived_at").is_none());
        // Old on-disk messages (no new fields) still deserialize.
        let old: Message = serde_json::from_str(
            r#"{"id":"m-2","from":"user","to":"a-1","body":"x","sent_at":"t"}"#,
        )
        .unwrap();
        assert!(old.subject.is_none() && old.attachments.is_empty() && old.archived_at.is_none());
    }

    #[test]
    fn task_archived_at_is_omitted_when_unset_and_defaults_on_load() {
        let task = Task {
            id: "t-1".into(),
            board: "ws1".into(),
            parent: None,
            title: "hello".into(),
            description: String::new(),
            column: "c-1".into(),
            assignee: None,
            repository: None,
            worktree: None,
            tags: vec![],
            worklog: vec![],
            attachments: vec![],
            blocked: None,
            questions: vec![],
            queued_at: None,
            archived_at: None,
            agent_sessions: Default::default(),
            created_at: now_iso(),
            updated_at: now_iso(),
        };
        let v = serde_json::to_value(&task).unwrap();
        assert!(v.get("archived_at").is_none(), "{v}");
        // Old on-disk tasks carry no `archived_at`; they load as active.
        let old: Task = serde_json::from_str(
            r#"{"id":"t-2","board":"ws1","title":"x","column":"c-1",
                "created_at":"t","updated_at":"t"}"#,
        )
        .unwrap();
        assert!(old.archived_at.is_none());
        let archived = Task {
            archived_at: Some("2026-07-30T00:00:00Z".into()),
            ..task
        };
        assert_eq!(
            serde_json::to_value(&archived).unwrap()["archived_at"],
            "2026-07-30T00:00:00Z"
        );
    }

    #[test]
    fn subject_validation() {
        assert!(validate_subject("Build failed on main").is_ok());
        for bad in ["", "  ", "a\nb", &"x".repeat(201)] {
            assert!(validate_subject(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn attachment_name_validation() {
        for ok in ["a.png", "Notes.md", "with space.txt", "no-ext", ".hidden"] {
            assert!(validate_attachment_name(ok).is_ok(), "{ok}");
        }
        for bad in ["", "-x", "a/b", "a\\b", ".", "..", "a\nb", &"x".repeat(129)] {
            assert!(validate_attachment_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn mime_helpers() {
        assert_eq!(guess_mime("shot.PNG"), "image/png");
        assert_eq!(guess_mime("notes.md"), "text/markdown");
        assert_eq!(guess_mime("data.json"), "application/json");
        assert_eq!(guess_mime("blob.bin"), "application/octet-stream");
        assert_eq!(guess_mime("no-extension"), "application/octet-stream");
        assert!(mime_is_text("text/plain"));
        assert!(mime_is_text("application/json"));
        assert!(mime_is_text("image/svg+xml"));
        assert!(!mime_is_text("image/png"));
        assert!(!mime_is_text("application/pdf"));
    }
}
