use serde_json::json;

use super::{AnswerInput, Result, Store, StoreError, invalid, not_found};
use crate::model::{
    ACTOR_SYSTEM, Agent, AgentStatus, Blocked, Column, QuestionAnswer, QuestionKind, Task,
    TaskQuestion, WorklogEntry, gen_id, now_iso,
};

/// Parameters for [`Store::create_task_with_metadata`].
#[derive(Debug)]
pub struct CreateTaskParams<'a> {
    pub board: &'a str,
    pub title: &'a str,
    pub description: String,
    pub parent: Option<String>,
    pub column: Option<&'a str>,
    pub repository: Option<String>,
    pub tags: Vec<String>,
}

/// One subtree [`Store::archive_column`] left on the board, and why.
#[derive(Debug, Clone)]
pub struct SkippedArchive {
    /// The card at the top of the skipped subtree.
    pub task: String,
    /// Stable, machine-readable-ish: `assigned`, `blocked`, `queued`,
    /// `open questions`, `agent running`, `subtask of a live card`,
    /// `subtask <id> not settled`.
    pub reason: String,
}

/// What one [`Store::archive_column`] call did: the cards it filed away (the
/// roots it archived, not every subtree member) and the subtrees it left.
#[derive(Debug, Clone, Default)]
pub struct ArchiveOutcome {
    pub archived: Vec<String>,
    pub skipped: Vec<SkippedArchive>,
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

impl Store {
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
        self.create_task_with_metadata(CreateTaskParams {
            board,
            title,
            description,
            parent,
            column,
            repository: None,
            tags: Vec::new(),
        })
    }

