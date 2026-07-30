use serde_json::{Value, json};

use super::{Result, Store, StoreError, invalid, not_found};
use crate::model::{
    Agent, Board, Column, DEFAULT_BOARD_NAME, DefaultColumn, DefaultTag, Tag, Task, gen_id,
    now_iso, validate_board_id, validate_board_name, validate_tag,
};

impl Store {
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
        let task_ids: Vec<String> = self
            .state
            .tasks
            .iter()
            .filter(|t| t.board == id)
            .map(|t| t.id.clone())
            .collect();
        self.state.boards.retain(|b| b.id != id);
        self.state.columns.retain(|c| c.board != id);
        self.state.tags.retain(|t| t.board != id);
        self.state.tasks.retain(|t| t.board != id);
        for tid in task_ids {
            self.remove_attachment_dir(&tid);
        }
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
        // Archived cards are filed off the board: this one filter is what
        // makes them vanish from the board UI, the column counts and every
        // other snapshot consumer without a change of their own.
        let tasks: Vec<&Task> = self
            .state
            .tasks
            .iter()
            .filter(|t| t.board == id && t.archived_at.is_none())
            .collect();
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
}
