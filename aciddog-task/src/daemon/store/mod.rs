mod agents;
mod attachments;
mod boards;
mod chat;
mod columns;
mod mail;
mod migrate;
mod tags;
mod tasks;

#[cfg(test)]
mod tests;

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::dirs::ensure_private_dir;
use crate::model::{
    Agent, Board, ChatMessage, ChatSession, Column, DefaultColumn, DefaultTag, Message, Tag, Task,
    default_column_seed, default_tag_seed,
};

use migrate::{STATE_VERSION, migrate};

pub use agents::{RegisterAgentForTaskParams, RegisterAgentParams};
pub use attachments::{MAX_ATTACHMENT_BYTES, NewAttachment};
pub use columns::{CreateColumnParams, UpdateColumnParams};
pub use mail::NewMessage;
pub use tasks::CreateTaskParams;

/// The entire persisted document. One file, one atomic write per mutation:
/// the daemon is the sole writer and the boards are human-scale.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    /// Monotonic change counter; every event carries the seq it produced.
    pub seq: u64,
    /// Kanban boards. Each belongs to a workspace; the workspace's default
    /// board (id == workspace) is created lazily by `board.get`, extra
    /// boards explicitly by `board.create`.
    pub boards: Vec<Board>,
    /// Column blueprint copied into newly created boards.
    pub default_columns: Vec<DefaultColumn>,
    #[serde(default = "default_tag_seed")]
    pub default_tags: Vec<DefaultTag>,
    pub columns: Vec<Column>,
    #[serde(default)]
    pub tags: Vec<Tag>,
    pub agents: Vec<Agent>,
    pub tasks: Vec<Task>,
    pub messages: Vec<Message>,
    /// Multi-agent chat sessions and their messages (v5).
    #[serde(default)]
    pub chats: Vec<ChatSession>,
    #[serde(default)]
    pub chat_messages: Vec<ChatMessage>,
}

impl Default for State {
    fn default() -> Self {
        State {
            version: STATE_VERSION,
            seq: 0,
            boards: Vec::new(),
            default_columns: default_column_seed(),
            default_tags: default_tag_seed(),
            columns: Vec::new(),
            tags: Vec::new(),
            agents: Vec::new(),
            tasks: Vec::new(),
            messages: Vec::new(),
            chats: Vec::new(),
            chat_messages: Vec::new(),
        }
    }
}

/// A change notification broadcast to `subscribe` clients.
#[derive(Debug, Clone, Serialize)]
pub struct Event {
    pub seq: u64,
    pub kind: String,
    pub payload: Value,
}

/// One question's answer as submitted by the user (`task.question.answer`).
#[derive(Debug, Clone, Deserialize)]
pub struct AnswerInput {
    /// The question id being answered.
    pub question: String,
    #[serde(default)]
    pub selected: Vec<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub follow_up: Option<String>,
}

#[derive(Debug)]
pub enum StoreError {
    NotFound(String),
    Invalid(String),
    Conflict(String),
    Io(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::NotFound(m)
            | StoreError::Invalid(m)
            | StoreError::Conflict(m)
            | StoreError::Io(m) => write!(f, "{m}"),
        }
    }
}

type Result<T> = std::result::Result<T, StoreError>;

fn invalid(msg: impl Into<String>) -> StoreError {
    StoreError::Invalid(msg.into())
}

fn not_found(msg: impl Into<String>) -> StoreError {
    StoreError::NotFound(msg.into())
}

pub struct Store {
    state: State,
    path: PathBuf,
    /// Events emitted by the current mutation, drained by `commit`.
    pending: Vec<Event>,
}

