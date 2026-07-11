use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::dirs::ensure_private_dir;
use crate::model::{
    ACTOR_SYSTEM, ACTOR_USER, Agent, AgentKind, AgentStatus, AgentTemplate, Column, Message, Task,
    WorklogEntry, can_move, default_board, gen_id, now_iso, validate_name,
};

/// The entire persisted document. One file, one atomic write per mutation:
/// the daemon is the sole writer and a board is human-scale.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    /// Monotonic change counter; every event carries the seq it produced.
    pub seq: u64,
    pub columns: Vec<Column>,
    pub agents: Vec<Agent>,
    pub templates: Vec<AgentTemplate>,
    pub tasks: Vec<Task>,
    pub messages: Vec<Message>,
}

impl Default for State {
    fn default() -> Self {
        State {
            version: 1,
            seq: 0,
            columns: default_board(),
            agents: Vec::new(),
            templates: Vec::new(),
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

/// An ephemeral agent that must be destroyed as a consequence of a mutation
/// (unassign, terminal-column move, task delete, deregister).
#[derive(Debug, Clone)]
pub struct Teardown {
    pub agent_id: String,
    pub reason: String,
    /// Task to worklog the destruction against, when it still exists.
    pub task_id: Option<String>,
}

#[derive(Debug)]
pub enum StoreError {
    NotFound(String),
    Invalid(String),
    Transition(String),
    Conflict(String),
    Io(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::NotFound(m)
            | StoreError::Invalid(m)
            | StoreError::Transition(m)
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
    /// Ephemeral agents the daemon must destroy, drained by `take_teardowns`.
    teardowns: Vec<Teardown>,
}

impl Store {
    /// Load `state.json`, seeding the default board when absent.
    pub fn load_or_init(path: &Path) -> anyhow::Result<Store> {
        let state = if path.exists() {
            let bytes = std::fs::read(path)?;
            serde_json::from_slice(&bytes)
                .map_err(|e| anyhow::anyhow!("failed to parse {}: {e}", path.display()))?
        } else {
            State::default()
        };
        Ok(Store {
            state,
            path: path.to_path_buf(),
            pending: Vec::new(),
            teardowns: Vec::new(),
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

    /// Discard uncommitted events/teardowns after a failed mutation.
    pub fn rollback_pending(&mut self) {
        self.pending.clear();
        self.teardowns.clear();
    }

    pub fn take_teardowns(&mut self) -> Vec<Teardown> {
        std::mem::take(&mut self.teardowns)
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

    /// Resolve an agent by id or (persistent) name.
    pub fn resolve_agent(&self, key: &str) -> Option<&Agent> {
        self.state
            .agents
            .iter()
            .find(|a| a.id == key)
            .or_else(|| self.state.agents.iter().find(|a| a.name == key))
    }

    pub fn resolve_template(&self, key: &str) -> Option<&AgentTemplate> {
        self.state
            .templates
            .iter()
            .find(|t| t.id == key)
            .or_else(|| self.state.templates.iter().find(|t| t.name == key))
    }

    /// Resolve a column by id or case-insensitive name.
    pub fn resolve_column(&self, key: &str) -> Option<&Column> {
        self.state.columns.iter().find(|c| c.id == key).or_else(|| {
            self.state
                .columns
                .iter()
                .find(|c| c.name.eq_ignore_ascii_case(key))
        })
    }

    pub fn task(&self, id: &str) -> Option<&Task> {
        self.state.tasks.iter().find(|t| t.id == id)
    }

    pub fn agents(&self) -> &[Agent] {
        &self.state.agents
    }

    pub fn templates(&self) -> &[AgentTemplate] {
        &self.state.templates
    }

    pub fn columns(&self) -> Vec<Column> {
        let mut cols = self.state.columns.clone();
        cols.sort_by_key(|c| c.order);
        cols
    }

    pub fn tasks(&self) -> &[Task] {
        &self.state.tasks
    }

    /// One consistent snapshot for the web UI.
    pub fn board(&self) -> Value {
        json!({
            "columns": self.columns(),
            "tasks": self.state.tasks,
            "agents": self.state.agents,
            "seq": self.state.seq,
        })
    }

    // ----- agents ----------------------------------------------------------

    /// Upsert. With `id` an existing (typically ephemeral) agent re-announces
    /// itself and goes Online; with `name` only, a persistent agent is
    /// created or refreshed.
    #[allow(clippy::too_many_arguments)]
    pub fn register_agent(
        &mut self,
        id: Option<&str>,
        name: Option<&str>,
        harness: Option<String>,
        cwd: Option<String>,
        run_pid: Option<u32>,
        run_socket: Option<String>,
    ) -> Result<Agent> {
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
                self.state.agents.iter().position(|a| a.name == name)
            }
            (None, None) => return Err(invalid("agent.register needs 'id' or 'name'")),
        };
        let agent = match idx {
            Some(i) => {
                let a = &mut self.state.agents[i];
                a.status = AgentStatus::Online;
                a.last_seen_at = now;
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
                    kind: AgentKind::Persistent,
                    status: AgentStatus::Online,
                    template: None,
                    harness,
                    cwd,
                    run_pid,
                    run_socket,
                    run_state: None,
                    spawned_pid: None,
                    respawned: false,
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

    /// Create the record for a template-spawned ephemeral agent (Offline until
    /// its aciddog-run session registers).
    pub fn create_ephemeral_agent(&mut self, template: &AgentTemplate) -> Agent {
        let now = now_iso();
        let id = gen_id("a");
        let agent = Agent {
            id: id.clone(),
            // Instance names are template-name + id suffix; not user-chosen,
            // so uniqueness comes from the id.
            name: format!("{}-{}", template.name, &id[2..8.min(id.len())]),
            kind: AgentKind::Ephemeral,
            status: AgentStatus::Offline,
            template: Some(template.id.clone()),
            harness: Some(template.harness.clone()),
            cwd: Some(template.cwd.clone()),
            run_pid: None,
            run_socket: None,
            run_state: None,
            spawned_pid: None,
            respawned: false,
            registered_at: now.clone(),
            last_seen_at: now,
        };
        self.state.agents.push(agent.clone());
        self.emit("agent.changed", json!({"agent": agent}));
        agent
    }

    pub fn set_spawned_pid(&mut self, agent_id: &str, pid: u32) -> Result<()> {
        let a = self
            .state
            .agents
            .iter_mut()
            .find(|a| a.id == agent_id)
            .ok_or_else(|| not_found(format!("no agent with id '{agent_id}'")))?;
        a.spawned_pid = Some(pid);
        let agent = a.clone();
        self.emit("agent.changed", json!({"agent": agent}));
        Ok(())
    }

    pub fn mark_respawned(&mut self, agent_id: &str) {
        if let Some(a) = self.state.agents.iter_mut().find(|a| a.id == agent_id) {
            a.respawned = true;
        }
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

    /// Deregister: persistent agents go Offline (registration kept); ephemeral
    /// agents are queued for teardown.
    pub fn deregister_agent(&mut self, key: &str) -> Result<Agent> {
        let agent = self
            .resolve_agent(key)
            .ok_or_else(|| not_found(format!("no agent '{key}'")))?
            .clone();
        match agent.kind {
            AgentKind::Persistent => self.set_agent_offline(&agent.id)?,
            AgentKind::Ephemeral => {
                let task_id = self
                    .state
                    .tasks
                    .iter()
                    .find(|t| t.assignee.as_deref() == Some(agent.id.as_str()))
                    .map(|t| t.id.clone());
                self.teardowns.push(Teardown {
                    agent_id: agent.id.clone(),
                    reason: "deregistered".into(),
                    task_id,
                });
            }
        }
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

    // ----- templates -------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn create_template(
        &mut self,
        name: &str,
        harness: String,
        cwd: String,
        args: Vec<String>,
        env: std::collections::BTreeMap<String, String>,
        boot_message: Option<String>,
        restart_on_crash: bool,
    ) -> Result<AgentTemplate> {
        validate_name(name).map_err(invalid)?;
        if self.state.templates.iter().any(|t| t.name == name) {
            return Err(StoreError::Conflict(format!(
                "template '{name}' already exists"
            )));
        }
        let tpl = AgentTemplate {
            id: gen_id("tpl"),
            name: name.to_string(),
            harness,
            cwd,
            args,
            env,
            boot_message,
            restart_on_crash,
            created_at: now_iso(),
        };
        self.state.templates.push(tpl.clone());
        self.emit("template.changed", json!({"template": tpl}));
        Ok(tpl)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_template(
        &mut self,
        key: &str,
        harness: Option<String>,
        cwd: Option<String>,
        args: Option<Vec<String>>,
        env: Option<std::collections::BTreeMap<String, String>>,
        boot_message: Option<Option<String>>,
        restart_on_crash: Option<bool>,
    ) -> Result<AgentTemplate> {
        let id = self
            .resolve_template(key)
            .ok_or_else(|| not_found(format!("no template '{key}'")))?
            .id
            .clone();
        let t = self
            .state
            .templates
            .iter_mut()
            .find(|t| t.id == id)
            .expect("template resolved above");
        if let Some(h) = harness {
            t.harness = h;
        }
        if let Some(c) = cwd {
            t.cwd = c;
        }
        if let Some(a) = args {
            t.args = a;
        }
        if let Some(e) = env {
            t.env = e;
        }
        if let Some(b) = boot_message {
            t.boot_message = b;
        }
        if let Some(r) = restart_on_crash {
            t.restart_on_crash = r;
        }
        let tpl = t.clone();
        self.emit("template.changed", json!({"template": tpl}));
        Ok(tpl)
    }

    pub fn delete_template(&mut self, key: &str) -> Result<AgentTemplate> {
        let tpl = self
            .resolve_template(key)
            .ok_or_else(|| not_found(format!("no template '{key}'")))?
            .clone();
        if self
            .state
            .agents
            .iter()
            .any(|a| a.template.as_deref() == Some(tpl.id.as_str()))
        {
            return Err(StoreError::Conflict(format!(
                "template '{}' has a live ephemeral agent",
                tpl.name
            )));
        }
        self.state.templates.retain(|t| t.id != tpl.id);
        self.emit(
            "template.changed",
            json!({"template_id": tpl.id, "removed": true}),
        );
        Ok(tpl)
    }

    // ----- columns ---------------------------------------------------------

    pub fn create_column(
        &mut self,
        name: &str,
        after: Option<&str>,
        terminal: bool,
    ) -> Result<Column> {
        if name.trim().is_empty() || name.len() > 64 {
            return Err(invalid("column name must be 1-64 chars"));
        }
        if self
            .state
            .columns
            .iter()
            .any(|c| c.name.eq_ignore_ascii_case(name))
        {
            return Err(StoreError::Conflict(format!(
                "column '{name}' already exists"
            )));
        }
        let order = match after {
            Some(key) => {
                let after_order = self
                    .resolve_column(key)
                    .ok_or_else(|| not_found(format!("no column '{key}'")))?
                    .order;
                // Shift everything after the anchor right.
                for c in &mut self.state.columns {
                    if c.order > after_order {
                        c.order += 1;
                    }
                }
                after_order + 1
            }
            None => self
                .state
                .columns
                .iter()
                .map(|c| c.order + 1)
                .max()
                .unwrap_or(0),
        };
        let col = Column {
            id: gen_id("c"),
            name: name.to_string(),
            order,
            transitions_to: Vec::new(),
            terminal,
        };
        self.state.columns.push(col.clone());
        self.emit("column.changed", json!({"column": col}));
        Ok(col)
    }

    pub fn update_column(
        &mut self,
        key: &str,
        name: Option<String>,
        terminal: Option<bool>,
        transitions_to: Option<Vec<String>>,
    ) -> Result<Column> {
        let id = self
            .resolve_column(key)
            .ok_or_else(|| not_found(format!("no column '{key}'")))?
            .id
            .clone();
        if let Some(ts) = &transitions_to {
            for t in ts {
                if !self.state.columns.iter().any(|c| &c.id == t) {
                    return Err(invalid(format!("unknown transition target '{t}'")));
                }
                if t == &id {
                    return Err(invalid("a column cannot transition to itself"));
                }
            }
        }
        let c = self
            .state
            .columns
            .iter_mut()
            .find(|c| c.id == id)
            .expect("column resolved above");
        if let Some(n) = name {
            if n.trim().is_empty() || n.len() > 64 {
                return Err(invalid("column name must be 1-64 chars"));
            }
            c.name = n;
        }
        if let Some(t) = terminal {
            c.terminal = t;
        }
        if let Some(ts) = transitions_to {
            c.transitions_to = ts;
        }
        let col = c.clone();
        self.emit("column.changed", json!({"column": col}));
        Ok(col)
    }

    pub fn delete_column(&mut self, key: &str) -> Result<Column> {
        let col = self
            .resolve_column(key)
            .ok_or_else(|| not_found(format!("no column '{key}'")))?
            .clone();
        if self.state.tasks.iter().any(|t| t.column == col.id) {
            return Err(StoreError::Conflict(format!(
                "column '{}' still has tasks",
                col.name
            )));
        }
        self.state.columns.retain(|c| c.id != col.id);
        for c in &mut self.state.columns {
            c.transitions_to.retain(|t| t != &col.id);
        }
        self.emit(
            "column.changed",
            json!({"column_id": col.id, "removed": true}),
        );
        Ok(col)
    }

    // ----- tasks -----------------------------------------------------------

    pub fn create_task(
        &mut self,
        title: &str,
        description: String,
        parent: Option<String>,
        column: Option<&str>,
    ) -> Result<Task> {
        if title.trim().is_empty() {
            return Err(invalid("task title must not be empty"));
        }
        if let Some(p) = &parent
            && self.task(p).is_none()
        {
            return Err(not_found(format!("no parent task '{p}'")));
        }
        let column = match column {
            Some(key) => self
                .resolve_column(key)
                .ok_or_else(|| not_found(format!("no column '{key}'")))?
                .id
                .clone(),
            None => self
                .columns()
                .first()
                .map(|c| c.id.clone())
                .ok_or_else(|| invalid("board has no columns"))?,
        };
        let now = now_iso();
        let task = Task {
            id: gen_id("t"),
            parent,
            title: title.to_string(),
            description,
            column,
            assignee: None,
            origin_template: None,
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
    ) -> Result<Task> {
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
        t.updated_at = now_iso();
        let task = t.clone();
        self.emit("task.updated", json!({"task": task}));
        Ok(task)
    }

    /// Move a task, enforcing the board's transition rules. Entering a
    /// terminal column queues teardown of an ephemeral assignee.
    pub fn move_task(&mut self, id: &str, to_key: &str) -> Result<Task> {
        let to = self
            .resolve_column(to_key)
            .ok_or_else(|| not_found(format!("no column '{to_key}'")))?
            .clone();
        let task = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .clone();
        can_move(&self.state.columns, &task.column, &to.id).map_err(StoreError::Transition)?;
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .expect("task resolved above");
        t.column = to.id.clone();
        t.updated_at = now_iso();
        let mut task = t.clone();
        self.emit("task.moved", json!({"task": task}));
        if to.terminal
            && let Some(assignee) = task.assignee.clone()
            && let Some(agent) = self.agent(&assignee)
            && agent.kind == AgentKind::Ephemeral
        {
            self.clear_assignee(id);
            self.teardowns.push(Teardown {
                agent_id: assignee,
                reason: format!("task {id} completed"),
                task_id: Some(id.to_string()),
            });
            task = self.task(id).expect("task exists").clone();
        }
        Ok(task)
    }

    /// Assign to an existing agent (manual targeting of ephemerals is refused;
    /// they belong to their spawning task).
    pub fn assign_task(&mut self, id: &str, agent_key: &str) -> Result<Task> {
        let agent = self
            .resolve_agent(agent_key)
            .ok_or_else(|| not_found(format!("no agent '{agent_key}'")))?
            .clone();
        if agent.kind == AgentKind::Ephemeral {
            return Err(invalid(
                "ephemeral agents cannot be assigned manually; assign a template instead",
            ));
        }
        self.assign_to_agent(id, &agent.id, None)
    }

    /// Low-level assignment used by both manual and template flows.
    pub fn assign_to_agent(
        &mut self,
        id: &str,
        agent_id: &str,
        origin_template: Option<String>,
    ) -> Result<Task> {
        let task = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?;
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
        t.assignee = Some(agent_id.to_string());
        t.origin_template = origin_template;
        t.updated_at = now_iso();
        let task = t.clone();
        self.emit("task.assigned", json!({"task": task}));
        Ok(task)
    }

    /// Unassign; queues teardown when the assignee was ephemeral.
    pub fn unassign_task(&mut self, id: &str) -> Result<Task> {
        let task = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .clone();
        let Some(assignee) = task.assignee.clone() else {
            return Ok(task); // already unassigned — idempotent
        };
        self.clear_assignee(id);
        if let Some(agent) = self.agent(&assignee)
            && agent.kind == AgentKind::Ephemeral
        {
            self.teardowns.push(Teardown {
                agent_id: assignee,
                reason: format!("unassigned from task {id}"),
                task_id: Some(id.to_string()),
            });
        }
        Ok(self.task(id).expect("task exists").clone())
    }

    fn clear_assignee(&mut self, id: &str) {
        if let Some(t) = self.state.tasks.iter_mut().find(|t| t.id == id) {
            t.assignee = None;
            t.origin_template = None;
            t.updated_at = now_iso();
            let task = t.clone();
            self.emit("task.assigned", json!({"task": task}));
        }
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
        let task = self.task(id).expect("checked above").clone();
        if let Some(assignee) = &task.assignee
            && let Some(agent) = self.agent(assignee)
            && agent.kind == AgentKind::Ephemeral
        {
            self.teardowns.push(Teardown {
                agent_id: assignee.clone(),
                reason: format!("task {id} deleted"),
                task_id: None, // the task is being deleted; nothing to worklog
            });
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
        });
        t.updated_at = now_iso();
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

    #[test]
    fn seeds_default_board_and_persists() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = tmp.path().join("state.json");
        let mut s = Store::load_or_init(&path).unwrap();
        assert_eq!(s.columns().len(), 5);
        let t = s.create_task("hello", String::new(), None, None).unwrap();
        assert_eq!(t.column, "c-backlog");
        let events = s.commit().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].kind, "task.created");
        // Reload sees the task and the seq.
        let s2 = Store::load_or_init(&path).unwrap();
        assert_eq!(s2.tasks().len(), 1);
        assert_eq!(s2.seq(), 1);
    }

    #[test]
    fn seq_is_monotonic_across_mutations() {
        let (_tmp, mut s) = store();
        let t = s.create_task("a", String::new(), None, None).unwrap();
        s.move_task(&t.id, "c-ready").unwrap();
        let events = s.commit().unwrap();
        let seqs: Vec<u64> = events.iter().map(|e| e.seq).collect();
        assert_eq!(seqs, vec![1, 2]);
    }

    #[test]
    fn transition_rules_are_enforced() {
        let (_tmp, mut s) = store();
        let t = s.create_task("a", String::new(), None, None).unwrap();
        let err = s.move_task(&t.id, "c-done").unwrap_err();
        assert!(matches!(err, StoreError::Transition(_)), "{err}");
        // Column resolution by name works too.
        s.move_task(&t.id, "Ready").unwrap();
        assert_eq!(s.task(&t.id).unwrap().column, "c-ready");
    }

    #[test]
    fn assign_and_unassign_persistent() {
        let (_tmp, mut s) = store();
        let agent = s
            .register_agent(None, Some("dev"), None, None, Some(1), None)
            .unwrap();
        let t = s.create_task("a", String::new(), None, None).unwrap();
        s.assign_task(&t.id, "dev").unwrap();
        let err = s.assign_task(&t.id, &agent.id).unwrap_err();
        assert!(matches!(err, StoreError::Conflict(_)));
        s.unassign_task(&t.id).unwrap();
        assert!(s.task(&t.id).unwrap().assignee.is_none());
        assert!(s.take_teardowns().is_empty());
    }

    #[test]
    fn terminal_move_tears_down_ephemeral_assignee() {
        let (_tmp, mut s) = store();
        let tpl = s
            .create_template(
                "worker",
                "claude".into(),
                "/tmp".into(),
                vec![],
                Default::default(),
                None,
                false,
            )
            .unwrap();
        let agent = s.create_ephemeral_agent(&tpl);
        let t = s.create_task("a", String::new(), None, None).unwrap();
        s.assign_to_agent(&t.id, &agent.id, Some(tpl.id.clone()))
            .unwrap();
        // Template delete refused while the instance lives.
        assert!(matches!(
            s.delete_template("worker").unwrap_err(),
            StoreError::Conflict(_)
        ));
        // Walk to done.
        s.move_task(&t.id, "c-ready").unwrap();
        s.move_task(&t.id, "c-in-progress").unwrap();
        s.move_task(&t.id, "c-review").unwrap();
        s.move_task(&t.id, "c-done").unwrap();
        let teardowns = s.take_teardowns();
        assert_eq!(teardowns.len(), 1);
        assert_eq!(teardowns[0].agent_id, agent.id);
        assert!(s.task(&t.id).unwrap().assignee.is_none());
        // Once the daemon removes the agent, the template can go.
        s.remove_agent(&agent.id).unwrap();
        s.delete_template("worker").unwrap();
    }

    #[test]
    fn subtasks_block_delete_unless_recursive() {
        let (_tmp, mut s) = store();
        let parent = s.create_task("p", String::new(), None, None).unwrap();
        s.create_task("c", String::new(), Some(parent.id.clone()), None)
            .unwrap();
        assert!(matches!(
            s.delete_task(&parent.id, false).unwrap_err(),
            StoreError::Conflict(_)
        ));
        s.delete_task(&parent.id, true).unwrap();
        assert!(s.tasks().is_empty());
    }

    #[test]
    fn mail_flow() {
        let (_tmp, mut s) = store();
        let agent = s
            .register_agent(None, Some("dev"), None, None, None, None)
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
    fn column_crud_and_rules() {
        let (_tmp, mut s) = store();
        let col = s.create_column("Blocked", Some("c-ready"), false).unwrap();
        assert_eq!(col.order, 2); // after ready
        // in-progress shifted right
        let cols = s.columns();
        let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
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
        // Wire it into the rules.
        s.update_column(
            "c-ready",
            None,
            None,
            Some(vec![
                "c-in-progress".into(),
                "c-backlog".into(),
                col.id.clone(),
            ]),
        )
        .unwrap();
        let t = s
            .create_task("a", String::new(), None, Some("Ready"))
            .unwrap();
        s.move_task(&t.id, "Blocked").unwrap();
        // Occupied columns can't be deleted.
        assert!(matches!(
            s.delete_column("Blocked").unwrap_err(),
            StoreError::Conflict(_)
        ));
        // Self-transitions rejected.
        assert!(
            s.update_column(&col.id, None, None, Some(vec![col.id.clone()]))
                .is_err()
        );
    }
}
