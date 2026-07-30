use serde_json::json;

use super::{Result, Store, StoreError, invalid, not_found};
use crate::model::{
    Agent, AgentStatus, MailboxStatus, gen_id, now_iso, validate_board_id, validate_name,
};

/// Parameters for [`Store::register_agent`].
#[derive(Debug, Default)]
pub struct RegisterAgentParams<'a> {
    pub id: Option<&'a str>,
    pub name: Option<&'a str>,
    pub workspace: Option<String>,
    pub harness: Option<String>,
    pub cwd: Option<String>,
    pub run_pid: Option<u32>,
    pub run_socket: Option<String>,
    /// The recorded route was proven live and belongs to a *different*
    /// process than this caller: keep it. See [`Store::register_agent`].
    pub incumbent_route_live: bool,
}

/// Parameters for [`Store::register_agent_for_task`].
#[derive(Debug)]
pub struct RegisterAgentForTaskParams<'a> {
    pub id: Option<&'a str>,
    pub name: Option<&'a str>,
    pub workspace: String,
    pub harness: Option<String>,
    pub cwd: Option<String>,
    pub run_pid: Option<u32>,
    pub run_socket: Option<String>,
    pub task_id: &'a str,
    pub definition: Option<String>,
    /// See [`RegisterAgentParams::incumbent_route_live`].
    pub incumbent_route_live: bool,
}

impl Store {
    // ----- agents ----------------------------------------------------------

    /// The route (`run_pid`, `run_socket`) currently recorded for the agent a
    /// register with these keys would resolve to. Mirrors `register_agent`'s
    /// own resolution so the caller's liveness probe targets exactly the
    /// record the register is about to touch. `None` when the register would
    /// create a fresh agent or the record has no recorded pid.
    pub fn registered_route(
        &self,
        id: Option<&str>,
        name: Option<&str>,
        workspace: Option<&str>,
    ) -> Option<(u32, Option<String>)> {
        let agent = match (id, name) {
            (Some(id), _) => self.state.agents.iter().find(|a| a.id == id),
            (None, Some(name)) => self
                .state
                .agents
                .iter()
                .find(|a| a.name == name && a.workspace.as_deref() == workspace),
            (None, None) => None,
        }?;
        agent.run_pid.map(|pid| (pid, agent.run_socket.clone()))
    }

    /// Upsert. With `id` an existing agent re-announces itself and goes
    /// Online; with `name`, identity is (name, workspace) — the same
    /// definition name in two workspaces is two agents.
    ///
    /// `incumbent_route_live` is the caller's verdict on the recorded route
    /// (see [`Store::registered_route`] and `monitor::route_alive`): when set,
    /// the session facts — which *process* this agent is — are left alone and
    /// only the registration itself lands, so a second process cannot repoint
    /// a live agent's route at itself and cost the daemon its only route to the
    /// real session. It reaches here only for registers that carry a `name`:
    /// `rpc.rs` refuses an id-*only* register outright while the incumbent is
    /// live, since nothing but that agent's own session knows its id
    /// (t-4593a4d222d6).
    pub fn register_agent(&mut self, params: RegisterAgentParams<'_>) -> Result<Agent> {
        let RegisterAgentParams {
            id,
            name,
            workspace,
            harness,
            cwd,
            run_pid,
            run_socket,
            incumbent_route_live,
        } = params;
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
                // Session facts move only when this caller is (or replaces) the
                // recorded session; a live incumbent keeps them.
                if !incumbent_route_live {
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
                    task: None,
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
                task: None,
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
    pub fn register_agent_for_task(
        &mut self,
        params: RegisterAgentForTaskParams<'_>,
    ) -> Result<Agent> {
        let RegisterAgentForTaskParams {
            id,
            name,
            workspace,
            harness,
            cwd,
            run_pid,
            run_socket,
            task_id,
            definition,
            incumbent_route_live,
        } = params;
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
        let mut agent = self.register_agent(RegisterAgentParams {
            id,
            name,
            workspace: Some(workspace),
            harness,
            cwd,
            run_pid,
            run_socket,
            incumbent_route_live,
        })?;
        // The definition is a session fact too — which harness definition the
        // running process answers as — so a retained route keeps its own.
        if !incumbent_route_live
            && let Some(a) = self.state.agents.iter_mut().find(|a| a.id == agent.id)
        {
            a.definition = definition;
            // Record the ticket this instance was spawned for. Write-once: a
            // re-announcing instance keeps the ticket it started on, and a
            // workspace definition's long-lived mailbox never takes one at
            // all — an agent that owns a mailbox outlives every ticket, and
            // whoever consumes this field may stop the process it names.
            if a.task.is_none() && a.mailbox_status.is_none() {
                a.task = Some(task_id.to_string());
            }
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
}