impl Store {
    /// Load `state.json`. A file that fails to parse or carries a different
    /// version is renamed to `state.json.bak` and replaced with fresh state —
    /// pre-release format changes never brick the daemon.
    pub fn load_or_init(path: &Path) -> anyhow::Result<Store> {
        let state = match std::fs::read(path) {
            Ok(bytes) => match serde_json::from_slice::<State>(&bytes).map(migrate) {
                Ok(s) if s.version == STATE_VERSION => s,
                parsed => {
                    let why = match parsed {
                        Ok(s) => format!("version {} != {STATE_VERSION}", s.version),
                        Err(e) => format!("parse error: {e}"),
                    };
                    let bak = path.with_extension("json.bak");
                    std::fs::rename(path, &bak)?;
                    eprintln!(
                        "aciddog-task: incompatible {} ({why}); moved to {} and starting fresh",
                        path.display(),
                        bak.display()
                    );
                    State::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Store {
            state,
            path: path.to_path_buf(),
            pending: Vec::new(),
        })
    }

    pub fn seq(&self) -> u64 {
        self.state.seq
    }

    /// Persist and hand back the events of the mutation that just ran.
    /// Call once per RPC mutation, while still holding the store lock.
    pub fn commit(&mut self) -> Result<Vec<Event>> {
        if !self.pending.is_empty() {
            self.save().map_err(|e| StoreError::Io(e.to_string()))?;
        }
        Ok(std::mem::take(&mut self.pending))
    }

    /// Discard uncommitted events after a failed mutation.
    pub fn rollback_pending(&mut self) {
        self.pending.clear();
    }

    fn save(&self) -> anyhow::Result<()> {
        if let Some(parent) = self.path.parent() {
            ensure_private_dir(parent)?;
        }
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(&self.state)?)?;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        std::fs::rename(&tmp, &self.path)?;
        Ok(())
    }

    fn emit(&mut self, kind: &str, payload: Value) {
        self.state.seq += 1;
        self.pending.push(Event {
            seq: self.state.seq,
            kind: kind.to_string(),
            payload,
        });
    }

    // ----- lookups ---------------------------------------------------------

    pub fn agent(&self, id: &str) -> Option<&Agent> {
        self.state.agents.iter().find(|a| a.id == id)
    }

    /// Resolve an agent by id or unique name. Names can collide across
    /// workspaces, so an ambiguous name is a Conflict, not a pick.
    pub fn resolve_agent(&self, key: &str) -> Result<&Agent> {
        if let Some(a) = self.state.agents.iter().find(|a| a.id == key) {
            return Ok(a);
        }
        let mut by_name = self.state.agents.iter().filter(|a| a.name == key);
        match (by_name.next(), by_name.next()) {
            (Some(a), None) => Ok(a),
            (Some(_), Some(_)) => Err(StoreError::Conflict(format!(
                "ambiguous agent name '{key}'; use its id"
            ))),
            _ => Err(not_found(format!("no agent '{key}'"))),
        }
    }

    pub fn board_exists(&self, id: &str) -> bool {
        self.state.boards.iter().any(|b| b.id == id)
    }

    /// Resolve a column within a board by id or case-insensitive name.
    pub fn resolve_column(&self, board: &str, key: &str) -> Option<&Column> {
        self.state
            .columns
            .iter()
            .find(|c| c.board == board && c.id == key)
            .or_else(|| {
                self.state
                    .columns
                    .iter()
                    .find(|c| c.board == board && c.name.eq_ignore_ascii_case(key))
            })
    }

    /// A column anywhere, by id (for id-addressed column.update/delete).
    pub fn column(&self, id: &str) -> Option<&Column> {
        self.state.columns.iter().find(|c| c.id == id)
    }

    pub fn task(&self, id: &str) -> Option<&Task> {
        self.state.tasks.iter().find(|t| t.id == id)
    }

    pub fn tag(&self, id: &str) -> Option<&Tag> {
        self.state.tags.iter().find(|t| t.id == id)
    }

    pub fn tags(&self, board: &str) -> Vec<Tag> {
        self.state
            .tags
            .iter()
            .filter(|t| t.board == board)
            .cloned()
            .collect()
    }

    pub fn agents(&self) -> &[Agent] {
        &self.state.agents
    }

    /// A board's columns, in board order.
    pub fn columns(&self, board: &str) -> Vec<Column> {
        let mut cols: Vec<Column> = self
            .state
            .columns
            .iter()
            .filter(|c| c.board == board)
            .cloned()
            .collect();
        cols.sort_by_key(|c| c.order);
        cols
    }

    pub fn tasks(&self) -> &[Task] {
        &self.state.tasks
    }
}
