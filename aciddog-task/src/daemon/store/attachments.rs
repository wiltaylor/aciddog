use std::path::PathBuf;

use serde_json::json;

use super::{Result, Store, StoreError, invalid, not_found};
use crate::dirs::ensure_private_dir;
use crate::model::{
    Attachment, WorklogAttachment, WorklogEntry, gen_id, guess_mime, now_iso,
    validate_attachment_name,
};

pub const MAX_ATTACHMENT_BYTES: usize = 10 * 1024 * 1024;

/// A new inline file for [`Store::worklog_append_file`].
#[derive(Debug)]
pub struct NewAttachment {
    pub name: String,
    pub mime: Option<String>,
    pub bytes: Vec<u8>,
}

impl Store {
    /// Blob root, sibling of `state.json` — derived from the store's own
    /// path so tests and production lay files out identically.
    fn attachments_root(&self) -> PathBuf {
        self.path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."))
            .join("attachments")
    }

    /// Blob paths are built exclusively from server-generated ids
    /// (`t-<hex>` / `m-<hex>` / `f-<hex>`), never from user-supplied names.
    pub(super) fn blob_path(&self, owner_id: &str, att_id: &str) -> PathBuf {
        self.attachments_root().join(owner_id).join(att_id)
    }

    pub(super) fn write_blob(&self, owner_id: &str, att_id: &str, bytes: &[u8]) -> Result<()> {
        let dir = self.attachments_root().join(owner_id);
        ensure_private_dir(&dir).map_err(|e| StoreError::Io(e.to_string()))?;
        let path = dir.join(att_id);
        let tmp = dir.join(format!("{att_id}.tmp"));
        std::fs::write(&tmp, bytes).map_err(|e| StoreError::Io(e.to_string()))?;
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, &path).map_err(|e| StoreError::Io(e.to_string()))
    }

    /// Remove an owner's (task or message) whole blob dir. Best-effort: call
    /// after the state mutation, ignore errors.
    pub(super) fn remove_attachment_dir(&self, owner_id: &str) {
        let _ = std::fs::remove_dir_all(self.attachments_root().join(owner_id));
    }

    pub(super) fn validate_attachment_bytes(bytes: &[u8]) -> Result<()> {
        if bytes.is_empty() {
            return Err(invalid("attachment must not be empty"));
        }
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            return Err(invalid(format!(
                "attachment exceeds {} MiB",
                MAX_ATTACHMENT_BYTES / (1024 * 1024)
            )));
        }
        Ok(())
    }

    /// Find an attachment on a task by id, else case-insensitive name.
    pub fn resolve_attachment(&self, task_id: &str, key: &str) -> Result<&Attachment> {
        let task = self
            .task(task_id)
            .ok_or_else(|| not_found(format!("no task '{task_id}'")))?;
        task.attachments
            .iter()
            .find(|a| a.id == key)
            .or_else(|| {
                task.attachments
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(key))
            })
            .ok_or_else(|| not_found(format!("no attachment '{key}' on task '{task_id}'")))
    }

    fn check_duplicate_name(
        task: &crate::model::Task,
        name: &str,
        skip_id: Option<&str>,
    ) -> Result<()> {
        if task
            .attachments
            .iter()
            .any(|a| Some(a.id.as_str()) != skip_id && a.name.eq_ignore_ascii_case(name))
        {
            return Err(StoreError::Conflict(format!(
                "attachment '{name}' already exists; remove it or use task.attachment.update"
            )));
        }
        Ok(())
    }

    pub fn attachment_add(
        &mut self,
        task_id: &str,
        name: &str,
        mime: Option<String>,
        bytes: &[u8],
        author: &str,
    ) -> Result<(crate::model::Task, Attachment)> {
        // All fallible work happens before `self.state` is touched — a failed
        // mutation must leave in-memory state unchanged (rollback only clears
        // pending events).
        self.validate_author(author)?;
        validate_attachment_name(name).map_err(invalid)?;
        Self::validate_attachment_bytes(bytes)?;
        let task = self
            .task(task_id)
            .ok_or_else(|| not_found(format!("no task '{task_id}'")))?;
        Self::check_duplicate_name(task, name, None)?;
        let id = gen_id("f");
        // A failed commit after this may orphan the blob file; harmless.
        self.write_blob(task_id, &id, bytes)?;
        let now = now_iso();
        let att = Attachment {
            id,
            name: name.to_string(),
            mime: mime.unwrap_or_else(|| guess_mime(name).to_string()),
            size: bytes.len() as u64,
            author: author.to_string(),
            created_at: now.clone(),
            updated_at: now.clone(),
        };
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == task_id)
            .expect("task existed above");
        t.attachments.push(att.clone());
        t.updated_at = now;
        let task = t.clone();
        self.emit("task.updated", json!({"task": task}));
        Ok((task, att))
    }

    pub fn attachment_read(&self, task_id: &str, key: &str) -> Result<(Attachment, Vec<u8>)> {
        let att = self.resolve_attachment(task_id, key)?.clone();
        let bytes = std::fs::read(self.blob_path(task_id, &att.id))
            .map_err(|e| StoreError::Io(format!("attachment blob unreadable: {e}")))?;
        Ok((att, bytes))
    }

    pub fn attachment_update(
        &mut self,
        task_id: &str,
        key: &str,
        name: Option<&str>,
        mime: Option<String>,
        bytes: Option<&[u8]>,
        author: &str,
    ) -> Result<(crate::model::Task, Attachment)> {
        self.validate_author(author)?;
        if name.is_none() && mime.is_none() && bytes.is_none() {
            return Err(invalid("nothing to update"));
        }
        let att_id = self.resolve_attachment(task_id, key)?.id.clone();
        if let Some(new_name) = name {
            validate_attachment_name(new_name).map_err(invalid)?;
            let task = self.task(task_id).expect("resolved above");
            Self::check_duplicate_name(task, new_name, Some(&att_id))?;
        }
        if let Some(bytes) = bytes {
            Self::validate_attachment_bytes(bytes)?;
            self.write_blob(task_id, &att_id, bytes)?;
        }
        let now = now_iso();
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == task_id)
            .expect("resolved above");
        let att = t
            .attachments
            .iter_mut()
            .find(|a| a.id == att_id)
            .expect("resolved above");
        if let Some(new_name) = name {
            att.name = new_name.to_string();
        }
        if let Some(mime) = mime {
            att.mime = mime;
        }
        if let Some(bytes) = bytes {
            att.size = bytes.len() as u64;
        }
        att.updated_at = now.clone();
        let (att, new_name) = (att.clone(), name.map(str::to_string));
        // Keep the denormalised name on worklog references current.
        if let Some(new_name) = new_name {
            for entry in &mut t.worklog {
                if let Some(WorklogAttachment::File { id, name }) = &mut entry.attachment
                    && *id == att_id
                {
                    *name = new_name.clone();
                }
            }
        }
        t.updated_at = now;
        let task = t.clone();
        self.emit("task.updated", json!({"task": task}));
        Ok((task, att))
    }

    pub fn attachment_remove(
        &mut self,
        task_id: &str,
        key: &str,
        author: &str,
    ) -> Result<(crate::model::Task, Attachment)> {
        self.validate_author(author)?;
        let att = self.resolve_attachment(task_id, key)?.clone();
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == task_id)
            .expect("resolved above");
        t.attachments.retain(|a| a.id != att.id);
        // Historical worklog references may now dangle; renderers tolerate it.
        t.updated_at = now_iso();
        let task = t.clone();
        let _ = std::fs::remove_file(self.blob_path(task_id, &att.id));
        self.emit("task.updated", json!({"task": task}));
        Ok((task, att))
    }

    /// Append a worklog entry carrying a file attachment: either a reference
    /// to an existing attachment (`file_key`) or a new inline one. Exactly
    /// one of the two must be given.
    pub fn worklog_append_file(
        &mut self,
        id: &str,
        author: &str,
        text: &str,
        file_key: Option<&str>,
        new_file: Option<NewAttachment>,
    ) -> Result<crate::model::Task> {
        self.validate_author(author)?;
        if text.trim().is_empty() {
            return Err(invalid("worklog text must not be empty"));
        }
        let (att_id, att_name) = match (file_key, new_file) {
            (Some(key), None) => {
                let att = self.resolve_attachment(id, key)?;
                (att.id.clone(), att.name.clone())
            }
            (None, Some(new)) => {
                let (_, att) = self.attachment_add(id, &new.name, new.mime, &new.bytes, author)?;
                (att.id, att.name)
            }
            _ => {
                return Err(invalid(
                    "attachment must reference an existing file or carry new file data, not both",
                ));
            }
        };
        let now = now_iso();
        let t = self
            .state
            .tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| not_found(format!("no task '{id}'")))?;
        t.worklog.push(WorklogEntry {
            at: now.clone(),
            author: author.to_string(),
            text: text.to_string(),
            attachment: Some(WorklogAttachment::File {
                id: att_id,
                name: att_name,
            }),
        });
        t.updated_at = now;
        let task = t.clone();
        self.emit("task.updated", json!({"task": task}));
        Ok(task)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ACTOR_USER;

    fn store_with_task() -> (tempfile::TempDir, Store, String) {
        let tmp = tempfile::TempDir::new().unwrap();
        let mut s = Store::load_or_init(&tmp.path().join("state.json")).unwrap();
        s.ensure_board("ws1").unwrap();
        let t = s
            .create_task("ws1", "hello", String::new(), None, None)
            .unwrap();
        s.commit().unwrap();
        (tmp, s, t.id)
    }

    #[test]
    fn add_read_roundtrip_and_blob_on_disk() {
        let (tmp, mut s, tid) = store_with_task();
        let (task, att) = s
            .attachment_add(&tid, "notes.md", None, b"# hi", ACTOR_USER)
            .unwrap();
        assert_eq!(task.attachments.len(), 1);
        assert!(att.id.starts_with("f-"));
        assert_eq!(att.mime, "text/markdown");
        assert_eq!(att.size, 4);
        let events = s.commit().unwrap();
        assert_eq!(events[0].kind, "task.updated");

        let blob = tmp.path().join("attachments").join(&tid).join(&att.id);
        assert!(blob.exists());
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&blob).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }

        // Read back by id and by (case-insensitive) name.
        let (got, bytes) = s.attachment_read(&tid, &att.id).unwrap();
        assert_eq!(got.name, "notes.md");
        assert_eq!(bytes, b"# hi");
        let (got, _) = s.attachment_read(&tid, "NOTES.MD").unwrap();
        assert_eq!(got.id, att.id);
    }

    #[test]
    fn add_rejections() {
        let (_tmp, mut s, tid) = store_with_task();
        s.attachment_add(&tid, "a.txt", None, b"x", ACTOR_USER)
            .unwrap();
        // Duplicate name (case-insensitive) → Conflict.
        assert!(matches!(
            s.attachment_add(&tid, "A.TXT", None, b"y", ACTOR_USER),
            Err(StoreError::Conflict(_))
        ));
        // Bad name / empty bytes / oversize → Invalid.
        assert!(matches!(
            s.attachment_add(&tid, "a/b.txt", None, b"y", ACTOR_USER),
            Err(StoreError::Invalid(_))
        ));
        assert!(matches!(
            s.attachment_add(&tid, "b.txt", None, b"", ACTOR_USER),
            Err(StoreError::Invalid(_))
        ));
        let big = vec![0u8; MAX_ATTACHMENT_BYTES + 1];
        assert!(matches!(
            s.attachment_add(&tid, "b.txt", None, &big, ACTOR_USER),
            Err(StoreError::Invalid(_))
        ));
        // Unknown task / attachment → NotFound.
        assert!(matches!(
            s.attachment_add("t-nope", "b.txt", None, b"y", ACTOR_USER),
            Err(StoreError::NotFound(_))
        ));
        assert!(matches!(
            s.attachment_read(&tid, "nope.txt"),
            Err(StoreError::NotFound(_))
        ));
    }

    #[test]
    fn update_renames_bytes_and_worklog_refs() {
        let (_tmp, mut s, tid) = store_with_task();
        let (_, att) = s
            .attachment_add(&tid, "old.txt", None, b"v1", ACTOR_USER)
            .unwrap();
        s.worklog_append_file(&tid, ACTOR_USER, "context", Some("old.txt"), None)
            .unwrap();

        let (task, updated) = s
            .attachment_update(
                &tid,
                &att.id,
                Some("new.md"),
                Some("text/markdown".into()),
                Some(b"v2 longer"),
                ACTOR_USER,
            )
            .unwrap();
        assert_eq!(updated.name, "new.md");
        assert_eq!(updated.mime, "text/markdown");
        assert_eq!(updated.size, 9);
        assert!(updated.updated_at >= updated.created_at);
        // Worklog reference names follow the rename.
        let entry = task.worklog.last().unwrap();
        match &entry.attachment {
            Some(WorklogAttachment::File { id, name }) => {
                assert_eq!(id, &att.id);
                assert_eq!(name, "new.md");
            }
            other => panic!("unexpected attachment {other:?}"),
        }
        let (_, bytes) = s.attachment_read(&tid, "new.md").unwrap();
        assert_eq!(bytes, b"v2 longer");

        // Rename collision → Conflict; empty update → Invalid.
        s.attachment_add(&tid, "other.txt", None, b"z", ACTOR_USER)
            .unwrap();
        assert!(matches!(
            s.attachment_update(&tid, "new.md", Some("other.txt"), None, None, ACTOR_USER),
            Err(StoreError::Conflict(_))
        ));
        assert!(matches!(
            s.attachment_update(&tid, "new.md", None, None, None, ACTOR_USER),
            Err(StoreError::Invalid(_))
        ));
    }

    #[test]
    fn remove_deletes_blob_and_task_delete_cleans_dir() {
        let (tmp, mut s, tid) = store_with_task();
        let (_, att) = s
            .attachment_add(&tid, "a.bin", None, &[1, 2, 3], ACTOR_USER)
            .unwrap();
        let blob = tmp.path().join("attachments").join(&tid).join(&att.id);
        assert!(blob.exists());
        let (task, removed) = s.attachment_remove(&tid, "a.bin", ACTOR_USER).unwrap();
        assert_eq!(removed.id, att.id);
        assert!(task.attachments.is_empty());
        assert!(!blob.exists());

        s.attachment_add(&tid, "b.bin", None, &[4], ACTOR_USER)
            .unwrap();
        assert!(tmp.path().join("attachments").join(&tid).exists());
        s.delete_task(&tid, false).unwrap();
        assert!(!tmp.path().join("attachments").join(&tid).exists());
    }

    #[test]
    fn board_delete_cleans_attachment_dirs() {
        let (tmp, mut s, tid) = store_with_task();
        s.attachment_add(&tid, "a.txt", None, b"x", ACTOR_USER)
            .unwrap();
        assert!(tmp.path().join("attachments").join(&tid).exists());
        s.delete_board("ws1").unwrap();
        assert!(!tmp.path().join("attachments").join(&tid).exists());
    }

    #[test]
    fn worklog_append_file_modes() {
        let (_tmp, mut s, tid) = store_with_task();
        // Inline new file: creates the attachment and the entry in one go.
        let task = s
            .worklog_append_file(
                &tid,
                ACTOR_USER,
                "see attached",
                None,
                Some(NewAttachment {
                    name: "shot.png".into(),
                    mime: None,
                    bytes: vec![0x89, 0x50],
                }),
            )
            .unwrap();
        assert_eq!(task.attachments.len(), 1);
        assert_eq!(task.attachments[0].mime, "image/png");
        match &task.worklog.last().unwrap().attachment {
            Some(WorklogAttachment::File { name, .. }) => assert_eq!(name, "shot.png"),
            other => panic!("unexpected attachment {other:?}"),
        }
        // Reference mode.
        let task = s
            .worklog_append_file(&tid, ACTOR_USER, "again", Some("shot.png"), None)
            .unwrap();
        assert_eq!(task.attachments.len(), 1, "no duplicate attachment");
        // Exactly one of file/new-file.
        assert!(matches!(
            s.worklog_append_file(&tid, ACTOR_USER, "bad", None, None),
            Err(StoreError::Invalid(_))
        ));
        // Failed inline add must not append a worklog entry.
        let before = s.task(&tid).unwrap().worklog.len();
        assert!(
            s.worklog_append_file(
                &tid,
                ACTOR_USER,
                "dup",
                None,
                Some(NewAttachment {
                    name: "shot.png".into(),
                    mime: None,
                    bytes: vec![1],
                }),
            )
            .is_err()
        );
        assert_eq!(s.task(&tid).unwrap().worklog.len(), before);
    }
}