    pub fn create_task_with_metadata(&mut self, params: CreateTaskParams<'_>) -> Result<Task> {
        let CreateTaskParams {
            board,
            title,
            description,
            parent,
            column,
            repository,
            tags,
        } = params;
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
            attachments: Vec::new(),
            blocked: None,
            questions: Vec::new(),
            queued_at: queues.then(|| now.clone()),
            archived_at: None,
            agent_sessions: std::collections::BTreeMap::new(),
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
    /// they unblock; archived cards are off the board entirely, so holding a
    /// slot forever would stop queued cards ever promoting).
    fn active_count(&self, column_id: &str) -> usize {
        self.state
            .tasks
            .iter()
            .filter(|t| {
                t.column == column_id
                    && t.queued_at.is_none()
                    && t.blocked.is_none()
                    && t.archived_at.is_none()
            })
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
    pub(super) fn promote_queued(&mut self, column_id: &str) {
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
            // promote (blocking clears queued_at, but old state may not), and
            // neither do archived ones — they are off the board.
            let Some(next_id) = self
                .state
                .tasks
                .iter()
                .filter(|t| {
                    t.column == column_id
                        && t.queued_at.is_some()
                        && t.blocked.is_none()
                        && t.archived_at.is_none()
                })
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
        // Before the same-column early return below: a `task.done` on an
        // archived Done card would otherwise report success.
        self.ensure_not_archived(id)?;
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
        self.ensure_not_archived(id)?;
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

    pub(super) fn clear_assignee(&mut self, id: &str) {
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
        self.ensure_not_archived(id)?;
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
        let moving = self.subtree_ids(id);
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
        self.remove_attachment_dir(id);
        self.emit("task.deleted", json!({"task_id": id}));
        // The deleted card may have held a WIP slot a queued card wants.
        if let Some(col) = column {
            self.promote_queued(&col);
        }
        Ok(())
    }

    // ----- archive ---------------------------------------------------------

    /// The task plus every descendant, root first (breadth-first over the
    /// parent pointers). Iterative rather than recursive so it can be called
    /// from a `&mut self` method without re-borrowing.
    fn subtree_ids(&self, id: &str) -> Vec<String> {
        let mut ids = vec![id.to_string()];
        let mut i = 0;
        while i < ids.len() {
            let parent = ids[i].clone();
            ids.extend(
                self.state
                    .tasks
                    .iter()
                    .filter(|t| t.parent.as_deref() == Some(parent.as_str()))
                    .map(|t| t.id.clone()),
            );
            i += 1;
        }
        ids
    }

    /// Why `task` cannot be filed off the board from `column_id`, or `None`
    /// when it is settled.
    ///
    /// The online-agent check is not implied by `assignee`: `Agent::task` is
    /// stamped once at registration and column dispatch clears the assignee
    /// before the instance registers, so a card can read as unassigned while
    /// an instance for it is still coming up.
    fn unsettled_reason(&self, task: &Task, column_id: &str) -> Option<&'static str> {
        if task.archived_at.is_some() {
            return Some("already archived");
        }
        if task.column != column_id {
            return Some("not in the column");
        }
        if task.assignee.is_some() {
            return Some("assigned");
        }
        if task.blocked.is_some() {
            return Some("blocked");
        }
        if task.queued_at.is_some() {
            return Some("queued");
        }
        if task.questions.iter().any(|q| q.answer.is_none()) {
            return Some("open questions");
        }
        if self
            .state
            .agents
            .iter()
            .any(|a| a.status == AgentStatus::Online && a.task.as_deref() == Some(task.id.as_str()))
        {
            return Some("agent running");
        }
        None
    }

    /// Archive every settled root subtree sitting in `column_id` (the board's
    /// Done column, from the board UI's point of view).
    ///
    /// Archiving is subtree-atomic: a candidate is a card in the column with
    /// no parent, and it files away only if it *and every descendant* are in
    /// the column and settled — otherwise the whole subtree stays and is
    /// reported in `skipped`. A subtask whose parent is not in the column is
    /// never archived on its own: the parent card renders `done/total
    /// subtasks` from the board snapshot, so hiding a child would silently
    /// change a live parent's counter and leave the child reachable only out
    /// of context. The resulting invariant — a live parent never has an
    /// archived child — is what lets `task.get`'s children and the detail
    /// drawer's subtask list stay as they are.
    ///
    /// An empty column, or one where nothing is settled, is `Ok` with nothing
    /// archived; only an unknown column is an error.
    pub fn archive_column(&mut self, column_id: &str) -> Result<ArchiveOutcome> {
        let col = self
            .column(column_id)
            .ok_or_else(|| not_found(format!("no column '{column_id}'")))?
            .clone();
        let board = col.board.clone();
        let mut outcome = ArchiveOutcome::default();
        let mut members = Vec::new();

        // Already-archived cards are not candidates: re-archiving a column is
        // a no-op, not a pile of "already archived" skips.
        let candidates: Vec<(String, Option<String>)> = self
            .state
            .tasks
            .iter()
            .filter(|t| t.column == col.id && t.archived_at.is_none())
            .map(|t| (t.id.clone(), t.parent.clone()))
            .collect();
        for (id, parent) in candidates {
            if parent.is_some() {
                // Its root either archives with it (same column) or holds it
                // here; either way the subtree, not the child, is the unit.
                let root_in_column = parent
                    .as_deref()
                    .and_then(|p| self.task(p))
                    .is_some_and(|p| p.column == col.id && p.archived_at.is_none());
                if !root_in_column {
                    outcome.skipped.push(SkippedArchive {
                        task: id,
                        reason: "subtask of a live card".into(),
                    });
                }
                continue;
            }
            let subtree = self.subtree_ids(&id);
            let mut blocker = None;
            for tid in &subtree {
                let task = self.task(tid).expect("collected from the store");
                if let Some(reason) = self.unsettled_reason(task, &col.id) {
                    blocker = Some(if tid == &id {
                        reason.to_string()
                    } else {
                        format!("subtask {tid} not settled")
                    });
                    break;
                }
            }
            match blocker {
                Some(reason) => outcome.skipped.push(SkippedArchive { task: id, reason }),
                None => {
                    outcome.archived.push(id);
                    members.extend(subtree);
                }
            }
        }

        if members.is_empty() {
            return Ok(outcome);
        }
        // One timestamp for the whole batch: a subtree filed together sorts
        // together in the archives list.
        let now = now_iso();
        for tid in &members {
            let t = self
                .state
                .tasks
                .iter_mut()
                .find(|t| &t.id == tid)
                .expect("collected above");
            t.archived_at = Some(now.clone());
            t.updated_at = now.clone();
        }
        // One event for the batch, not one per card. `board` is required: the
        // web bridge scopes its refetch by it and a boardless event makes
        // every open UI refetch instead of the right one.
        self.emit(
            "task.archived",
            json!({
                "board": board,
                "column": col.id,
                "task_ids": members,
                "count": members.len(),
                "skipped": outcome.skipped.len(),
            }),
        );
        // Freeing WIP slots is the whole point of a column having a limit.
        self.promote_queued(&col.id);
        Ok(outcome)
    }

    /// Restore `id` and every descendant to the board. Not archived → no-op,
    /// like `unarchive_mail`.
    ///
    /// The cards reappear in the column they were archived from. A full WIP
    /// limit there does *not* re-queue them: unarchiving is a deliberate
    /// manual act on cards that were finished, and Done — the intended
    /// target — is where a queue position would mean the least.
    pub fn unarchive_task(&mut self, id: &str) -> Result<Vec<Task>> {
        let task = self
            .task(id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?
            .clone();
        if task.archived_at.is_none() {
            return Ok(Vec::new());
        }
        if let Some(parent) = task
            .parent
            .as_deref()
            .filter(|p| self.task(p).is_some_and(|p| p.archived_at.is_some()))
        {
            return Err(StoreError::Conflict(format!(
                "task '{id}' is a subtask of archived '{parent}'; unarchive the parent"
            )));
        }
        let now = now_iso();
        let mut restored = Vec::new();
        for tid in self.subtree_ids(id) {
            let t = self
                .state
                .tasks
                .iter_mut()
                .find(|t| t.id == tid)
                .expect("collected from the store");
            if t.archived_at.is_none() {
                continue;
            }
            t.archived_at = None;
            t.updated_at = now.clone();
            restored.push(t.clone());
        }
        let root = self.task(id).expect("task exists").clone();
        let ids: Vec<String> = restored.iter().map(|t| t.id.clone()).collect();
        self.emit("task.unarchived", json!({"task": root, "task_ids": ids}));
        Ok(restored)
    }

    /// Archived cards refuse the board-state ops (move, assign, done, block,
    /// unblock, ask, reassign): a card that is off the board must not change
    /// column or pick up an agent behind the board's back. Reading and
    /// maintaining one — `task.get`, `task.update`, worklog, attachments,
    /// delete — stays allowed, which is what makes the archive readable.
    pub(super) fn ensure_not_archived(&self, id: &str) -> Result<()> {
        if self.task(id).is_some_and(|t| t.archived_at.is_some()) {
            return Err(StoreError::Conflict(format!(
                "task '{id}' is archived; unarchive it first"
            )));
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

    /// Record the harness-native session id an agent definition used on
    /// this task, so a later spawn of the same definition can resume it.
    /// An empty session_id clears the mapping (a resumed spawn that failed
    /// on a stale id retires it this way).
    pub fn set_agent_session(
        &mut self,
        id: &str,
        definition: &str,
        session_id: &str,
    ) -> Result<Task> {
        if definition.trim().is_empty() {
            return Err(invalid("definition must not be empty"));
        }
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?;
        let changed = if session_id.trim().is_empty() {
            t.agent_sessions.remove(definition).is_some()
        } else if t.agent_sessions.get(definition).map(String::as_str) == Some(session_id) {
            false
        } else {
            t.agent_sessions
                .insert(definition.to_string(), session_id.to_string());
            true
        };
        if !changed {
            return Ok(t.clone());
        }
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
        self.ensure_not_archived(id)?;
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
        self.ensure_not_archived(id)?;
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
        self.ensure_not_archived(task_id)?;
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
}
