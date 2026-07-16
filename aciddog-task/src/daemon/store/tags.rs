use serde_json::json;

use super::{Result, Store, StoreError, invalid, not_found};
use crate::model::{Tag, gen_id, validate_tag};

impl Store {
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
}
