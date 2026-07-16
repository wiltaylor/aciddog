use serde_json::json;

use super::{Result, Store, StoreError, invalid, not_found};
use crate::model::{Column, gen_id, validate_name};

/// Parameters for [`Store::create_column`].
#[derive(Debug)]
pub struct CreateColumnParams<'a> {
    pub board: &'a str,
    pub name: &'a str,
    pub after: Option<&'a str>,
    pub description: String,
    pub transitions: Option<Vec<String>>,
    pub agent: Option<String>,
    pub script: Option<String>,
    pub max_tasks: Option<u32>,
}

/// Parameters for [`Store::update_column`]. `transitions`, `agent`, `script`
/// and `max_tasks` are set/clear options: `Some(None)` clears.
#[derive(Debug, Default)]
pub struct UpdateColumnParams {
    pub name: Option<String>,
    pub description: Option<String>,
    pub transitions: Option<Option<Vec<String>>>,
    pub order: Option<u32>,
    pub agent: Option<Option<String>>,
    pub script: Option<Option<String>>,
    pub max_tasks: Option<Option<u32>>,
}

impl Store {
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

    pub fn create_column(&mut self, params: CreateColumnParams<'_>) -> Result<Column> {
        let CreateColumnParams {
            board,
            name,
            after,
            description,
            transitions,
            agent,
            script,
            max_tasks,
        } = params;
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
    pub fn update_column(&mut self, id: &str, params: UpdateColumnParams) -> Result<Column> {
        let UpdateColumnParams {
            name,
            description,
            transitions,
            order,
            agent,
            script,
            max_tasks,
        } = params;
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
}
