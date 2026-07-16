use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dirs::ensure_private_dir;
use crate::model::{
    ACTOR_SYSTEM, ACTOR_USER, Agent, AgentStatus, Blocked, Board, Column, DEFAULT_BOARD_NAME,
    DefaultColumn, DefaultTag, MailboxStatus, Message, QuestionAnswer, QuestionKind, Tag, Task,
    TaskQuestion, WorklogEntry, default_column_seed, default_tag_seed, gen_id, now_iso,
    validate_board_id, validate_board_name, validate_name, validate_tag,
};

/// Bump when the persisted shape changes incompatibly. Versions with a
/// `migrate` arm below upgrade in place; anything else is renamed to
/// `state.json.bak` and the daemon starts fresh.
const STATE_VERSION: u32 = 4;

/// v2 → v3: boards gained `workspace` + `name`. Every v2 board was its
/// workspace's only board with id == workspace id.
/// v3 → v4: columns lost `status` (the rightmost column is the done column);
/// serde drops the stale keys on the next save, so only the version moves.
fn migrate(mut state: State) -> State {
    if state.version == 2 {
        for b in &mut state.boards {
            b.workspace = b.id.clone();
            b.name = DEFAULT_BOARD_NAME.into();
        }
        state.version = 3;
    }
    if state.version == 3 {
        state.version = 4;
    }
    // `worktree` was added compatibly in v4. Existing repository cards use
    // their already-stable task id, matching newly created cards.
    for task in &mut state.tasks {
        if task.repository.is_some() && task.worktree.is_none() {
            task.worktree = Some(task.id.clone());
        }
    }
    // Blocked supersedes queued (blocking now clears `queued_at`, and a
    // blocked card holds no WIP slot). Older states could carry both; the
    // freed slots promote lazily on the next mutation touching the column.
    for task in &mut state.tasks {
        if task.blocked.is_some() {
            task.queued_at = None;
        }
    }
    state
}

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

