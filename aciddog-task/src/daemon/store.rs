use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dirs::ensure_private_dir;
use crate::model::{
    ACTOR_SYSTEM, ACTOR_USER, Agent, AgentStatus, Board, Column, ColumnStatus, DefaultColumn,
    DefaultTag, MailboxStatus, Message, Tag, Task, WorklogEntry, default_column_seed,
    default_tag_seed, gen_id, now_iso, validate_board_id, validate_name, validate_tag,
};

/// Bump when the persisted shape changes incompatibly. There is no migration:
/// an old file is renamed to `state.json.bak` and the daemon starts fresh.
const STATE_VERSION: u32 = 2;

/// The entire persisted document. One file, one atomic write per mutation:
/// the daemon is the sole writer and the boards are human-scale.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    /// Monotonic change counter; every event carries the seq it produced.
    pub seq: u64,
    /// One board per web workspace, created lazily by `board.get`.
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
            Ok(bytes) => match serde_json::from_slice::<State>(&bytes) {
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

    /// Create the board if it doesn't exist, seeding columns from the
    /// defaults. Called by `board.get`, so boards appear lazily the first
    /// time a workspace's board is viewed.
    pub fn ensure_board(&mut self, id: &str) -> Result<()> {
        validate_board_id(id).map_err(invalid)?;
        if self.board_exists(id) {
            return Ok(());
        }
        self.state.boards.push(Board {
            id: id.to_string(),
            created_at: now_iso(),
        });
        for (idx, def) in self.state.default_columns.clone().iter().enumerate() {
            self.state.columns.push(Column {
                id: gen_id("c"),
                board: id.to_string(),
                name: def.name.clone(),
                order: idx as u32,
                status: def.status,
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
        self.emit("board.created", json!({"board": id}));
        Ok(())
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
    pub fn board(&self, id: &str) -> Value {
        let agents: Vec<&Agent> = self
            .state
            .agents
            .iter()
            .filter(|a| a.workspace.as_deref().is_none_or(|w| w == id))
            .collect();
        let tasks: Vec<&Task> = self.state.tasks.iter().filter(|t| t.board == id).collect();
        json!({
            "board": {"id": id},
            "columns": self.columns(id),
            "tags": self.tags(id),
            "tasks": tasks,
            "agents": agents,
            "seq": self.state.seq,
        })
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
        if task.board != workspace {
            return Err(invalid(format!(
                "task '{task_id}' belongs to board '{}', not '{workspace}'",
                task.board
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

    pub fn create_column(
        &mut self,
        board: &str,
        name: &str,
        after: Option<&str>,
        status: ColumnStatus,
    ) -> Result<Column> {
        if !self.board_exists(board) {
            return Err(not_found(format!("no board '{board}'")));
        }
        if name.trim().is_empty() || name.len() > 64 {
            return Err(invalid("column name must be 1-64 chars"));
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
            status,
        };
        self.state.columns.push(col.clone());
        self.emit("column.changed", json!({"column": col}));
        Ok(col)
    }

    /// Update a column by id. `order` repositions it within its board
    /// (0-based index into the board's column sequence, clamped).
    pub fn update_column(
        &mut self,
        id: &str,
        name: Option<String>,
        status: Option<ColumnStatus>,
        order: Option<u32>,
    ) -> Result<Column> {
        let board = self
            .column(id)
            .ok_or_else(|| not_found(format!("no column '{id}'")))?
            .board
            .clone();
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
            if let Some(s) = status {
                c.status = s;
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
        Ok(col)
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
        self.state.columns.retain(|c| c.id != col.id);
        self.emit(
            "column.changed",
            json!({"column_id": col.id, "removed": true}),
        );
        Ok(col)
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
                .id
                .clone(),
            None => self
                .columns(board)
                .first()
                .map(|c| c.id.clone())
                .ok_or_else(|| invalid("board has no columns"))?,
        };
        self.validate_task_metadata(board, repository.as_deref(), &tags)?;
        let now = now_iso();
        let task = Task {
            id: gen_id("t"),
            board: board.to_string(),
            parent,
            title: title.to_string(),
            description,
            column,
            assignee: None,
            repository,
            tags,
            worklog: Vec::new(),
            created_at: now.clone(),
            updated_at: now,
        };
        self.state.tasks.push(task.clone());
        self.emit("task.created", json!({"task": task}));
        Ok(task)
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
                task.updated_at = now_iso();
                changed.push(task.id.clone());
            }
        }
        for id in &changed {
            self.emit("task.updated", json!({"task_id": id}));
        }
        Ok(changed.len() as u32)
    }

    /// Move a task to another column on its board. Movement is free; the
    /// column's `status` carries the workflow meaning.
    pub fn move_task(&mut self, id: &str, to_key: &str) -> Result<Task> {
        let task = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .clone();
        let to = self
            .resolve_column(&task.board, to_key)
            .ok_or_else(|| not_found(format!("no column '{to_key}' on board '{}'", task.board)))?
            .id
            .clone();
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .expect("task resolved above");
        t.column = to;
        t.updated_at = now_iso();
        let task = t.clone();
        self.emit("task.moved", json!({"task": task}));
        Ok(task)
    }

    /// Assign to an agent. Names resolve within the task's board scope
    /// (workspace == board or unscoped); an agent bound to another workspace
    /// is refused.
    pub fn assign_task(&mut self, id: &str, agent_key: &str) -> Result<Task> {
        let board = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .board
            .clone();
        let agent = self.resolve_agent_scoped(agent_key, &board)?.clone();
        if let Some(w) = &agent.workspace
            && w != &board
        {
            return Err(invalid(format!(
                "agent '{}' belongs to workspace '{w}', not '{board}'",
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

    /// Like `resolve_agent`, but name matches prefer the board's scope: an
    /// unambiguous match among (workspace == board or unscoped) agents wins
    /// even when the name also exists in other workspaces.
    fn resolve_agent_scoped(&self, key: &str, board: &str) -> Result<&Agent> {
        if let Some(a) = self.state.agents.iter().find(|a| a.id == key) {
            return Ok(a);
        }
        let mut scoped = self
            .state
            .agents
            .iter()
            .filter(|a| a.name == key && a.workspace.as_deref().is_none_or(|w| w == board));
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

    /// Move a task (and its subtasks) to another workspace's board. Everything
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
        let first_column = self
            .columns(board)
            .first()
            .map(|c| c.id.clone())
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

        let now = now_iso();
        let old_board = task.board.clone();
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
            t.tags = mapped_tags;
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
        }
        Ok(self.task(id).expect("task exists").clone())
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
        self.state.tasks.retain(|t| t.id != id);
        self.emit("task.deleted", json!({"task_id": id}));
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
        assert_eq!(cols[4].status, ColumnStatus::Done);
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
    fn movement_is_free_within_a_board() {
        let (_tmp, mut s) = store_ws1();
        let t = s
            .create_task("ws1", "a", String::new(), None, None)
            .unwrap();
        // Straight from Backlog to Done — no transition rules.
        s.move_task(&t.id, "Done").unwrap();
        let done = s.resolve_column("ws1", "Done").unwrap();
        assert_eq!(s.task(&t.id).unwrap().column, done.id);
        assert_eq!(done.status, ColumnStatus::Done);
        // And back.
        s.move_task(&t.id, "Backlog").unwrap();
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
                status: ColumnStatus::InProgress,
            },
            DefaultColumn {
                name: "Later".into(),
                status: ColumnStatus::Todo,
            },
        ])
        .unwrap();
        s.ensure_board("ws9").unwrap();
        let cols = s.columns("ws9");
        assert_eq!(cols.len(), 2);
        assert_eq!(cols[0].name, "Now");
        assert_eq!(cols[0].status, ColumnStatus::InProgress);
        // Validation.
        assert!(s.set_default_columns(vec![]).is_err());
        assert!(
            s.set_default_columns(vec![
                DefaultColumn {
                    name: "A".into(),
                    status: ColumnStatus::Todo
                },
                DefaultColumn {
                    name: "a".into(),
                    status: ColumnStatus::Todo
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
        let b = s.board("ws1");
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
            .create_column("ws1", "Blocked", Some("Ready"), ColumnStatus::Todo)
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
        s.create_column("ws2", "Blocked", None, ColumnStatus::Todo)
            .unwrap();
        // Duplicate within the board is not.
        assert!(matches!(
            s.create_column("ws1", "blocked", None, ColumnStatus::Todo)
                .unwrap_err(),
            StoreError::Conflict(_)
        ));
        // Reorder: move Blocked to the front.
        s.update_column(&col.id, None, None, Some(0)).unwrap();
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
        // Status edit.
        let updated = s
            .update_column(&col.id, None, Some(ColumnStatus::InProgress), None)
            .unwrap();
        assert_eq!(updated.status, ColumnStatus::InProgress);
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
        assert_eq!(task.tags, vec![tag.id.clone()]);
        s.delete_tag(&tag.id).unwrap();
        assert!(s.task(&task.id).unwrap().tags.is_empty());
        assert_eq!(s.reconcile_repositories("ws1", &[]).unwrap(), 1);
        assert_eq!(s.task(&task.id).unwrap().repository, None);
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
        assert_eq!(moved.tags, vec![target.id]);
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
}