/// The system mail waking an agent whose questions were all answered.
fn question_mail_body(task: &Task) -> String {
    let mut out = format!(
        "All questions on task {} \"{}\" have been answered:\n",
        task.id, task.title
    );
    for q in &task.questions {
        out.push_str(&format!("\nQ: {}\n", q.prompt));
        if let Some(a) = &q.answer {
            if !a.selected.is_empty() {
                out.push_str(&format!("A: {}\n", a.selected.join(", ")));
            }
            if let Some(text) = &a.text {
                out.push_str(&format!(
                    "{} {text}\n",
                    if a.selected.is_empty() { "A:" } else { "Note:" }
                ));
            }
        }
        if let Some(f) = &q.follow_up {
            out.push_str(&format!("Follow-up from the user: {f}\n"));
        }
    }
    out.push_str(&format!(
        "\nThe card is unblocked; continue working it now. Answer any follow-ups with \
         `aciddog-task mail send user \"<message>\"`. Run `aciddog-task task questions {}` \
         to review the full Q&A.",
        task.id
    ));
    out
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

    // ----- boards ----------------------------------------------------------

    /// Create a workspace's *default* board (id == workspace) if it doesn't
    /// exist, seeding columns from the defaults. Called by `board.get`, so
    /// the default board appears lazily the first time a workspace's board
    /// is viewed. Generated (`b-…`) ids are never created lazily — a stale
    /// extra-board id must not resurrect as its own workspace.
    pub fn ensure_board(&mut self, id: &str) -> Result<()> {
        validate_board_id(id).map_err(invalid)?;
        if self.board_exists(id) {
            return Ok(());
        }
        if id.starts_with("b-") {
            return Err(not_found(format!("no board '{id}'")));
        }
        let board = Board {
            id: id.to_string(),
            workspace: id.to_string(),
            name: DEFAULT_BOARD_NAME.into(),
            created_at: now_iso(),
        };
        self.state.boards.push(board.clone());
        self.seed_board(id);
        self.emit("board.created", json!({"board": board}));
        Ok(())
    }

    /// Create an extra board on a workspace, seeded from the defaults.
    pub fn create_board(&mut self, workspace: &str, name: &str) -> Result<Board> {
        validate_board_id(workspace).map_err(invalid)?;
        validate_board_name(name).map_err(invalid)?;
        // The default board materializes first so the new board is genuinely
        // an *extra* flow and the workspace's board list is never empty.
        self.ensure_board(workspace)?;
        if self
            .boards(Some(workspace))
            .iter()
            .any(|b| b.name.eq_ignore_ascii_case(name.trim()))
        {
            return Err(StoreError::Conflict(format!(
                "board '{}' already exists in this workspace",
                name.trim()
            )));
        }
        let board = Board {
            id: gen_id("b"),
            workspace: workspace.to_string(),
            name: name.trim().to_string(),
            created_at: now_iso(),
        };
        self.state.boards.push(board.clone());
        self.seed_board(&board.id);
        self.emit("board.created", json!({"board": board}));
        Ok(board)
    }

    fn seed_board(&mut self, id: &str) {
        for (idx, def) in self.state.default_columns.clone().iter().enumerate() {
            self.state.columns.push(Column {
                id: gen_id("c"),
                board: id.to_string(),
                name: def.name.clone(),
                order: idx as u32,
                description: def.description.clone(),
                transitions: None,
                agent: None,
                script: None,
                max_tasks: None,
            });
        }
        for def in self.state.default_tags.clone() {
            self.state.tags.push(Tag {
                id: gen_id("g"),
                board: id.to_string(),
                name: def.name,
                color: def.color,
            });
        }
    }

    /// Boards, optionally one workspace's, oldest first (default board first).
    pub fn boards(&self, workspace: Option<&str>) -> Vec<Board> {
        self.state
            .boards
            .iter()
            .filter(|b| workspace.is_none_or(|w| b.workspace == w))
            .cloned()
            .collect()
    }

    pub fn rename_board(&mut self, id: &str, name: &str) -> Result<Board> {
        validate_board_name(name).map_err(invalid)?;
        let workspace = self
            .board_workspace(id)
            .ok_or_else(|| not_found(format!("no board '{id}'")))?;
        if self
            .boards(Some(&workspace))
            .iter()
            .any(|b| b.id != id && b.name.eq_ignore_ascii_case(name.trim()))
        {
            return Err(StoreError::Conflict(format!(
                "board '{}' already exists in this workspace",
                name.trim()
            )));
        }
        let b = self
            .state
            .boards
            .iter_mut()
            .find(|b| b.id == id)
            .expect("board resolved above");
        b.name = name.trim().to_string();
        let board = b.clone();
        self.emit("board.changed", json!({"board": board}));
        Ok(board)
    }

    /// The workspace a board belongs to.
    pub fn board_workspace(&self, board_id: &str) -> Option<String> {
        self.state
            .boards
            .iter()
            .find(|b| b.id == board_id)
            .map(|b| b.workspace.clone())
    }

    /// Delete every board of a workspace (with everything on them). Used by
    /// the workspace-close cascade; missing boards are fine.
    pub fn delete_workspace_boards(&mut self, workspace: &str) -> Result<Vec<String>> {
        let ids: Vec<String> = self
            .boards(Some(workspace))
            .iter()
            .map(|b| b.id.clone())
            .collect();
        for id in &ids {
            self.delete_board(id)?;
        }
        Ok(ids)
    }

    /// Delete a board with everything on it (columns and tasks).
    pub fn delete_board(&mut self, id: &str) -> Result<()> {
        if !self.board_exists(id) {
            return Err(not_found(format!("no board '{id}'")));
        }
        self.state.boards.retain(|b| b.id != id);
        self.state.columns.retain(|c| c.board != id);
        self.state.tags.retain(|t| t.board != id);
        self.state.tasks.retain(|t| t.board != id);
        self.emit("board.deleted", json!({"board": id}));
        Ok(())
    }

    /// One consistent board snapshot for the web UI. Agents included are the
    /// board's workspace agents plus unscoped (CLI-registered) ones.
    pub fn board(&self, id: &str) -> Result<Value> {
        let board = self
            .state
            .boards
            .iter()
            .find(|b| b.id == id)
            .ok_or_else(|| not_found(format!("no board '{id}'")))?;
        let agents: Vec<&Agent> = self
            .state
            .agents
            .iter()
            .filter(|a| a.workspace.as_deref().is_none_or(|w| w == board.workspace))
            .collect();
        let tasks: Vec<&Task> = self.state.tasks.iter().filter(|t| t.board == id).collect();
        Ok(json!({
            "board": board,
            "columns": self.columns(id),
            "tags": self.tags(id),
            "tasks": tasks,
            "agents": agents,
            "seq": self.state.seq,
        }))
    }

    // ----- defaults --------------------------------------------------------

    pub fn default_columns(&self) -> &[DefaultColumn] {
        &self.state.default_columns
    }

    pub fn set_default_columns(&mut self, columns: Vec<DefaultColumn>) -> Result<()> {
        if columns.is_empty() {
            return Err(invalid("at least one default column is required"));
        }
        for c in &columns {
            if c.name.trim().is_empty() || c.name.len() > 64 {
                return Err(invalid("column name must be 1-64 chars"));
            }
            if c.description.len() > 1024 {
                return Err(invalid("column description must be at most 1024 chars"));
            }
        }
        for (i, c) in columns.iter().enumerate() {
            if columns[..i]
                .iter()
                .any(|o| o.name.eq_ignore_ascii_case(&c.name))
            {
                return Err(invalid(format!("duplicate column name '{}'", c.name)));
            }
        }
        self.state.default_columns = columns;
        self.emit(
            "defaults.changed",
            json!({"columns": self.state.default_columns}),
        );
        Ok(())
    }

    pub fn default_tags(&self) -> &[DefaultTag] {
        &self.state.default_tags
    }

    pub fn set_default_tags(&mut self, tags: Vec<DefaultTag>) -> Result<()> {
        for (i, tag) in tags.iter().enumerate() {
            validate_tag(&tag.name, &tag.color).map_err(invalid)?;
            if tags[..i]
                .iter()
                .any(|other| other.name.eq_ignore_ascii_case(&tag.name))
            {
                return Err(invalid(format!("duplicate tag name '{}'", tag.name)));
            }
        }
        self.state.default_tags = tags;
        self.emit("defaults.changed", json!({"tags": self.state.default_tags}));
        Ok(())
    }

    // ----- tags -----------------------------------------------------------

    pub fn create_tag(&mut self, board: &str, name: &str, color: &str) -> Result<Tag> {
        if !self.board_exists(board) {
            return Err(not_found(format!("no board '{board}'")));
        }
        validate_tag(name, color).map_err(invalid)?;
        if self
            .state
            .tags
            .iter()
            .any(|t| t.board == board && t.name.eq_ignore_ascii_case(name))
        {
            return Err(StoreError::Conflict(format!("tag '{name}' already exists")));
        }
        let tag = Tag {
            id: gen_id("g"),
            board: board.into(),
            name: name.trim().into(),
            color: color.into(),
        };
        self.state.tags.push(tag.clone());
        self.emit("tag.changed", json!({"tag": tag}));
        Ok(tag)
    }

    pub fn update_tag(
        &mut self,
        id: &str,
        name: Option<String>,
        color: Option<String>,
    ) -> Result<Tag> {
        let current = self
            .tag(id)
            .cloned()
            .ok_or_else(|| not_found(format!("no tag '{id}'")))?;
        let next_name = name.as_deref().unwrap_or(&current.name);
        let next_color = color.as_deref().unwrap_or(&current.color);
        validate_tag(next_name, next_color).map_err(invalid)?;
        if self.state.tags.iter().any(|t| {
            t.board == current.board && t.id != id && t.name.eq_ignore_ascii_case(next_name)
        }) {
            return Err(StoreError::Conflict(format!(
                "tag '{next_name}' already exists"
            )));
        }
        let tag = self.state.tags.iter_mut().find(|t| t.id == id).unwrap();
        tag.name = next_name.trim().into();
        tag.color = next_color.into();
        let tag = tag.clone();
        self.emit("tag.changed", json!({"tag": tag}));
        Ok(tag)
    }

    pub fn delete_tag(&mut self, id: &str) -> Result<Tag> {
        let tag = self
            .tag(id)
            .cloned()
            .ok_or_else(|| not_found(format!("no tag '{id}'")))?;
        self.state.tags.retain(|t| t.id != id);
        for task in &mut self.state.tasks {
            task.tags.retain(|tag_id| tag_id != id);
        }
        self.emit("tag.changed", json!({"tag_id": id, "removed": true}));
        Ok(tag)
    }

    pub fn add_default_tags(&mut self, board: &str) -> Result<Vec<Tag>> {
        if !self.board_exists(board) {
            return Err(not_found(format!("no board '{board}'")));
        }
        let mut added = Vec::new();
        for def in self.state.default_tags.clone() {
            if !self
                .state
                .tags
                .iter()
                .any(|t| t.board == board && t.name.eq_ignore_ascii_case(&def.name))
            {
                let tag = Tag {
                    id: gen_id("g"),
                    board: board.into(),
                    name: def.name,
                    color: def.color,
                };
                self.state.tags.push(tag.clone());
                added.push(tag);
            }
        }
        if !added.is_empty() {
            self.emit("tag.changed", json!({"board": board, "added": added}));
        }
        Ok(added)
    }

    // ----- agents ----------------------------------------------------------

    /// Upsert. With `id` an existing agent re-announces itself and goes
    /// Online; with `name`, identity is (name, workspace) — the same
    /// definition name in two workspaces is two agents.
    #[allow(clippy::too_many_arguments)]
    pub fn register_agent(
        &mut self,
        id: Option<&str>,
        name: Option<&str>,
        workspace: Option<String>,
        harness: Option<String>,
        cwd: Option<String>,
        run_pid: Option<u32>,
        run_socket: Option<String>,
    ) -> Result<Agent> {
        if let Some(w) = &workspace {
            validate_board_id(w).map_err(invalid)?;
        }
        let now = now_iso();
        let idx = match (id, name) {
            (Some(id), _) => Some(
                self.state
                    .agents
                    .iter()
                    .position(|a| a.id == id)
                    .ok_or_else(|| not_found(format!("no agent with id '{id}'")))?,
            ),
            (None, Some(name)) => {
                validate_name(name).map_err(invalid)?;
                self.state
                    .agents
                    .iter()
                    .position(|a| a.name == name && a.workspace == workspace)
            }
            (None, None) => return Err(invalid("agent.register needs 'id' or 'name'")),
        };
        let agent = match idx {
            Some(i) => {
                let a = &mut self.state.agents[i];
                a.status = AgentStatus::Online;
                a.last_seen_at = now;
                if workspace.is_some() {
                    a.workspace = workspace;
                }
                if harness.is_some() {
                    a.harness = harness;
                }
                if cwd.is_some() {
                    a.cwd = cwd;
                }
                if run_pid.is_some() {
                    a.run_pid = run_pid;
                }
                if run_socket.is_some() {
                    a.run_socket = run_socket;
                }
                a.clone()
            }
            None => {
                let a = Agent {
                    id: gen_id("a"),
                    name: name.unwrap_or_default().to_string(),
                    definition: None,
                    mailbox_status: None,
                    workspace,
                    status: AgentStatus::Online,
                    harness,
                    cwd,
                    run_pid,
                    run_socket,
                    run_state: None,
                    registered_at: now.clone(),
                    last_seen_at: now,
                };
                self.state.agents.push(a.clone());
                a
            }
        };
        self.emit("agent.changed", json!({"agent": agent}));
        Ok(agent)
    }

    /// Make workspace agent definitions addressable even while no harness is
    /// running. Removed/renamed definitions retain a read-only mailbox so
    /// their conversation history remains available.
    pub fn reconcile_definition_mailboxes(
        &mut self,
        workspace: &str,
        definitions: &[String],
    ) -> Result<Vec<Agent>> {
        validate_board_id(workspace).map_err(invalid)?;
        for name in definitions {
            validate_name(name).map_err(invalid)?;
        }
        let now = now_iso();
        let mut changed = Vec::new();
        for agent in self.state.agents.iter_mut().filter(|agent| {
            agent.workspace.as_deref() == Some(workspace) && agent.mailbox_status.is_some()
        }) {
            let next = if definitions.iter().any(|name| name == &agent.name) {
                MailboxStatus::Active
            } else {
                MailboxStatus::Archived
            };
            if agent.mailbox_status != Some(next) {
                agent.mailbox_status = Some(next);
                agent.last_seen_at = now.clone();
                changed.push(agent.clone());
            }
        }
        for agent in changed {
            self.emit("agent.changed", json!({"agent": agent}));
        }
        for name in definitions {
            let existing = self
                .state
                .agents
                .iter()
                .position(|agent| {
                    agent.workspace.as_deref() == Some(workspace)
                        && agent.name == *name
                        && agent.mailbox_status.is_some()
                })
                .or_else(|| {
                    self.state.agents.iter().position(|agent| {
                        agent.workspace.as_deref() == Some(workspace)
                            && agent.name == *name
                            && agent
                                .definition
                                .as_deref()
                                .is_none_or(|definition| definition == name)
                    })
                });
            if let Some(index) = existing {
                let agent = &mut self.state.agents[index];
                if agent.definition.as_deref() != Some(name)
                    || agent.mailbox_status != Some(MailboxStatus::Active)
                {
                    agent.definition = Some(name.clone());
                    agent.mailbox_status = Some(MailboxStatus::Active);
                    let changed = agent.clone();
                    self.emit("agent.changed", json!({"agent": changed}));
                }
                continue;
            }
            let agent = Agent {
                id: gen_id("a"),
                name: name.clone(),
                definition: Some(name.clone()),
                mailbox_status: Some(MailboxStatus::Active),
                workspace: Some(workspace.to_string()),
                status: AgentStatus::Offline,
                harness: None,
                cwd: None,
                run_pid: None,
                run_socket: None,
                run_state: None,
                registered_at: now.clone(),
                last_seen_at: now.clone(),
            };
            self.state.agents.push(agent.clone());
            self.emit("agent.changed", json!({"agent": agent}));
        }
        Ok(self
            .state
            .agents
            .iter()
            .filter(|agent| {
                agent.workspace.as_deref() == Some(workspace) && agent.mailbox_status.is_some()
            })
            .cloned()
            .collect())
    }

    /// Register a fresh task-owned agent and claim its ticket in the same
    /// store mutation, so the runner can never become idle between the two.
    #[allow(clippy::too_many_arguments)]
    pub fn register_agent_for_task(
        &mut self,
        id: Option<&str>,
        name: Option<&str>,
        workspace: String,
        harness: Option<String>,
        cwd: Option<String>,
        run_pid: Option<u32>,
        run_socket: Option<String>,
        task_id: &str,
        definition: Option<String>,
    ) -> Result<Agent> {
        let task = self
            .task(task_id)
            .ok_or_else(|| not_found(format!("no task '{task_id}'")))?;
        let task_workspace = self.board_workspace(&task.board).unwrap_or_default();
        if task_workspace != workspace {
            return Err(invalid(format!(
                "task '{task_id}' belongs to workspace '{task_workspace}', not '{workspace}'"
            )));
        }
        let existing_assignee = task.assignee.clone();
        if let Some(existing) = &existing_assignee
            && id != Some(existing.as_str())
        {
            return Err(StoreError::Conflict(format!(
                "task '{task_id}' is already assigned to {existing}"
            )));
        }
        let mut agent =
            self.register_agent(id, name, Some(workspace), harness, cwd, run_pid, run_socket)?;
        if let Some(a) = self.state.agents.iter_mut().find(|a| a.id == agent.id) {
            a.definition = definition;
            agent = a.clone();
        }
        if existing_assignee.is_none() {
            self.assign_task(task_id, &agent.id)?;
        }
        Ok(agent)
    }

    /// Release only when the task is still owned by this exact instance.
    pub fn release_task(&mut self, task_id: &str, agent_id: &str) -> Result<bool> {
        let task = self
            .task(task_id)
            .ok_or_else(|| not_found(format!("no task '{task_id}'")))?;
        if task.assignee.as_deref() != Some(agent_id) {
            return Ok(false);
        }
        self.clear_assignee(task_id);
        Ok(true)
    }

    pub fn set_agent_run_state(&mut self, agent_id: &str, run_state: Option<String>) -> Result<()> {
        let a = self
            .state
            .agents
            .iter_mut()
            .find(|a| a.id == agent_id)
            .ok_or_else(|| not_found(format!("no agent with id '{agent_id}'")))?;
        if a.run_state == run_state {
            return Ok(());
        }
        a.run_state = run_state;
        a.last_seen_at = now_iso();
        let agent = a.clone();
        self.emit("agent.changed", json!({"agent": agent}));
        Ok(())
    }

    pub fn set_agent_offline(&mut self, agent_id: &str) -> Result<()> {
        let a = self
            .state
            .agents
            .iter_mut()
            .find(|a| a.id == agent_id)
            .ok_or_else(|| not_found(format!("no agent with id '{agent_id}'")))?;
        a.status = AgentStatus::Offline;
        a.run_state = None;
        a.run_pid = None;
        a.run_socket = None;
        a.last_seen_at = now_iso();
        let agent = a.clone();
        self.emit("agent.changed", json!({"agent": agent}));
        Ok(())
    }

    /// Deregister: the agent goes Offline; its registration is kept.
    pub fn deregister_agent(&mut self, key: &str) -> Result<Agent> {
        let agent = self.resolve_agent(key)?.clone();
        self.set_agent_offline(&agent.id)?;
        Ok(agent)
    }

    /// Delete an agent record entirely. Tasks assigned to it are unassigned.
    pub fn remove_agent(&mut self, agent_id: &str) -> Result<Agent> {
        let idx = self
            .state
            .agents
            .iter()
            .position(|a| a.id == agent_id)
            .ok_or_else(|| not_found(format!("no agent with id '{agent_id}'")))?;
        let agent = self.state.agents.remove(idx);
        let assigned: Vec<String> = self
            .state
            .tasks
            .iter()
            .filter(|t| t.assignee.as_deref() == Some(agent_id))
            .map(|t| t.id.clone())
            .collect();
        for task_id in assigned {
            self.clear_assignee(&task_id);
        }
        self.emit(
            "agent.changed",
            json!({"agent_id": agent.id, "removed": true}),
        );
        Ok(agent)
    }

    // ----- columns ---------------------------------------------------------

    /// `transitions` ids must be existing columns on `board` (and, for
    /// `update_column`, not the column itself).
    fn validate_transitions(
        &self,
        board: &str,
        transitions: &[String],
        self_id: Option<&str>,
    ) -> Result<()> {
        let mut seen = std::collections::HashSet::new();
        for id in transitions {
            if Some(id.as_str()) == self_id {
                return Err(invalid("a column cannot transition to itself"));
            }
            if !seen.insert(id) {
                return Err(invalid(format!("duplicate transition '{id}'")));
            }
            if !self
                .state
                .columns
                .iter()
                .any(|c| c.board == board && &c.id == id)
            {
                return Err(not_found(format!("no column '{id}' on board '{board}'")));
            }
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_column(
        &mut self,
        board: &str,
        name: &str,
        after: Option<&str>,
        description: String,
        transitions: Option<Vec<String>>,
        agent: Option<String>,
        script: Option<String>,
        max_tasks: Option<u32>,
    ) -> Result<Column> {
        if let Some(a) = &agent {
            validate_name(a).map_err(invalid)?;
        }
        if let Some(s) = &script {
            validate_name(s).map_err(invalid)?;
        }
        if agent.is_some() && script.is_some() {
            return Err(invalid("a column binds an agent or a script, not both"));
        }
        if max_tasks == Some(0) {
            return Err(invalid("max_tasks must be at least 1 (omit for no limit)"));
        }
        if !self.board_exists(board) {
            return Err(not_found(format!("no board '{board}'")));
        }
        if name.trim().is_empty() || name.len() > 64 {
            return Err(invalid("column name must be 1-64 chars"));
        }
        if description.len() > 1024 {
            return Err(invalid("column description must be at most 1024 chars"));
        }
        if let Some(t) = &transitions {
            self.validate_transitions(board, t, None)?;
        }
        if self
            .state
            .columns
            .iter()
            .any(|c| c.board == board && c.name.eq_ignore_ascii_case(name))
        {
            return Err(StoreError::Conflict(format!(
                "column '{name}' already exists"
            )));
        }
        let order = match after {
            Some(key) => {
                let after_order = self
                    .resolve_column(board, key)
                    .ok_or_else(|| not_found(format!("no column '{key}'")))?
                    .order;
                // Shift everything after the anchor right (this board only).
                for c in &mut self.state.columns {
                    if c.board == board && c.order > after_order {
                        c.order += 1;
                    }
                }
                after_order + 1
            }
            None => self
                .state
                .columns
                .iter()
                .filter(|c| c.board == board)
                .map(|c| c.order + 1)
                .max()
                .unwrap_or(0),
        };
        let col = Column {
            id: gen_id("c"),
            board: board.to_string(),
            name: name.to_string(),
            order,
            description,
            transitions,
            agent,
            script,
            max_tasks,
        };
        self.state.columns.push(col.clone());
        self.emit("column.changed", json!({"column": col}));
        Ok(col)
    }

    /// Update a column by id. `order` repositions it within its board
    /// (0-based index into the board's column sequence, clamped).
    /// `transitions`, `agent`, `script` and `max_tasks` are set/clear options:
    /// `Some(None)` clears (transitions back to the adjacent default).
    #[allow(clippy::too_many_arguments)]
    pub fn update_column(
        &mut self,
        id: &str,
        name: Option<String>,
        description: Option<String>,
        transitions: Option<Option<Vec<String>>>,
        order: Option<u32>,
        agent: Option<Option<String>>,
        script: Option<Option<String>>,
        max_tasks: Option<Option<u32>>,
    ) -> Result<Column> {
        if let Some(Some(a)) = &agent {
            validate_name(a).map_err(invalid)?;
        }
        if let Some(Some(s)) = &script {
            validate_name(s).map_err(invalid)?;
        }
        if max_tasks == Some(Some(0)) {
            return Err(invalid("max_tasks must be at least 1 (omit for no limit)"));
        }
        let board = self
            .column(id)
            .ok_or_else(|| not_found(format!("no column '{id}'")))?
            .board
            .clone();
        let current = self.column(id).expect("column resolved above");
        let resulting_agent = agent.as_ref().map_or(&current.agent, |value| value);
        let resulting_script = script.as_ref().map_or(&current.script, |value| value);
        if resulting_agent.is_some() && resulting_script.is_some() {
            return Err(invalid("a column binds an agent or a script, not both"));
        }
        if let Some(n) = &name {
            if n.trim().is_empty() || n.len() > 64 {
                return Err(invalid("column name must be 1-64 chars"));
            }
            if self
                .state
                .columns
                .iter()
                .any(|c| c.board == board && c.id != id && c.name.eq_ignore_ascii_case(n))
            {
                return Err(StoreError::Conflict(format!("column '{n}' already exists")));
            }
        }
        if let Some(d) = &description
            && d.len() > 1024
        {
            return Err(invalid("column description must be at most 1024 chars"));
        }
        if let Some(Some(t)) = &transitions {
            self.validate_transitions(&board, t, Some(id))?;
        }
        {
            let c = self
                .state
                .columns
                .iter_mut()
                .find(|c| c.id == id)
                .expect("column resolved above");
            if let Some(n) = name {
                c.name = n;
            }
            if let Some(d) = description {
                c.description = d;
            }
            if let Some(t) = transitions {
                c.transitions = t;
            }
            if let Some(a) = agent {
                c.agent = a;
            }
            if let Some(s) = script {
                c.script = s;
            }
            if let Some(m) = max_tasks {
                c.max_tasks = m;
            }
        }
        if let Some(target) = order {
            // Reposition: rebuild the board's sequence with the column at
            // `target` (clamped) and renumber densely.
            let mut seq: Vec<String> = self
                .columns(&board)
                .iter()
                .map(|c| c.id.clone())
                .filter(|cid| cid != id)
                .collect();
            let at = (target as usize).min(seq.len());
            seq.insert(at, id.to_string());
            for (idx, cid) in seq.iter().enumerate() {
                if let Some(c) = self.state.columns.iter_mut().find(|c| &c.id == cid) {
                    c.order = idx as u32;
                }
            }
        }
        let col = self.column(id).expect("column exists").clone();
        self.emit("column.changed", json!({"column": col}));
        // A raised (or cleared) WIP limit frees slots for queued cards.
        self.promote_queued(id);
        Ok(self.column(id).expect("column exists").clone())
    }

    pub fn delete_column(&mut self, id: &str) -> Result<Column> {
        let col = self
            .column(id)
            .ok_or_else(|| not_found(format!("no column '{id}'")))?
            .clone();
        if self.state.tasks.iter().any(|t| t.column == col.id) {
            return Err(StoreError::Conflict(format!(
                "column '{}' still has tasks",
                col.name
            )));
        }
        // A board keeps at least one column so the rightmost (done) column
        // always exists.
        if self
            .state
            .columns
            .iter()
            .filter(|c| c.board == col.board)
            .count()
            == 1
        {
            return Err(StoreError::Conflict(format!(
                "column '{}' is the board's last column",
                col.name
            )));
        }
        self.state.columns.retain(|c| c.id != col.id);
        // Scrub the id from every explicit transition list on the board.
        let mut scrubbed = Vec::new();
        for c in self
            .state
            .columns
            .iter_mut()
            .filter(|c| c.board == col.board)
        {
            if let Some(t) = &mut c.transitions
                && t.iter().any(|cid| cid == &col.id)
            {
                t.retain(|cid| cid != &col.id);
                scrubbed.push(c.clone());
            }
        }
        for c in scrubbed {
            self.emit("column.changed", json!({"column": c}));
        }
        self.emit(
            "column.changed",
            json!({"column_id": col.id, "removed": true}),
        );
        Ok(col)
    }

    // ----- done / transitions ----------------------------------------------

    /// The board's rightmost column: entering it completes a task.
    pub fn done_column(&self, board: &str) -> Option<Column> {
        self.columns(board).into_iter().next_back()
    }

    /// Columns a card may move to from `column_id`: the explicit list when
    /// set, otherwise the order-adjacent neighbors.
    pub fn allowed_transitions(&self, column_id: &str) -> Vec<Column> {
        let Some(col) = self.column(column_id) else {
            return Vec::new();
        };
        if let Some(ids) = &col.transitions {
            return ids
                .iter()
                .filter_map(|id| self.column(id).cloned())
                .collect();
        }
        let cols = self.columns(&col.board);
        let Some(pos) = cols.iter().position(|c| c.id == column_id) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        if pos > 0 {
            out.push(cols[pos - 1].clone());
        }
        if pos + 1 < cols.len() {
            out.push(cols[pos + 1].clone());
        }
        out
    }

    // ----- tasks -----------------------------------------------------------

    #[cfg(test)]
    pub fn create_task(
        &mut self,
        board: &str,
        title: &str,
        description: String,
        parent: Option<String>,
        column: Option<&str>,
    ) -> Result<Task> {
        self.create_task_with_metadata(board, title, description, parent, column, None, Vec::new())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_task_with_metadata(
        &mut self,
        board: &str,
        title: &str,
        description: String,
        parent: Option<String>,
        column: Option<&str>,
        repository: Option<String>,
        tags: Vec<String>,
    ) -> Result<Task> {
        if !self.board_exists(board) {
            return Err(not_found(format!("no board '{board}'")));
        }
        if title.trim().is_empty() {
            return Err(invalid("task title must not be empty"));
        }
        if let Some(p) = &parent {
            let parent_task = self
                .task(p)
                .ok_or_else(|| not_found(format!("no parent task '{p}'")))?;
            if parent_task.board != board {
                return Err(invalid(format!(
                    "parent task '{p}' is on board '{}'",
                    parent_task.board
                )));
            }
        }
        let column = match column {
            Some(key) => self
                .resolve_column(board, key)
                .ok_or_else(|| not_found(format!("no column '{key}'")))?
                .clone(),
            None => self
                .columns(board)
                .first()
                .cloned()
                .ok_or_else(|| invalid("board has no columns"))?,
        };
        let queues = self.entry_queues(&column);
        let column_agent = column.agent.clone();
        let column_script = column.script.clone();
        let column = column.id;
        self.validate_task_metadata(board, repository.as_deref(), &tags)?;
        let now = now_iso();
        let id = gen_id("t");
        let worktree = repository.as_ref().map(|_| id.clone());
        let task = Task {
            id,
            board: board.to_string(),
            parent,
            title: title.to_string(),
            description,
            column,
            assignee: None,
            repository,
            worktree,
            tags,
            worklog: Vec::new(),
            blocked: None,
            questions: Vec::new(),
            queued_at: queues.then(|| now.clone()),
            created_at: now.clone(),
            updated_at: now,
        };
        self.state.tasks.push(task.clone());
        // Same dispatch info as task.moved: a task created straight into a
        // bound column is "entering" it too. A card born into a full column
        // waits in the queue and dispatches when it gets a slot.
        let workspace = self.board_workspace(board);
        let dispatch_agent = if queues { None } else { column_agent };
        let dispatch_script = if queues { None } else { column_script };
        self.emit(
            "task.created",
            json!({"task": task, "column_agent": dispatch_agent, "column_script": dispatch_script, "workspace": workspace}),
        );
        if queues {
            self.emit("task.queued", json!({"task": task}));
        }
        Ok(task)
    }

    /// Complete a task: move it to its board's done (rightmost) column. Goes
    /// through `move_task`, so transition rules apply — an agent whose column
    /// cannot reach Done directly is told the allowed destinations instead.
    pub fn complete_task(&mut self, id: &str) -> Result<Task> {
        let board = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .board
            .clone();
        let done = self
            .done_column(&board)
            .ok_or_else(|| invalid(format!("board '{board}' has no columns")))?;
        self.move_task(id, &done.id)
    }

    pub fn update_task(
        &mut self,
        id: &str,
        title: Option<String>,
        description: Option<String>,
        repository: Option<Option<String>>,
        tags: Option<Vec<String>>,
    ) -> Result<Task> {
        let board = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .board
            .clone();
        let current_repo = self.task(id).and_then(|t| t.repository.as_deref());
        let current_tags = self.task(id).map(|t| t.tags.as_slice()).unwrap_or(&[]);
        self.validate_task_metadata(
            &board,
            repository.as_ref().map_or(current_repo, |r| r.as_deref()),
            tags.as_deref().unwrap_or(current_tags),
        )?;
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?;
        if let Some(title) = title {
            if title.trim().is_empty() {
                return Err(invalid("task title must not be empty"));
            }
            t.title = title;
        }
        if let Some(d) = description {
            t.description = d;
        }
        if let Some(repo) = repository {
            t.repository = repo;
            t.worktree = t.repository.as_ref().map(|_| t.id.clone());
        }
        if let Some(tags) = tags {
            t.tags = tags;
        }
        t.updated_at = now_iso();
        let task = t.clone();
        self.emit("task.updated", json!({"task": task}));
        Ok(task)
    }

    fn validate_task_metadata(
        &self,
        board: &str,
        repository: Option<&str>,
        tags: &[String],
    ) -> Result<()> {
        if repository.is_some_and(|r| r.trim().is_empty() || r.len() > 128) {
            return Err(invalid("repository name must be 1-128 chars"));
        }
        let mut seen = std::collections::HashSet::new();
        for id in tags {
            if !seen.insert(id) {
                return Err(invalid(format!("duplicate task tag '{id}'")));
            }
            let tag = self
                .tag(id)
                .ok_or_else(|| not_found(format!("no tag '{id}'")))?;
            if tag.board != board {
                return Err(invalid(format!("tag '{id}' is not on board '{board}'")));
            }
        }
        Ok(())
    }

    /// Drop repository values that are no longer declared in workspace.wcl.
    pub fn reconcile_repositories(&mut self, board: &str, allowed: &[String]) -> Result<u32> {
        if !self.board_exists(board) {
            return Err(not_found(format!("no board '{board}'")));
        }
        let mut changed = Vec::new();
        for task in &mut self.state.tasks {
            if task.board == board
                && task
                    .repository
                    .as_ref()
                    .is_some_and(|r| !allowed.iter().any(|a| a == r))
            {
                task.repository = None;
                task.worktree = None;
                task.updated_at = now_iso();
                changed.push(task.id.clone());
            }
        }
        for id in &changed {
            self.emit("task.updated", json!({"task_id": id}));
        }
        Ok(changed.len() as u32)
    }

    /// Tasks actively occupying a column (queued and blocked cards don't
    /// hold a slot — blocked cards re-enter through the WIP check when
    /// they unblock).
    fn active_count(&self, column_id: &str) -> usize {
        self.state
            .tasks
            .iter()
            .filter(|t| t.column == column_id && t.queued_at.is_none() && t.blocked.is_none())
            .count()
    }

    /// Whether a card entering `col` now must wait in the queue.
    fn entry_queues(&self, col: &Column) -> bool {
        col.max_tasks
            .is_some_and(|max| self.active_count(&col.id) >= max as usize)
    }

    /// Promote queued cards in a column while it has free WIP slots (or its
    /// limit went away), oldest `queued_at` first (ties by id). Each
    /// promotion is a fresh column entry, so it carries the same dispatch
    /// payload as `task.moved`.
    fn promote_queued(&mut self, column_id: &str) {
        loop {
            let Some(col) = self.column(column_id).cloned() else {
                return;
            };
            if let Some(max) = col.max_tasks
                && self.active_count(column_id) >= max as usize
            {
                return;
            }
            // min_by keeps the first of equal elements, so same-second
            // enqueues fall back to insertion order. Blocked cards never
            // promote (blocking clears queued_at, but old state may not).
            let Some(next_id) = self
                .state
                .tasks
                .iter()
                .filter(|t| t.column == column_id && t.queued_at.is_some() && t.blocked.is_none())
                .min_by(|a, b| a.queued_at.cmp(&b.queued_at))
                .map(|t| t.id.clone())
            else {
                return;
            };
            let t = self
                .state
                .tasks
                .iter_mut()
                .find(|t| t.id == next_id)
                .expect("selected above");
            t.queued_at = None;
            t.updated_at = now_iso();
            let task = t.clone();
            let workspace = self.board_workspace(&task.board);
            self.emit(
                "task.dequeued",
                json!({"task": task, "column_agent": col.agent, "column_script": col.script, "workspace": workspace}),
            );
        }
    }

    /// Clear `blocked` and re-enter the column through the WIP check, as if
    /// the card just arrived. A full column queues it — unless it is
    /// assigned, which keeps it active with its assignee (transiently over
    /// the limit, like a lowered `max_tasks`). Returns the updated task plus
    /// the `task.unblocked` dispatch payload: the column binding when the
    /// card comes out active and unassigned, else nothing.
    fn reenter_after_unblock(
        &mut self,
        id: &str,
        now: &str,
    ) -> (Task, Option<String>, Option<String>, Option<String>) {
        let task = self.task(id).expect("caller resolved the task").clone();
        let col = self.column(&task.column).cloned();
        // The entry check runs while the card is still blocked, so it does
        // not count itself: a max=1 column holding only this card unblocks
        // to active, not to its own queue.
        let queues = task.assignee.is_none() && col.as_ref().is_some_and(|c| self.entry_queues(c));
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .expect("resolved above");
        t.blocked = None;
        t.queued_at = queues.then(|| now.to_string());
        t.updated_at = now.to_string();
        let task = t.clone();
        let (agent, script) = match col {
            Some(c) if !queues && task.assignee.is_none() => (c.agent, c.script),
            _ => (None, None),
        };
        let workspace = self.board_workspace(&task.board);
        (task, agent, script, workspace)
    }

    /// Move a task to another column on its board. The destination must be an
    /// allowed transition of the current column (explicit list or adjacency).
    /// The card takes on the destination column's automation binding: its
    /// assignee is cleared and the event carries `column_agent`/`column_script` + the board's
    /// workspace so the web bridge can dispatch without extra lookups. A full
    /// destination (WIP limit) queues the card instead of dispatching it.
    pub fn move_task(&mut self, id: &str, to_key: &str) -> Result<Task> {
        let task = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .clone();
        let to = self
            .resolve_column(&task.board, to_key)
            .ok_or_else(|| not_found(format!("no column '{to_key}' on board '{}'", task.board)))?
            .clone();
        if to.id == task.column {
            return Ok(task);
        }
        let allowed = self.allowed_transitions(&task.column);
        if !allowed.iter().any(|c| c.id == to.id) {
            let dests = allowed
                .iter()
                .map(|c| format!("{} ({})", c.name, c.id))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(StoreError::Conflict(format!(
                "cannot move to '{}' from here; allowed destinations: {}",
                to.name,
                if dests.is_empty() { "none" } else { &dests },
            )));
        }
        // Blocked cards ride between columns out-of-flow: they hold no WIP
        // slot and take the entry check when they unblock, not here.
        let queues = task.blocked.is_none() && self.entry_queues(&to);
        let now = now_iso();
        let from_column = task.column.clone();
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .expect("task resolved above");
        t.column = to.id;
        // The destination column owns the assignee: the mover hands the card
        // off, and the (possibly absent) column automation takes over.
        let hand_off = t.assignee.take().is_some();
        t.queued_at = queues.then(|| now.clone());
        t.updated_at = now;
        let task = t.clone();
        let workspace = self.board_workspace(&task.board);
        if hand_off {
            self.emit("task.assigned", json!({"task": task}));
        }
        let dispatch_agent = if queues { None } else { to.agent };
        let dispatch_script = if queues { None } else { to.script };
        self.emit(
            "task.moved",
            json!({"task": task, "column_agent": dispatch_agent, "column_script": dispatch_script, "workspace": workspace}),
        );
        if queues {
            self.emit("task.queued", json!({"task": task}));
        }
        // Leaving may free a WIP slot for a queued card behind us.
        self.promote_queued(&from_column);
        Ok(self.task(id).expect("task exists").clone())
    }

    /// Assign to an agent. Names resolve within the scope of the task
    /// board's *workspace* (or unscoped); an agent bound to another
    /// workspace is refused. Any board of the same workspace shares agents.
    pub fn assign_task(&mut self, id: &str, agent_key: &str) -> Result<Task> {
        let board = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .board
            .clone();
        let workspace = self
            .board_workspace(&board)
            .ok_or_else(|| not_found(format!("no board '{board}'")))?;
        let agent = self.resolve_agent_scoped(agent_key, &workspace)?.clone();
        if let Some(w) = &agent.workspace
            && w != &workspace
        {
            return Err(invalid(format!(
                "agent '{}' belongs to workspace '{w}', not '{workspace}'",
                agent.name
            )));
        }
        let task = self.task(id).expect("checked above");
        if let Some(existing) = &task.assignee {
            return Err(StoreError::Conflict(format!(
                "task '{id}' is already assigned to {existing}; unassign first"
            )));
        }
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .expect("task resolved above");
        t.assignee = Some(agent.id.clone());
        t.updated_at = now_iso();
        let task = t.clone();
        self.emit("task.assigned", json!({"task": task}));
        Ok(task)
    }

    /// Like `resolve_agent`, but name matches prefer the workspace scope: an
    /// unambiguous match among (workspace-bound or unscoped) agents wins
    /// even when the name also exists in other workspaces.
    fn resolve_agent_scoped(&self, key: &str, workspace: &str) -> Result<&Agent> {
        if let Some(a) = self.state.agents.iter().find(|a| a.id == key) {
            return Ok(a);
        }
        let mut scoped = self
            .state
            .agents
            .iter()
            .filter(|a| a.name == key && a.workspace.as_deref().is_none_or(|w| w == workspace));
        match (scoped.next(), scoped.next()) {
            (Some(a), None) => Ok(a),
            (Some(_), Some(_)) => Err(StoreError::Conflict(format!(
                "ambiguous agent name '{key}'; use its id"
            ))),
            _ => self.resolve_agent(key), // fall back for a precise error
        }
    }

    /// Unassign; idempotent.
    pub fn unassign_task(&mut self, id: &str) -> Result<Task> {
        let task = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .clone();
        if task.assignee.is_none() {
            return Ok(task);
        }
        self.clear_assignee(id);
        Ok(self.task(id).expect("task exists").clone())
    }

    fn clear_assignee(&mut self, id: &str) {
        if let Some(t) = self.state.tasks.iter_mut().find(|t| t.id == id) {
            t.assignee = None;
            t.updated_at = now_iso();
            let task = t.clone();
            self.emit("task.assigned", json!({"task": task}));
        }
    }

    /// Move a task (and its subtasks) to another board — a sibling board of
    /// the same workspace or any board of another workspace (a workspace id
    /// targets that workspace's default board, created on demand). Everything
    /// lands in the target's first column, unassigned; the root loses its
    /// parent pointer so no cross-board nesting survives.
    pub fn reassign_task(&mut self, id: &str, board: &str, author: &str) -> Result<Task> {
        let task = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .clone();
        if task.board == board {
            return Ok(task);
        }
        self.ensure_board(board)?;
        let first = self
            .columns(board)
            .first()
            .cloned()
            .ok_or_else(|| invalid(format!("board '{board}' has no columns")))?;

        // The task plus all descendants move together.
        let mut moving = vec![id.to_string()];
        let mut i = 0;
        while i < moving.len() {
            let parent = moving[i].clone();
            moving.extend(
                self.state
                    .tasks
                    .iter()
                    .filter(|t| t.parent.as_deref() == Some(parent.as_str()))
                    .map(|t| t.id.clone()),
            );
            i += 1;
        }
        // The whole subtree lands in the target's first column; entries
        // beyond its free WIP slots wait in the queue (root claims a slot
        // first).
        let mut free = first
            .max_tasks
            .map(|max| (max as usize).saturating_sub(self.active_count(&first.id)));
        let first_column = first.id;
        let first_agent = first.agent;
        let first_script = first.script;

        let now = now_iso();
        let old_board = task.board.clone();
        let old_columns: Vec<String> = moving
            .iter()
            .filter_map(|tid| self.task(tid).map(|t| t.column.clone()))
            .collect();
        let target_tags = self.tags(board);
        for tid in &moving {
            let old_tag_names: Vec<String> = self
                .state
                .tasks
                .iter()
                .find(|t| &t.id == tid)
                .unwrap()
                .tags
                .iter()
                .filter_map(|id| self.tag(id).map(|tag| tag.name.clone()))
                .collect();
            let mapped_tags: Vec<String> = target_tags
                .iter()
                .filter(|tag| {
                    old_tag_names
                        .iter()
                        .any(|name| name.eq_ignore_ascii_case(&tag.name))
                })
                .map(|tag| tag.id.clone())
                .collect();
            // Blocked cards ride along out-of-flow: they take no slot and
            // no queue position; the WIP check happens when they unblock.
            let blocked = self
                .state
                .tasks
                .iter()
                .find(|t| &t.id == tid)
                .is_some_and(|t| t.blocked.is_some());
            let queues = !blocked
                && match &mut free {
                    Some(0) => true,
                    Some(n) => {
                        *n -= 1;
                        false
                    }
                    None => false,
                };
            let t = self
                .state
                .tasks
                .iter_mut()
                .find(|t| &t.id == tid)
                .expect("collected above");
            t.board = board.to_string();
            t.column = first_column.clone();
            t.assignee = None;
            t.repository = None;
            t.worktree = None;
            t.tags = mapped_tags;
            t.queued_at = queues.then(|| now.clone());
            t.updated_at = now.clone();
            if tid == id {
                t.parent = None;
                t.worklog.push(WorklogEntry {
                    at: now.clone(),
                    author: author.to_string(),
                    text: format!("reassigned from board '{old_board}' to '{board}'"),
                    attachment: None,
                });
            }
            let task = t.clone();
            self.emit("task.updated", json!({"task": task}));
            if queues {
                self.emit("task.queued", json!({"task": task}));
            }
        }
        let moved = self.task(id).expect("task exists").clone();
        // The root "entered" the target's first column: emit the same
        // dispatch-carrying event a move does, so column automation
        // applies to it (subtasks ride along without their own dispatch; a
        // queued root dispatches when it gets a slot).
        let column_agent = if moved.queued_at.is_none() {
            first_agent
        } else {
            None
        };
        let column_script = if moved.queued_at.is_none() {
            first_script
        } else {
            None
        };
        let workspace = self.board_workspace(board);
        self.emit(
            "task.moved",
            json!({"task": moved, "column_agent": column_agent, "column_script": column_script, "workspace": workspace}),
        );
        // Departures may free WIP slots on the origin board.
        for col in old_columns {
            self.promote_queued(&col);
        }
        Ok(moved)
    }

    pub fn delete_task(&mut self, id: &str, recurse: bool) -> Result<()> {
        if self.task(id).is_none() {
            return Err(not_found(format!("no task '{id}'")));
        }
        let children: Vec<String> = self
            .state
            .tasks
            .iter()
            .filter(|t| t.parent.as_deref() == Some(id))
            .map(|t| t.id.clone())
            .collect();
        if !children.is_empty() && !recurse {
            return Err(StoreError::Conflict(format!(
                "task '{id}' has {} subtasks (use recurse)",
                children.len()
            )));
        }
        for child in children {
            self.delete_task(&child, true)?;
        }
        let column = self.task(id).map(|t| t.column.clone());
        self.state.tasks.retain(|t| t.id != id);
        self.emit("task.deleted", json!({"task_id": id}));
        // The deleted card may have held a WIP slot a queued card wants.
        if let Some(col) = column {
            self.promote_queued(&col);
        }
        Ok(())
    }

    pub fn worklog_append(&mut self, id: &str, author: &str, text: &str) -> Result<Task> {
        self.validate_author(author)?;
        if text.trim().is_empty() {
            return Err(invalid("worklog text must not be empty"));
        }
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?;
        t.worklog.push(WorklogEntry {
            at: now_iso(),
            author: author.to_string(),
            text: text.to_string(),
            attachment: None,
        });
        t.updated_at = now_iso();
        let task = t.clone();
        self.emit("task.updated", json!({"task": task}));
        Ok(task)
    }

    pub fn worklog_attach_chat(
        &mut self,
        id: &str,
        author: &str,
        text: &str,
        log_id: &str,
    ) -> Result<Task> {
        self.validate_author(author)?;
        if text.trim().is_empty() || log_id.trim().is_empty() {
            return Err(invalid("chat worklog text and log id must not be empty"));
        }
        let attachment = crate::model::WorklogAttachment::ChatLog {
            id: log_id.to_string(),
        };
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?;
        if !t
            .worklog
            .iter()
            .any(|entry| entry.attachment.as_ref() == Some(&attachment))
        {
            let now = now_iso();
            t.worklog.push(WorklogEntry {
                at: now.clone(),
                author: author.to_string(),
                text: text.to_string(),
                attachment: Some(attachment),
            });
            t.updated_at = now;
        }
        let task = t.clone();
        self.emit("task.updated", json!({"task": task}));
        Ok(task)
    }

    // ----- blocked / questions ----------------------------------------------

    /// Mark a card as needing human attention. Re-blocking updates the reason.
    pub fn block_task(&mut self, id: &str, reason: &str, actor: &str) -> Result<Task> {
        self.validate_author(actor)?;
        if reason.trim().is_empty() {
            return Err(invalid("block reason must not be empty"));
        }
        let now = now_iso();
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?;
        t.blocked = Some(Blocked {
            reason: reason.trim().to_string(),
            by: actor.to_string(),
            at: now.clone(),
        });
        // Blocked supersedes queued: the card leaves the WIP flow entirely
        // and takes the entry check again when it unblocks.
        t.queued_at = None;
        t.worklog.push(WorklogEntry {
            at: now.clone(),
            author: actor.to_string(),
            text: format!("blocked: {}", reason.trim()),
            attachment: None,
        });
        t.updated_at = now;
        let task = t.clone();
        self.emit("task.blocked", json!({"task": task}));
        // Blocking an active card frees its WIP slot for the next queued one.
        self.promote_queued(&task.column);
        Ok(task)
    }

    /// Clear the blocked state. Refused while unanswered questions remain —
    /// those unblock by being answered. Idempotent when not blocked. The
    /// card re-enters its column through the WIP check: a full column
    /// queues it, a free slot dispatches the column automation (event
    /// carries the binding like `task.moved`).
    pub fn unblock_task(&mut self, id: &str, actor: &str) -> Result<Task> {
        self.validate_author(actor)?;
        let task = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .clone();
        if task.blocked.is_none() {
            return Ok(task);
        }
        let unanswered = task.questions.iter().filter(|q| q.answer.is_none()).count();
        if unanswered > 0 {
            return Err(StoreError::Conflict(format!(
                "task '{id}' has {unanswered} unanswered question{}; answer them to unblock",
                if unanswered == 1 { "" } else { "s" }
            )));
        }
        let now = now_iso();
        {
            let t = self
                .state
                .tasks
                .iter_mut()
                .find(|t| t.id == id)
                .expect("task resolved above");
            t.worklog.push(WorklogEntry {
                at: now.clone(),
                author: actor.to_string(),
                text: "unblocked".into(),
                attachment: None,
            });
        }
        let (task, agent, script, workspace) = self.reenter_after_unblock(id, &now);
        self.emit(
            "task.unblocked",
            json!({"task": task, "column_agent": agent, "column_script": script, "workspace": workspace}),
        );
        if task.queued_at.is_some() {
            self.emit("task.queued", json!({"task": task}));
        }
        Ok(task)
    }

    /// Attach a question for the human to a card. An unanswered question
    /// blocks the card until every question is answered.
    pub fn add_question(
        &mut self,
        task_id: &str,
        author: &str,
        prompt: &str,
        kind: QuestionKind,
        options: Vec<String>,
    ) -> Result<Task> {
        self.validate_author(author)?;
        if prompt.trim().is_empty() || prompt.len() > 2000 {
            return Err(invalid("question prompt must be 1-2000 chars"));
        }
        match kind {
            QuestionKind::SingleSelect | QuestionKind::MultiSelect => {
                if options.len() < 2 {
                    return Err(invalid("select questions need at least 2 options"));
                }
                if options.iter().any(|o| o.trim().is_empty()) {
                    return Err(invalid("question options must not be empty"));
                }
                for (i, o) in options.iter().enumerate() {
                    if options[..i].iter().any(|p| p.eq_ignore_ascii_case(o)) {
                        return Err(invalid(format!("duplicate question option '{o}'")));
                    }
                }
            }
            QuestionKind::Freetext | QuestionKind::Boolean => {
                if !options.is_empty() {
                    return Err(invalid("options only apply to select questions"));
                }
            }
        }
        let now = now_iso();
        let question = TaskQuestion {
            id: gen_id("q"),
            prompt: prompt.trim().to_string(),
            kind,
            options,
            answer: None,
            follow_up: None,
            asked_at: now.clone(),
            author: author.to_string(),
        };
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == task_id)
            .ok_or_else(|| not_found(format!("no task '{task_id}'")))?;
        t.questions.push(question.clone());
        let auto_block = t.blocked.is_none();
        if auto_block {
            t.blocked = Some(Blocked {
                reason: "awaiting answers to agent questions".into(),
                by: author.to_string(),
                at: now.clone(),
            });
            // Blocked supersedes queued; the freed slot goes to the next
            // queued card below.
            t.queued_at = None;
        }
        t.updated_at = now;
        let task = t.clone();
        self.emit(
            "task.question.added",
            json!({"task": task, "question": question}),
        );
        if auto_block {
            self.emit("task.blocked", json!({"task": task}));
            self.promote_queued(&task.column);
        }
        Ok(task)
    }

    /// Answer questions (any unanswered subset). All answers validate before
    /// any applies. When the last question is answered the card unblocks and
    /// the assigned agent gets a system mail carrying the full Q&A.
    pub fn answer_questions(
        &mut self,
        task_id: &str,
        answers: Vec<AnswerInput>,
        author: &str,
    ) -> Result<Task> {
        self.validate_author(author)?;
        if answers.is_empty() {
            return Err(invalid("no answers given"));
        }
        let task = self
            .task(task_id)
            .ok_or_else(|| not_found(format!("no task '{task_id}'")))?
            .clone();
        for (i, a) in answers.iter().enumerate() {
            if answers[..i].iter().any(|o| o.question == a.question) {
                return Err(invalid(format!("duplicate answer for '{}'", a.question)));
            }
            let q = task
                .questions
                .iter()
                .find(|q| q.id == a.question)
                .ok_or_else(|| not_found(format!("no question '{}'", a.question)))?;
            if q.answer.is_some() {
                return Err(StoreError::Conflict(format!(
                    "question '{}' is already answered",
                    a.question
                )));
            }
            let known = |sel: &str| q.options.iter().any(|o| o == sel);
            match q.kind {
                QuestionKind::Freetext => {
                    if !a.selected.is_empty() {
                        return Err(invalid("freetext questions take a text answer only"));
                    }
                    if a.text.as_deref().is_none_or(|t| t.trim().is_empty()) {
                        return Err(invalid(format!(
                            "question '{}' needs a text answer",
                            a.question
                        )));
                    }
                }
                QuestionKind::SingleSelect => {
                    if a.selected.len() != 1 || !known(&a.selected[0]) {
                        return Err(invalid(format!(
                            "question '{}' needs exactly one of its options",
                            a.question
                        )));
                    }
                }
                QuestionKind::MultiSelect => {
                    if a.selected.is_empty() || !a.selected.iter().all(|s| known(s)) {
                        return Err(invalid(format!(
                            "question '{}' needs one or more of its options",
                            a.question
                        )));
                    }
                }
                QuestionKind::Boolean => {
                    if a.selected.len() != 1 || !matches!(a.selected[0].as_str(), "yes" | "no") {
                        return Err(invalid(format!(
                            "question '{}' needs 'yes' or 'no'",
                            a.question
                        )));
                    }
                }
            }
        }
        let now = now_iso();
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == task_id)
            .expect("task resolved above");
        let mut answered = Vec::new();
        for a in answers {
            let q = t
                .questions
                .iter_mut()
                .find(|q| q.id == a.question)
                .expect("validated above");
            q.answer = Some(QuestionAnswer {
                selected: a.selected,
                text: a.text.filter(|s| !s.trim().is_empty()),
                answered_at: now.clone(),
                author: author.to_string(),
            });
            q.follow_up = a.follow_up.filter(|s| !s.trim().is_empty());
            answered.push(q.clone());
        }
        t.updated_at = now.clone();
        let mut task = t.clone();
        for q in &answered {
            self.emit(
                "task.question.answered",
                json!({"task": task, "question": q}),
            );
        }
        if task.questions.iter().all(|q| q.answer.is_some()) && task.blocked.is_some() {
            {
                let t = self
                    .state
                    .tasks
                    .iter_mut()
                    .find(|t| t.id == task_id)
                    .expect("task resolved above");
                t.worklog.push(WorklogEntry {
                    at: now.clone(),
                    author: author.to_string(),
                    text: "answered all questions; unblocked".into(),
                    attachment: None,
                });
            }
            // Same re-entry rule as a manual unblock: a full column queues
            // the card unless it kept its assignee.
            let (updated, agent, script, workspace) = self.reenter_after_unblock(task_id, &now);
            task = updated;
            self.emit(
                "task.unblocked",
                json!({"task": task, "column_agent": agent, "column_script": script, "workspace": workspace}),
            );
            if task.queued_at.is_some() {
                self.emit("task.queued", json!({"task": task}));
            }
            // Wake the assigned agent with the full Q&A. Best-effort: a gone
            // or archived mailbox must not fail the user's answers.
            if let Some(assignee) = task.assignee.clone() {
                let body = question_mail_body(&task);
                let _ = self.send_mail(ACTOR_SYSTEM, &assignee, Some(task_id.to_string()), &body);
            }
        }
        Ok(task)
    }

    // ----- mail ------------------------------------------------------------

    fn validate_author(&self, actor: &str) -> Result<()> {
        if actor == ACTOR_USER || actor == ACTOR_SYSTEM || self.agent(actor).is_some() {
            Ok(())
        } else {
            Err(invalid(format!("unknown author '{actor}'")))
        }
    }

    pub fn send_mail(
        &mut self,
        from: &str,
        to: &str,
        task: Option<String>,
        body: &str,
    ) -> Result<Message> {
        self.validate_author(from)?;
        if to != ACTOR_USER && self.agent(to).is_none() {
            return Err(not_found(format!(
                "unknown recipient '{to}' (use 'user' or an agent id)"
            )));
        }
        if self
            .agent(to)
            .is_some_and(|agent| agent.mailbox_status == Some(MailboxStatus::Archived))
        {
            return Err(invalid("archived mailboxes cannot receive mail"));
        }
        if body.trim().is_empty() {
            return Err(invalid("message body must not be empty"));
        }
        if let Some(t) = &task
            && self.task(t).is_none()
        {
            return Err(not_found(format!("no task '{t}'")));
        }
        let msg = Message {
            id: gen_id("m"),
            from: from.to_string(),
            to: to.to_string(),
            task,
            body: body.to_string(),
            sent_at: now_iso(),
            acked_at: None,
        };
        self.state.messages.push(msg.clone());
        self.emit("message.sent", json!({"message": msg}));
        Ok(msg)
    }

    pub fn assign_task_with_notice(
        &mut self,
        task_id: &str,
        agent_id: &str,
        notice: &str,
    ) -> Result<(Task, Message)> {
        let agent = self.resolve_agent(agent_id)?;
        if agent.mailbox_status != Some(MailboxStatus::Active) {
            return Err(invalid(
                "pinned assignment requires an active definition mailbox",
            ));
        }
        let task = self.assign_task(task_id, agent_id)?;
        let message = self.send_mail(ACTOR_SYSTEM, agent_id, Some(task_id.to_string()), notice)?;
        Ok((task, message))
    }

    /// Messages in a mailbox (i.e. addressed *to* this actor), oldest first.
    pub fn list_mail(&self, mailbox: &str, unread_only: bool) -> Vec<Message> {
        self.state
            .messages
            .iter()
            .filter(|m| m.to == mailbox && (!unread_only || m.acked_at.is_none()))
            .cloned()
            .collect()
    }

    /// The full conversation between the user and one agent (both directions).
    pub fn thread(&self, agent_id: &str) -> Vec<Message> {
        self.state
            .messages
            .iter()
            .filter(|m| {
                (m.to == agent_id && m.from == ACTOR_USER)
                    || (m.from == agent_id && m.to == ACTOR_USER)
                    || (m.to == agent_id && m.from == ACTOR_SYSTEM)
            })
            .cloned()
            .collect()
    }

    pub fn ack_mail(&mut self, ids: &[String]) -> Result<u32> {
        let now = now_iso();
        let mut count = 0;
        for m in &mut self.state.messages {
            if ids.contains(&m.id) && m.acked_at.is_none() {
                m.acked_at = Some(now.clone());
                count += 1;
            }
        }
        if count > 0 {
            self.emit("message.changed", json!({"acked": count}));
        }
        Ok(count)
    }

    pub fn prune_mail(&mut self, older_than_days: u32) -> Result<u32> {
        let cutoff = chrono::Utc::now() - chrono::Duration::days(i64::from(older_than_days));
        let before = self.state.messages.len();
        self.state.messages.retain(|m| {
            let Some(acked) = &m.acked_at else {
                return true; // never prune unread mail
            };
            match chrono::DateTime::parse_from_rfc3339(acked) {
                Ok(at) => at.with_timezone(&chrono::Utc) > cutoff,
                Err(_) => true,
            }
        });
        let removed = (before - self.state.messages.len()) as u32;
        if removed > 0 {
            self.emit("message.changed", json!({"pruned": removed}));
        }
        Ok(removed)
    }

    /// Unread counts per mailbox: `{"user": 2, "a-…": 1}`.
    pub fn unread_counts(&self) -> std::collections::BTreeMap<String, u32> {
        let mut counts = std::collections::BTreeMap::new();
        for m in &self.state.messages {
            if m.acked_at.is_none() {
                *counts.entry(m.to.clone()).or_insert(0) += 1;
            }
        }
        counts
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::load_or_init(&tmp.path().join("state.json")).unwrap();
        (tmp, store)
    }

    /// A store with board "ws1" already seeded.
    fn store_ws1() -> (tempfile::TempDir, Store) {
        let (tmp, mut s) = store();
        s.ensure_board("ws1").unwrap();
        s.commit().unwrap();
        (tmp, s)
    }

    #[test]
    fn boards_seed_from_defaults_and_persist() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("state.json");
        let mut s = Store::load_or_init(&path).unwrap();
        assert!(s.columns("ws1").is_empty());
        s.ensure_board("ws1").unwrap();
        let cols = s.columns("ws1");
        assert_eq!(cols.len(), 5);
        assert_eq!(cols[0].name, "Backlog");
        assert_eq!(s.done_column("ws1").unwrap().id, cols[4].id);
        assert_eq!(cols[4].name, "Done");
        // Idempotent.
        s.ensure_board("ws1").unwrap();
        assert_eq!(s.columns("ws1").len(), 5);
        let t = s
            .create_task("ws1", "hello", String::new(), None, None)
            .unwrap();
        assert_eq!(t.column, cols[0].id);
        assert_eq!(t.board, "ws1");
        let events = s.commit().unwrap();
        assert_eq!(events[0].kind, "board.created");
        assert_eq!(events.last().unwrap().kind, "task.created");
        // Reload sees everything.
        let s2 = Store::load_or_init(&path).unwrap();
        assert_eq!(s2.tasks().len(), 1);
        assert_eq!(s2.columns("ws1").len(), 5);
    }

    #[test]
    fn incompatible_state_file_is_backed_up() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("state.json");
        std::fs::write(&path, r#"{"version":1,"seq":9,"columns":[]}"#).unwrap();
        let s = Store::load_or_init(&path).unwrap();
        assert_eq!(s.seq(), 0, "fresh state");
        assert!(tmp.path().join("state.json.bak").exists());
    }

    #[test]
    fn boards_are_isolated_and_deletable() {
        let (_tmp, mut s) = store_ws1();
        s.ensure_board("ws2").unwrap();
        let t1 = s
            .create_task("ws1", "one", String::new(), None, None)
            .unwrap();
        let t2 = s
            .create_task("ws2", "two", String::new(), None, None)
            .unwrap();
        // Columns are per-board: ws1's column ids don't resolve on ws2.
        assert!(s.resolve_column("ws2", &t1.column).is_none());
        // Cross-board move rejected (column not on task's board).
        assert!(matches!(
            s.move_task(&t1.id, &t2.column).unwrap_err(),
            StoreError::NotFound(_)
        ));
        // Delete cascades.
        s.delete_board("ws1").unwrap();
        assert!(s.task(&t1.id).is_none());
        assert!(s.columns("ws1").is_empty());
        assert!(s.task(&t2.id).is_some(), "other board untouched");
        // Recreating reseeds fresh columns.
        s.ensure_board("ws1").unwrap();
        assert_eq!(s.columns("ws1").len(), 5);
    }

    #[test]
    fn movement_follows_transitions() {
        let (_tmp, mut s) = store_ws1();
        let t = s
            .create_task("ws1", "a", String::new(), None, None)
            .unwrap();
        // Adjacent default: Backlog can reach Ready, not Done.
        let err = s.move_task(&t.id, "Done").unwrap_err();
        let StoreError::Conflict(msg) = err else {
            panic!("expected Conflict");
        };
        assert!(msg.contains("Ready"), "lists allowed destinations: {msg}");
        s.move_task(&t.id, "Ready").unwrap();
        // And back (previous neighbor is allowed too).
        s.move_task(&t.id, "Backlog").unwrap();
        // An explicit transition list overrides adjacency.
        let backlog = s.resolve_column("ws1", "Backlog").unwrap().id.clone();
        let done = s.resolve_column("ws1", "Done").unwrap().id.clone();
        s.update_column(
            &backlog,
            None,
            None,
            Some(Some(vec![done.clone()])),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        assert!(
            s.move_task(&t.id, "Ready").is_err(),
            "no longer adjacent-legal"
        );
        s.move_task(&t.id, &done).unwrap();
        assert_eq!(s.task(&t.id).unwrap().column, done);
        // Clearing the list restores adjacency.
        s.update_column(&backlog, None, None, Some(None), None, None, None, None)
            .unwrap();
        assert_eq!(s.column(&backlog).unwrap().transitions, None);
        // Transition validation: self and cross-board ids are refused.
        assert!(
            s.update_column(
                &backlog,
                None,
                None,
                Some(Some(vec![backlog.clone()])),
                None,
                None,
                None,
                None
            )
            .is_err()
        );
        s.ensure_board("ws2").unwrap();
        let other = s.columns("ws2")[0].id.clone();
        assert!(
            s.update_column(
                &backlog,
                None,
                None,
                Some(Some(vec![other])),
                None,
                None,
                None,
                None
            )
            .is_err()
        );
        // Deleting a column scrubs it from explicit lists.
        let ready = s.resolve_column("ws1", "Ready").unwrap().id.clone();
        let review = s.resolve_column("ws1", "Review").unwrap().id.clone();
        s.update_column(
            &backlog,
            None,
            None,
            Some(Some(vec![ready.clone(), review.clone()])),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        s.delete_column(&review).unwrap();
        assert_eq!(
            s.column(&backlog).unwrap().transitions,
            Some(vec![ready.clone()])
        );
    }

    #[test]
    fn rightmost_column_is_done() {
        let (_tmp, mut s) = store_ws1();
        let done = s.done_column("ws1").unwrap();
        assert_eq!(done.name, "Done");
        // complete_task walks through move_task, so transitions apply: a
        // Review card can complete (Done is adjacent), a Backlog card cannot.
        let t = s
            .create_task("ws1", "a", String::new(), None, Some("Review"))
            .unwrap();
        s.complete_task(&t.id).unwrap();
        assert_eq!(s.task(&t.id).unwrap().column, done.id);
        let b = s
            .create_task("ws1", "b", String::new(), None, Some("Backlog"))
            .unwrap();
        assert!(matches!(
            s.complete_task(&b.id).unwrap_err(),
            StoreError::Conflict(_)
        ));
        // Appending a column shifts done-ness to it.
        let shipped = s
            .create_column(
                "ws1",
                "Shipped",
                None,
                String::new(),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(s.done_column("ws1").unwrap().id, shipped.id);
        assert_ne!(s.done_column("ws1").unwrap().id, done.id);
    }

    #[test]
    fn last_column_cannot_be_deleted() {
        let (_tmp, mut s) = store();
        s.set_default_columns(vec![DefaultColumn {
            name: "Only".into(),
            description: String::new(),
        }])
        .unwrap();
        s.ensure_board("ws1").unwrap();
        let only = s.columns("ws1")[0].id.clone();
        assert!(matches!(
            s.delete_column(&only).unwrap_err(),
            StoreError::Conflict(_)
        ));
    }

    #[test]
    fn reassign_moves_subtree_and_clears_assignment() {
        let (_tmp, mut s) = store_ws1();
        s.register_agent(
            None,
            Some("dev"),
            Some("ws1".into()),
            None,
            None,
            Some(1),
            None,
        )
        .unwrap();
        let root = s
            .create_task("ws1", "root", String::new(), None, None)
            .unwrap();
        let child = s
            .create_task("ws1", "child", String::new(), Some(root.id.clone()), None)
            .unwrap();
        s.assign_task(&root.id, "dev").unwrap();
        // Target board auto-created.
        let moved = s.reassign_task(&root.id, "ws2", ACTOR_USER).unwrap();
        assert_eq!(moved.board, "ws2");
        assert!(moved.assignee.is_none());
        assert_eq!(moved.column, s.columns("ws2")[0].id);
        assert!(
            moved
                .worklog
                .iter()
                .any(|w| w.text.contains("reassigned from board 'ws1'"))
        );
        let child = s.task(&child.id).unwrap();
        assert_eq!(child.board, "ws2");
        assert_eq!(child.parent.as_deref(), Some(root.id.as_str()));
        // Same-board reassign is a no-op.
        let again = s.reassign_task(&root.id, "ws2", ACTOR_USER).unwrap();
        assert_eq!(again.updated_at, moved.updated_at);
    }

    #[test]
    fn defaults_roundtrip_and_seed_new_boards() {
        let (_tmp, mut s) = store();
        s.set_default_columns(vec![
            DefaultColumn {
                name: "Now".into(),
                description: "Being worked".into(),
            },
            DefaultColumn {
                name: "Later".into(),
                description: String::new(),
            },
        ])
        .unwrap();
        s.ensure_board("ws9").unwrap();
        let cols = s.columns("ws9");
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].name, "Now");
        assert_eq!(cols[0].description, "Being worked");
        // Validation.
        assert!(s.set_default_columns(vec![]).is_err());
        assert!(
            s.set_default_columns(vec![
                DefaultColumn {
                    name: "A".into(),
                    description: String::new()
                },
                DefaultColumn {
                    name: "a".into(),
                    description: String::new()
                },
            ])
            .is_err(),
            "case-insensitive duplicate"
        );
    }

    #[test]
    fn agent_identity_is_name_and_workspace() {
        let (_tmp, mut s) = store_ws1();
        s.ensure_board("ws2").unwrap();
        let a1 = s
            .register_agent(
                None,
                Some("dev"),
                Some("ws1".into()),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let a2 = s
            .register_agent(
                None,
                Some("dev"),
                Some("ws2".into()),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_ne!(a1.id, a2.id, "same name, different workspaces");
        // Re-register upserts the same record.
        let again = s
            .register_agent(
                None,
                Some("dev"),
                Some("ws1".into()),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(again.id, a1.id);
        // Ambiguous bare-name resolution is a conflict…
        assert!(matches!(
            s.resolve_agent("dev").unwrap_err(),
            StoreError::Conflict(_)
        ));
        // …but assignment scoped to a board resolves.
        let t = s
            .create_task("ws1", "a", String::new(), None, None)
            .unwrap();
        let assigned = s.assign_task(&t.id, "dev").unwrap();
        assert_eq!(assigned.assignee.as_deref(), Some(a1.id.as_str()));
        // Assigning an agent from another workspace is refused.
        s.unassign_task(&t.id).unwrap();
        assert!(matches!(
            s.assign_task(&t.id, &a2.id).unwrap_err(),
            StoreError::Invalid(_)
        ));
        // Unscoped agents are assignable anywhere.
        s.register_agent(None, Some("roamer"), None, None, None, None, None)
            .unwrap();
        s.assign_task(&t.id, "roamer").unwrap();
    }

    #[test]
    fn board_snapshot_scopes_agents_and_tasks() {
        let (_tmp, mut s) = store_ws1();
        s.ensure_board("ws2").unwrap();
        s.register_agent(
            None,
            Some("one"),
            Some("ws1".into()),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        s.register_agent(
            None,
            Some("two"),
            Some("ws2".into()),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        s.register_agent(None, Some("free"), None, None, None, None, None)
            .unwrap();
        s.create_task("ws2", "other", String::new(), None, None)
            .unwrap();
        let b = s.board("ws1").unwrap();
        assert_eq!(b["board"]["id"], "ws1");
        assert_eq!(b["tasks"].as_array().unwrap().len(), 0);
        let names: Vec<&str> = b["agents"]
            .as_array()
            .unwrap()
            .iter()
            .map(|a| a["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, vec!["one", "free"]);
    }

    #[test]
    fn column_crud_scoped_to_board() {
        let (_tmp, mut s) = store_ws1();
        s.ensure_board("ws2").unwrap();
        let col = s
            .create_column(
                "ws1",
                "Blocked",
                Some("Ready"),
                "Needs a human".into(),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(col.order, 2); // after Ready
        let names: Vec<String> = s.columns("ws1").iter().map(|c| c.name.clone()).collect();
        assert_eq!(
            names,
            vec![
                "Backlog",
                "Ready",
                "Blocked",
                "In Progress",
                "Review",
                "Done"
            ]
        );
        // ws2 untouched.
        assert_eq!(s.columns("ws2").len(), 5);
        // Same name is fine on another board.
        s.create_column(
            "ws2",
            "Blocked",
            None,
            String::new(),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        // Duplicate within the board is not.
        assert!(matches!(
            s.create_column(
                "ws1",
                "blocked",
                None,
                String::new(),
                None,
                None,
                None,
                None
            )
            .unwrap_err(),
            StoreError::Conflict(_)
        ));
        // Reorder: move Blocked to the front.
        s.update_column(&col.id, None, None, None, Some(0), None, None, None)
            .unwrap();
        let names: Vec<String> = s.columns("ws1").iter().map(|c| c.name.clone()).collect();
        assert_eq!(
            names,
            vec![
                "Blocked",
                "Backlog",
                "Ready",
                "In Progress",
                "Review",
                "Done"
            ]
        );
        // Description edit.
        let updated = s
            .update_column(
                &col.id,
                None,
                Some("Waiting on a human".into()),
                None,
                None,
                None,
                None,
                None,
            )
            .unwrap();
        assert_eq!(updated.description, "Waiting on a human");
        // Occupied columns can't be deleted.
        let t = s
            .create_task("ws1", "x", String::new(), None, Some("Blocked"))
            .unwrap();
        assert!(matches!(
            s.delete_column(&col.id).unwrap_err(),
            StoreError::Conflict(_)
        ));
        s.delete_task(&t.id, false).unwrap();
        s.delete_column(&col.id).unwrap();
    }

    #[test]
    fn subtasks_block_delete_unless_recursive() {
        let (_tmp, mut s) = store_ws1();
        let parent = s
            .create_task("ws1", "p", String::new(), None, None)
            .unwrap();
        s.create_task("ws1", "c", String::new(), Some(parent.id.clone()), None)
            .unwrap();
        assert!(matches!(
            s.delete_task(&parent.id, false).unwrap_err(),
            StoreError::Conflict(_)
        ));
        s.delete_task(&parent.id, true).unwrap();
        assert!(s.tasks().is_empty());
        // Cross-board parenting is rejected at creation.
        s.ensure_board("ws2").unwrap();
        let p2 = s
            .create_task("ws2", "p2", String::new(), None, None)
            .unwrap();
        assert!(
            s.create_task("ws1", "c2", String::new(), Some(p2.id), None)
                .is_err()
        );
    }

    #[test]
    fn mail_flow() {
        let (_tmp, mut s) = store();
        let agent = s
            .register_agent(None, Some("dev"), None, None, None, None, None)
            .unwrap();
        let msg = s.send_mail("user", &agent.id, None, "hello").unwrap();
        assert_eq!(s.list_mail(&agent.id, true).len(), 1);
        assert_eq!(s.unread_counts().get(&agent.id), Some(&1));
        s.send_mail(&agent.id, "user", None, "hi back").unwrap();
        assert_eq!(s.thread(&agent.id).len(), 2);
        s.ack_mail(std::slice::from_ref(&msg.id)).unwrap();
        assert!(s.list_mail(&agent.id, true).is_empty());
        // Unknown recipient is rejected.
        assert!(matches!(
            s.send_mail("user", "a-nope", None, "x").unwrap_err(),
            StoreError::NotFound(_)
        ));
        // Prune removes acked mail with an old cutoff of 0 days.
        let removed = s.prune_mail(0).unwrap();
        assert_eq!(removed, 1);
    }

    #[test]
    fn definition_mailboxes_archive_and_assignment_notice_is_atomic() {
        let (_tmp, mut s) = store_ws1();
        let agents = s
            .reconcile_definition_mailboxes("ws1", &["organizer".into(), "worker".into()])
            .unwrap();
        let organizer = agents.iter().find(|a| a.name == "organizer").unwrap();
        assert_eq!(organizer.status, AgentStatus::Offline);
        assert_eq!(organizer.mailbox_status, Some(MailboxStatus::Active));
        let organizer_id = organizer.id.clone();
        let task = s
            .create_task("ws1", "plan work", String::new(), None, None)
            .unwrap();
        let (assigned, notice) = s
            .assign_task_with_notice(&task.id, &organizer_id, "show the ticket")
            .unwrap();
        assert_eq!(assigned.assignee.as_deref(), Some(organizer_id.as_str()));
        assert_eq!(notice.task.as_deref(), Some(task.id.as_str()));
        assert_eq!(s.list_mail(&organizer_id, true).len(), 1);

        let agents = s
            .reconcile_definition_mailboxes("ws1", &["worker".into()])
            .unwrap();
        assert_eq!(
            agents
                .iter()
                .find(|a| a.id == organizer_id)
                .unwrap()
                .mailbox_status,
            Some(MailboxStatus::Archived)
        );
        assert!(matches!(
            s.send_mail(ACTOR_USER, &organizer_id, None, "hello")
                .unwrap_err(),
            StoreError::Invalid(_)
        ));
    }

    #[test]
    fn task_tags_validate_and_delete_cleanly() {
        let (_tmp, mut s) = store_ws1();
        let tag = s.create_tag("ws1", "Bug", "red").unwrap();
        let task = s
            .create_task_with_metadata(
                "ws1",
                "fix it",
                String::new(),
                None,
                None,
                Some("aciddog".into()),
                vec![tag.id.clone()],
            )
            .unwrap();
        assert_eq!(task.repository.as_deref(), Some("aciddog"));
        assert_eq!(task.worktree.as_deref(), Some(task.id.as_str()));
        assert_eq!(task.tags, vec![tag.id.clone()]);
        s.delete_tag(&tag.id).unwrap();
        assert!(s.task(&task.id).unwrap().tags.is_empty());
        assert_eq!(s.reconcile_repositories("ws1", &[]).unwrap(), 1);
        assert_eq!(s.task(&task.id).unwrap().repository, None);
        assert_eq!(s.task(&task.id).unwrap().worktree, None);

        let plain = s
            .create_task("ws1", "plain", String::new(), None, None)
            .unwrap();
        let assigned = s
            .update_task(&plain.id, None, None, Some(Some("aciddog".into())), None)
            .unwrap();
        assert_eq!(assigned.worktree.as_deref(), Some(plain.id.as_str()));
    }

    #[test]
    fn defaults_seed_tags_and_reassign_maps_by_name() {
        let (_tmp, mut s) = store();
        s.set_default_tags(vec![DefaultTag {
            name: "Backend".into(),
            color: "blue".into(),
        }])
        .unwrap();
        s.ensure_board("ws1").unwrap();
        s.ensure_board("ws2").unwrap();
        let source = s.tags("ws1").remove(0);
        let target = s.tags("ws2").remove(0);
        let task = s
            .create_task_with_metadata(
                "ws1",
                "move me",
                String::new(),
                None,
                None,
                Some("repo-a".into()),
                vec![source.id],
            )
            .unwrap();
        let moved = s.reassign_task(&task.id, "ws2", ACTOR_USER).unwrap();
        assert_eq!(moved.repository, None);
        assert_eq!(moved.worktree, None);
        assert_eq!(moved.tags, vec![target.id]);
    }

    #[test]
    fn extra_boards_share_the_workspace() {
        let (_tmp, mut s) = store_ws1();
        let extra = s.create_board("ws1", "Release Flow").unwrap();
        assert!(extra.id.starts_with("b-"));
        assert_eq!(extra.workspace, "ws1");
        assert_eq!(s.columns(&extra.id).len(), 5, "seeded from defaults");
        // Board list: default first, both on ws1.
        let boards = s.boards(Some("ws1"));
        assert_eq!(boards.len(), 2);
        assert_eq!(boards[0].id, "ws1");
        assert_eq!(boards[0].name, DEFAULT_BOARD_NAME);
        // Duplicate names within a workspace are refused; other workspaces ok.
        assert!(matches!(
            s.create_board("ws1", "release flow").unwrap_err(),
            StoreError::Conflict(_)
        ));
        s.ensure_board("ws2").unwrap();
        s.create_board("ws2", "Release Flow").unwrap();
        // Rename.
        let renamed = s.rename_board(&extra.id, "Ship It").unwrap();
        assert_eq!(renamed.name, "Ship It");
        // A workspace agent is assignable on the extra board too.
        s.register_agent(
            None,
            Some("dev"),
            Some("ws1".into()),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let t = s
            .create_task(&extra.id, "on extra", String::new(), None, None)
            .unwrap();
        let assigned = s.assign_task(&t.id, "dev").unwrap();
        assert!(assigned.assignee.is_some());
        // The extra board's snapshot carries the workspace agents.
        let snap = s.board(&extra.id).unwrap();
        assert_eq!(snap["board"]["workspace"], "ws1");
        assert_eq!(snap["board"]["name"], "Ship It");
        assert!(
            snap["agents"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["name"] == "dev")
        );
        // Stale b- ids never resurrect lazily.
        assert!(matches!(
            s.ensure_board("b-deadbeef0000").unwrap_err(),
            StoreError::NotFound(_)
        ));
        // Workspace cascade removes every board (and their tasks).
        let deleted = s.delete_workspace_boards("ws1").unwrap();
        assert_eq!(deleted.len(), 2);
        assert!(s.task(&t.id).is_none());
        assert!(s.boards(Some("ws1")).is_empty());
        assert_eq!(s.boards(Some("ws2")).len(), 2, "other workspace untouched");
    }

    #[test]
    fn reassign_between_sibling_boards() {
        let (_tmp, mut s) = store_ws1();
        let extra = s.create_board("ws1", "Flow B").unwrap();
        let t = s
            .create_task("ws1", "move me", String::new(), None, None)
            .unwrap();
        let moved = s.reassign_task(&t.id, &extra.id, ACTOR_USER).unwrap();
        assert_eq!(moved.board, extra.id);
        assert_eq!(moved.column, s.columns(&extra.id)[0].id);
        assert!(moved.assignee.is_none());
        // Reassigning to a nonexistent extra-board id fails instead of
        // creating a phantom workspace.
        assert!(
            s.reassign_task(&t.id, "b-nope00000000", ACTOR_USER)
                .is_err()
        );
    }

    #[test]
    fn column_agent_binding_rides_events() {
        let (_tmp, mut s) = store_ws1();
        s.commit().unwrap();
        // Bind "In Progress" (cols[2]); its neighbor "Ready" is a legal source.
        let col = s
            .update_column(
                &s.columns("ws1")[2].id.clone(),
                None,
                None,
                None,
                None,
                Some(Some("worker".into())),
                None,
                None,
            )
            .unwrap();
        assert_eq!(col.agent.as_deref(), Some("worker"));
        let t = s
            .create_task("ws1", "job", String::new(), None, Some("Ready"))
            .unwrap();
        s.commit().unwrap();
        // Moving into the bound column carries the binding + workspace.
        s.move_task(&t.id, &col.id).unwrap();
        let events = s.commit().unwrap();
        let moved = events.iter().find(|e| e.kind == "task.moved").unwrap();
        assert_eq!(moved.payload["column_agent"], "worker");
        assert_eq!(moved.payload["workspace"], "ws1");
        // Moving out carries no binding (Review is unbound).
        s.move_task(&t.id, "Review").unwrap();
        let events = s.commit().unwrap();
        let moved = events.iter().find(|e| e.kind == "task.moved").unwrap();
        assert!(moved.payload["column_agent"].is_null());
        // Creating straight into the bound column carries it too.
        let t2 = s
            .create_task("ws1", "job2", String::new(), None, Some(&col.id))
            .unwrap();
        let events = s.commit().unwrap();
        let created = events.iter().find(|e| e.kind == "task.created").unwrap();
        assert_eq!(created.payload["task"]["id"], t2.id);
        assert_eq!(created.payload["column_agent"], "worker");
        // Clearing the binding.
        let col = s
            .update_column(&col.id, None, None, None, None, Some(None), None, None)
            .unwrap();
        assert_eq!(col.agent, None);
        // Bad definition names are refused.
        assert!(
            s.update_column(
                &col.id,
                None,
                None,
                None,
                None,
                Some(Some("Not Kebab".into())),
                None,
                None
            )
            .is_err()
        );
    }

    #[test]
    fn column_script_binding_rides_events_and_is_exclusive() {
        let (_tmp, mut s) = store_ws1();
        s.commit().unwrap();
        let col_id = s.columns("ws1")[2].id.clone();
        let col = s
            .update_column(
                &col_id,
                None,
                None,
                None,
                None,
                None,
                Some(Some("lint".into())),
                None,
            )
            .unwrap();
        assert_eq!(col.script.as_deref(), Some("lint"));

        let t = s
            .create_task("ws1", "job", String::new(), None, Some("Ready"))
            .unwrap();
        s.commit().unwrap();
        s.move_task(&t.id, &col.id).unwrap();
        let events = s.commit().unwrap();
        let moved = events.iter().find(|e| e.kind == "task.moved").unwrap();
        assert_eq!(moved.payload["column_script"], "lint");
        assert!(moved.payload["column_agent"].is_null());

        let t2 = s
            .create_task("ws1", "job2", String::new(), None, Some(&col.id))
            .unwrap();
        let events = s.commit().unwrap();
        let created = events.iter().find(|e| e.kind == "task.created").unwrap();
        assert_eq!(created.payload["task"]["id"], t2.id);
        assert_eq!(created.payload["column_script"], "lint");

        // Queued entries withhold automation until a WIP slot opens.
        s.update_column(&col.id, None, None, None, None, None, None, Some(Some(1)))
            .unwrap();
        let t3 = s
            .create_task("ws1", "job3", String::new(), None, Some(&col.id))
            .unwrap();
        let events = s.commit().unwrap();
        let created = events.iter().find(|e| e.kind == "task.created").unwrap();
        assert!(created.payload["column_script"].is_null());
        s.move_task(&t.id, "Review").unwrap();
        s.commit().unwrap();
        s.move_task(&t2.id, "Review").unwrap();
        let events = s.commit().unwrap();
        let dequeued = events.iter().find(|e| e.kind == "task.dequeued").unwrap();
        assert_eq!(dequeued.payload["task"]["id"], t3.id);
        assert_eq!(dequeued.payload["column_script"], "lint");

        assert!(
            s.create_column(
                "ws1",
                "Gated",
                None,
                String::new(),
                None,
                Some("worker".into()),
                Some("lint".into()),
                None,
            )
            .is_err()
        );
        assert!(
            s.update_column(
                &col.id,
                None,
                None,
                None,
                None,
                Some(Some("worker".into())),
                None,
                None,
            )
            .is_err()
        );

        let col = s
            .update_column(
                &col.id,
                None,
                None,
                None,
                None,
                Some(Some("worker".into())),
                Some(None),
                None,
            )
            .unwrap();
        assert_eq!(col.agent.as_deref(), Some("worker"));
        assert!(col.script.is_none());
    }

    #[test]
    fn moving_hands_off_assignee() {
        let (_tmp, mut s) = store_ws1();
        s.register_agent(
            None,
            Some("dev"),
            Some("ws1".into()),
            None,
            None,
            None,
            None,
        )
        .unwrap();
        let t = s
            .create_task("ws1", "job", String::new(), None, Some("Ready"))
            .unwrap();
        s.assign_task(&t.id, "dev").unwrap();
        s.commit().unwrap();
        // The destination column owns the assignee: moving clears it.
        s.move_task(&t.id, "In Progress").unwrap();
        let task = s.task(&t.id).unwrap();
        assert_eq!(task.assignee, None);
        let events = s.commit().unwrap();
        assert!(
            events
                .iter()
                .any(|e| e.kind == "task.assigned" && e.payload["task"]["assignee"].is_null()),
            "hand-off emits an unassignment"
        );
    }

    #[test]
    fn wip_overflow_queues_fifo() {
        let (_tmp, mut s) = store_ws1();
        // Limit "In Progress" to 1 and bind an agent so dispatch is visible.
        let doing = s.resolve_column("ws1", "In Progress").unwrap().id.clone();
        s.update_column(
            &doing,
            None,
            None,
            None,
            None,
            Some(Some("worker".into())),
            None,
            Some(Some(1)),
        )
        .unwrap();
        let a = s
            .create_task("ws1", "a", String::new(), None, Some(&doing))
            .unwrap();
        assert_eq!(a.queued_at, None);
        s.commit().unwrap();
        // Overflow entries queue instead of being refused — by create…
        let b = s
            .create_task("ws1", "b", String::new(), None, Some(&doing))
            .unwrap();
        assert!(b.queued_at.is_some());
        let events = s.commit().unwrap();
        let created = events.iter().find(|e| e.kind == "task.created").unwrap();
        assert!(
            created.payload["column_agent"].is_null(),
            "queued entry must not dispatch"
        );
        assert!(events.iter().any(|e| e.kind == "task.queued"));
        // …and by move.
        let c = s
            .create_task("ws1", "c", String::new(), None, Some("Ready"))
            .unwrap();
        let c = s.move_task(&c.id, &doing).unwrap();
        assert!(c.queued_at.is_some());
        s.commit().unwrap();
        // Leaving frees a slot: the oldest queued card (b) dequeues with the
        // dispatch payload a fresh entry would carry.
        s.move_task(&a.id, "Review").unwrap();
        let events = s.commit().unwrap();
        let dq = events.iter().find(|e| e.kind == "task.dequeued").unwrap();
        assert_eq!(dq.payload["task"]["id"], b.id);
        assert_eq!(dq.payload["column_agent"], "worker");
        assert_eq!(dq.payload["workspace"], "ws1");
        assert!(s.task(&b.id).unwrap().queued_at.is_none());
        assert!(s.task(&c.id).unwrap().queued_at.is_some(), "FIFO");
        // Raising (here: clearing) the limit drains the queue.
        s.update_column(&doing, None, None, None, None, None, None, Some(None))
            .unwrap();
        let events = s.commit().unwrap();
        assert!(events.iter().any(|e| e.kind == "task.dequeued"));
        assert!(s.task(&c.id).unwrap().queued_at.is_none());
        // Zero is rejected.
        assert!(
            s.update_column(&doing, None, None, None, None, None, None, Some(Some(0)))
                .is_err()
        );
        // Reassign: the subtree lands in the target's first column, entries
        // beyond its free slots queued (root claims the slot first).
        let extra = s.create_board("ws1", "Small").unwrap();
        let first = s.columns(&extra.id)[0].id.clone();
        s.update_column(&first, None, None, None, None, None, None, Some(Some(1)))
            .unwrap();
        let root = s
            .create_task("ws1", "root", String::new(), None, None)
            .unwrap();
        let child = s
            .create_task("ws1", "child", String::new(), Some(root.id.clone()), None)
            .unwrap();
        let moved = s.reassign_task(&root.id, &extra.id, ACTOR_USER).unwrap();
        assert_eq!(moved.queued_at, None);
        assert!(s.task(&child.id).unwrap().queued_at.is_some());
    }

    #[test]
    fn blocked_cards_free_wip_slot_and_reenter_on_unblock() {
        let (_tmp, mut s) = store_ws1();
        let doing = s.resolve_column("ws1", "In Progress").unwrap().id.clone();
        s.update_column(
            &doing,
            None,
            None,
            None,
            None,
            Some(Some("worker".into())),
            None,
            Some(Some(1)),
        )
        .unwrap();
        let a = s
            .create_task("ws1", "a", String::new(), None, Some(&doing))
            .unwrap();
        let b = s
            .create_task("ws1", "b", String::new(), None, Some(&doing))
            .unwrap();
        assert!(b.queued_at.is_some());
        s.commit().unwrap();
        // Blocking the active card frees its slot: the queued card dequeues
        // with the dispatch payload a fresh entry would carry.
        let a = s
            .block_task(&a.id, "waiting on design", ACTOR_USER)
            .unwrap();
        assert!(a.blocked.is_some());
        let events = s.commit().unwrap();
        assert!(events.iter().any(|e| e.kind == "task.blocked"));
        let dq = events.iter().find(|e| e.kind == "task.dequeued").unwrap();
        assert_eq!(dq.payload["task"]["id"], b.id);
        assert_eq!(dq.payload["column_agent"], "worker");
        // Unblocking is a fresh entry: the column is full again (b holds the
        // slot), so the card queues instead of dispatching.
        let a = s.unblock_task(&a.id, ACTOR_USER).unwrap();
        assert!(a.blocked.is_none());
        assert!(a.queued_at.is_some());
        let events = s.commit().unwrap();
        let ub = events.iter().find(|e| e.kind == "task.unblocked").unwrap();
        assert!(
            ub.payload["column_agent"].is_null(),
            "queued re-entry must not dispatch"
        );
        assert!(events.iter().any(|e| e.kind == "task.queued"));
        // The queued re-entry dequeues normally when the slot frees.
        s.move_task(&b.id, "Review").unwrap();
        let events = s.commit().unwrap();
        let dq = events.iter().find(|e| e.kind == "task.dequeued").unwrap();
        assert_eq!(dq.payload["task"]["id"], a.id);
        // With a free slot the unblock dispatches the column binding.
        s.block_task(&a.id, "hold", ACTOR_USER).unwrap();
        s.commit().unwrap();
        let a = s.unblock_task(&a.id, ACTOR_USER).unwrap();
        assert_eq!(a.queued_at, None);
        let events = s.commit().unwrap();
        let ub = events.iter().find(|e| e.kind == "task.unblocked").unwrap();
        assert_eq!(ub.payload["column_agent"], "worker");
        assert_eq!(ub.payload["workspace"], "ws1");
    }

    #[test]
    fn blocked_cards_ride_out_of_flow() {
        let (_tmp, mut s) = store_ws1();
        let doing = s.resolve_column("ws1", "In Progress").unwrap().id.clone();
        s.update_column(&doing, None, None, None, None, None, None, Some(Some(1)))
            .unwrap();
        let a = s
            .create_task("ws1", "a", String::new(), None, Some(&doing))
            .unwrap();
        let b = s
            .create_task("ws1", "b", String::new(), None, Some(&doing))
            .unwrap();
        s.commit().unwrap();
        // Blocking a queued card just pulls it out of the queue; the active
        // card's slot is untouched and nothing dequeues.
        let b = s.block_task(&b.id, "later", ACTOR_USER).unwrap();
        assert!(b.queued_at.is_none());
        let events = s.commit().unwrap();
        assert!(!events.iter().any(|e| e.kind == "task.dequeued"));
        // A blocked card moved into a full column neither queues nor takes a
        // slot — blocked survives the move, and the WIP check waits for the
        // unblock.
        let c = s
            .create_task("ws1", "c", String::new(), None, Some("Ready"))
            .unwrap();
        s.block_task(&c.id, "parked", ACTOR_USER).unwrap();
        s.commit().unwrap();
        let c = s.move_task(&c.id, &doing).unwrap();
        assert!(c.blocked.is_some(), "blocked survives the move");
        assert_eq!(c.queued_at, None);
        let events = s.commit().unwrap();
        assert!(!events.iter().any(|e| e.kind == "task.queued"));
        // An assigned card never queues on unblock: it stays active with its
        // assignee (transiently over the limit) and carries no binding.
        let agent = s
            .register_agent(
                None,
                Some("dev"),
                Some("ws1".into()),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        s.assign_task(&c.id, &agent.id).unwrap();
        s.commit().unwrap();
        let c = s.unblock_task(&c.id, ACTOR_USER).unwrap();
        assert_eq!(c.queued_at, None);
        assert_eq!(c.assignee.as_deref(), Some(agent.id.as_str()));
        let events = s.commit().unwrap();
        let ub = events.iter().find(|e| e.kind == "task.unblocked").unwrap();
        assert!(ub.payload["column_agent"].is_null());
        assert!(!events.iter().any(|e| e.kind == "task.queued"));
    }

    #[test]
    fn question_block_and_answer_follow_wip_reentry() {
        let (_tmp, mut s) = store_ws1();
        let agent = s
            .register_agent(
                None,
                Some("dev"),
                Some("ws1".into()),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let doing = s.resolve_column("ws1", "In Progress").unwrap().id.clone();
        s.update_column(&doing, None, None, None, None, None, None, Some(Some(1)))
            .unwrap();
        let a = s
            .create_task("ws1", "a", String::new(), None, Some(&doing))
            .unwrap();
        let b = s
            .create_task("ws1", "b", String::new(), None, Some(&doing))
            .unwrap();
        assert!(b.queued_at.is_some());
        s.commit().unwrap();
        // The auto-block frees the slot like a manual block.
        let a = s
            .add_question(&a.id, &agent.id, "How?", QuestionKind::Freetext, vec![])
            .unwrap();
        assert!(a.blocked.is_some());
        let events = s.commit().unwrap();
        let dq = events.iter().find(|e| e.kind == "task.dequeued").unwrap();
        assert_eq!(dq.payload["task"]["id"], b.id);
        // Answering the last question re-enters through the WIP check: the
        // column is full (b took the slot), so the unassigned card queues.
        let q = a.questions[0].id.clone();
        let a = s
            .answer_questions(
                &a.id,
                vec![AnswerInput {
                    question: q,
                    selected: vec![],
                    text: Some("like this".into()),
                    follow_up: None,
                }],
                ACTOR_USER,
            )
            .unwrap();
        assert!(a.blocked.is_none());
        assert!(a.queued_at.is_some());
        let events = s.commit().unwrap();
        assert!(events.iter().any(|e| e.kind == "task.unblocked"));
        assert!(events.iter().any(|e| e.kind == "task.queued"));
    }

    #[test]
    fn v2_state_migrates_in_place() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("state.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "version": 2,
                "seq": 7,
                "boards": [{"id": "ws1", "created_at": "2026-01-01T00:00:00Z"}],
                "default_columns": [{"name": "Todo", "status": "todo"}],
                "columns": [{"id": "c-1", "board": "ws1", "name": "Todo", "order": 0, "status": "todo"}],
                "agents": [],
                "tasks": [{
                    "id": "t-a1b2c3d4e5f6",
                    "board": "ws1",
                    "title": "legacy repository task",
                    "description": "",
                    "column": "c-1",
                    "repository": "aciddog",
                    "tags": [],
                    "worklog": [],
                    "created_at": "2026-01-01T00:00:00Z",
                    "updated_at": "2026-01-01T00:00:00Z"
                }],
                "messages": [],
            }))
            .unwrap(),
        )
        .unwrap();
        let s = Store::load_or_init(&path).unwrap();
        assert_eq!(s.seq(), 7, "state kept, not reset");
        assert!(!path.with_extension("json.bak").exists());
        let boards = s.boards(Some("ws1"));
        assert_eq!(boards.len(), 1);
        assert_eq!(boards[0].workspace, "ws1");
        assert_eq!(boards[0].name, DEFAULT_BOARD_NAME);
        assert_eq!(s.columns("ws1")[0].agent, None);
        assert_eq!(
            s.task("t-a1b2c3d4e5f6").unwrap().worktree.as_deref(),
            Some("t-a1b2c3d4e5f6")
        );
    }

    #[test]
    fn task_owned_registration_claims_and_conditionally_releases() {
        let (_tmp, mut s) = store_ws1();
        let task = s
            .create_task("ws1", "owned", String::new(), None, None)
            .unwrap();
        let agent = s
            .register_agent_for_task(
                None,
                Some("worker-t-1"),
                "ws1".into(),
                Some("claude".into()),
                Some("/tmp".into()),
                Some(42),
                Some("/tmp/42.sock".into()),
                &task.id,
                Some("worker".into()),
            )
            .unwrap();
        assert_eq!(
            s.task(&task.id).unwrap().assignee.as_deref(),
            Some(agent.id.as_str())
        );
        assert_eq!(agent.definition.as_deref(), Some("worker"));
        // Re-registration by id is idempotent while the ticket is still owned.
        s.register_agent_for_task(
            Some(&agent.id),
            None,
            "ws1".into(),
            None,
            None,
            Some(42),
            None,
            &task.id,
            Some("worker".into()),
        )
        .unwrap();
        assert!(!s.release_task(&task.id, "a-someone-else").unwrap());
        assert!(s.release_task(&task.id, &agent.id).unwrap());
        assert_eq!(s.task(&task.id).unwrap().assignee, None);
    }

    #[test]
    fn v3_state_migrates_in_place() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("state.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "version": 3,
                "seq": 11,
                "boards": [{"id": "ws1", "workspace": "ws1", "name": "Main", "created_at": "2026-01-01T00:00:00Z"}],
                "default_columns": [{"name": "Todo", "status": "todo"}, {"name": "Done", "status": "done"}],
                "columns": [
                    {"id": "c-1", "board": "ws1", "name": "Todo", "order": 0, "status": "todo"},
                    {"id": "c-2", "board": "ws1", "name": "Done", "order": 1, "status": "done"},
                ],
                "agents": [],
                "tasks": [],
                "messages": [],
            }))
            .unwrap(),
        )
        .unwrap();
        let s = Store::load_or_init(&path).unwrap();
        assert_eq!(s.seq(), 11, "state kept, not reset");
        assert!(!path.with_extension("json.bak").exists());
        // Stale status keys drop; column order decides done-ness.
        let cols = s.columns("ws1");
        assert_eq!(cols.len(), 2);
        assert_eq!(s.done_column("ws1").unwrap().id, "c-2");
        assert_eq!(cols[0].transitions, None);
    }

    #[test]
    fn load_clears_queued_at_on_blocked_cards() {
        // Older states could hold blocked+queued cards (blocking didn't
        // clear the queue position); blocked now supersedes queued.
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("state.json");
        std::fs::write(
            &path,
            serde_json::to_vec(&serde_json::json!({
                "version": 4,
                "seq": 3,
                "boards": [{"id": "ws1", "workspace": "ws1", "name": "Main", "created_at": "2026-01-01T00:00:00Z"}],
                "default_columns": [{"name": "Todo"}],
                "columns": [{"id": "c-1", "board": "ws1", "name": "Todo", "order": 0}],
                "agents": [],
                "tasks": [{
                    "id": "t-a1b2c3d4e5f6",
                    "board": "ws1",
                    "title": "stuck",
                    "description": "",
                    "column": "c-1",
                    "tags": [],
                    "worklog": [],
                    "blocked": {"reason": "old", "by": "user", "at": "2026-01-01T00:00:00Z"},
                    "queued_at": "2026-01-01T00:00:00Z",
                    "created_at": "2026-01-01T00:00:00Z",
                    "updated_at": "2026-01-01T00:00:00Z"
                }],
                "messages": [],
            }))
            .unwrap(),
        )
        .unwrap();
        let s = Store::load_or_init(&path).unwrap();
        let t = s.task("t-a1b2c3d4e5f6").unwrap();
        assert!(t.blocked.is_some());
        assert_eq!(t.queued_at, None);
    }

    #[test]
    fn block_and_unblock_flow() {
        let (_tmp, mut s) = store_ws1();
        let agent = s
            .register_agent(
                None,
                Some("dev"),
                Some("ws1".into()),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let t = s
            .create_task("ws1", "stuck", String::new(), None, None)
            .unwrap();
        s.commit().unwrap();
        assert!(s.block_task(&t.id, "  ", &agent.id).is_err());
        let blocked = s.block_task(&t.id, "needs prod creds", &agent.id).unwrap();
        let info = blocked.blocked.as_ref().unwrap();
        assert_eq!(info.reason, "needs prod creds");
        assert_eq!(info.by, agent.id);
        assert!(
            blocked
                .worklog
                .iter()
                .any(|w| w.text == "blocked: needs prod creds")
        );
        let events = s.commit().unwrap();
        assert!(events.iter().any(|e| e.kind == "task.blocked"));
        // Unblock clears it; idempotent afterwards.
        let un = s.unblock_task(&t.id, ACTOR_USER).unwrap();
        assert!(un.blocked.is_none());
        let events = s.commit().unwrap();
        assert!(events.iter().any(|e| e.kind == "task.unblocked"));
        s.unblock_task(&t.id, ACTOR_USER).unwrap();
        // With unanswered questions, manual unblock is refused.
        s.add_question(
            &t.id,
            &agent.id,
            "Which env?",
            QuestionKind::SingleSelect,
            vec!["dev".into(), "prod".into()],
        )
        .unwrap();
        assert!(matches!(
            s.unblock_task(&t.id, ACTOR_USER).unwrap_err(),
            StoreError::Conflict(_)
        ));
    }

    #[test]
    fn questions_auto_block_and_answer_sends_mail() {
        let (_tmp, mut s) = store_ws1();
        let agent = s
            .register_agent(
                None,
                Some("dev"),
                Some("ws1".into()),
                None,
                None,
                None,
                None,
            )
            .unwrap();
        let t = s
            .create_task("ws1", "ambiguous", String::new(), None, None)
            .unwrap();
        s.assign_task(&t.id, &agent.id).unwrap();
        s.commit().unwrap();
        // Validation: select kinds need options, others refuse them.
        assert!(
            s.add_question(&t.id, &agent.id, "Pick", QuestionKind::SingleSelect, vec![])
                .is_err()
        );
        assert!(
            s.add_question(
                &t.id,
                &agent.id,
                "Sure?",
                QuestionKind::Boolean,
                vec!["yes".into(), "no".into()]
            )
            .is_err()
        );
        // Asking auto-blocks.
        let task = s
            .add_question(
                &t.id,
                &agent.id,
                "Which db?",
                QuestionKind::SingleSelect,
                vec!["sqlite".into(), "postgres".into()],
            )
            .unwrap();
        assert!(task.blocked.is_some());
        let events = s.commit().unwrap();
        assert!(events.iter().any(|e| e.kind == "task.question.added"));
        assert!(events.iter().any(|e| e.kind == "task.blocked"));
        let q1 = task.questions[0].id.clone();
        let task = s
            .add_question(
                &t.id,
                &agent.id,
                "Anything else?",
                QuestionKind::Freetext,
                vec![],
            )
            .unwrap();
        let q2 = task.questions[1].id.clone();
        s.commit().unwrap();
        // Answer validation.
        let bad = |question: &str, selected: Vec<&str>, text: Option<&str>| AnswerInput {
            question: question.into(),
            selected: selected.into_iter().map(String::from).collect(),
            text: text.map(String::from),
            follow_up: None,
        };
        assert!(
            s.answer_questions(&t.id, vec![bad(&q1, vec!["mysql"], None)], ACTOR_USER)
                .is_err(),
            "unknown option"
        );
        assert!(
            s.answer_questions(&t.id, vec![bad(&q2, vec![], None)], ACTOR_USER)
                .is_err(),
            "freetext needs text"
        );
        // Answering one keeps the card blocked.
        let task = s
            .answer_questions(
                &t.id,
                vec![AnswerInput {
                    question: q1.clone(),
                    selected: vec!["sqlite".into()],
                    text: Some("prefer WAL mode".into()),
                    follow_up: Some("Should reads go through a cache?".into()),
                }],
                ACTOR_USER,
            )
            .unwrap();
        assert!(task.blocked.is_some());
        assert!(s.list_mail(&agent.id, true).is_empty(), "no mail yet");
        // Re-answering is refused.
        assert!(matches!(
            s.answer_questions(&t.id, vec![bad(&q1, vec!["sqlite"], None)], ACTOR_USER)
                .unwrap_err(),
            StoreError::Conflict(_)
        ));
        s.commit().unwrap();
        // Answering the last one unblocks and mails the assignee the Q&A.
        let task = s
            .answer_questions(
                &t.id,
                vec![AnswerInput {
                    question: q2.clone(),
                    selected: vec![],
                    text: Some("No, ship it".into()),
                    follow_up: None,
                }],
                ACTOR_USER,
            )
            .unwrap();
        assert!(task.blocked.is_none());
        let events = s.commit().unwrap();
        assert!(events.iter().any(|e| e.kind == "task.unblocked"));
        assert!(events.iter().any(|e| e.kind == "message.sent"));
        let mail = s.list_mail(&agent.id, true);
        assert_eq!(mail.len(), 1);
        assert_eq!(mail[0].from, ACTOR_SYSTEM);
        assert_eq!(mail[0].task.as_deref(), Some(t.id.as_str()));
        assert!(mail[0].body.contains("Which db?"));
        assert!(mail[0].body.contains("sqlite"));
        assert!(mail[0].body.contains("prefer WAL mode"));
        assert!(mail[0].body.contains("Should reads go through a cache?"));
        // Unassigned tasks answer fine without mail.
        let t2 = s
            .create_task("ws1", "solo", String::new(), None, None)
            .unwrap();
        let task = s
            .add_question(&t2.id, &agent.id, "Really?", QuestionKind::Boolean, vec![])
            .unwrap();
        let q = task.questions[0].id.clone();
        let answered = s
            .answer_questions(
                &t2.id,
                vec![AnswerInput {
                    question: q,
                    selected: vec!["yes".into()],
                    text: None,
                    follow_up: None,
                }],
                ACTOR_USER,
            )
            .unwrap();
        assert!(answered.blocked.is_none());
        assert_eq!(s.list_mail(&agent.id, true).len(), 1, "no extra mail");
    }
}
