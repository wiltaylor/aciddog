use serde_json::json;

use super::{NewAttachment, Result, Store, invalid, not_found};
use crate::model::{
    ACTOR_SYSTEM, ACTOR_USER, Attachment, MailboxStatus, Message, Task, gen_id, now_iso,
    validate_attachment_name, validate_subject,
};

pub const MAX_MAIL_ATTACHMENTS: usize = 8;

/// Everything `mail.send` accepts.
#[derive(Debug)]
pub struct NewMessage {
    pub from: String,
    pub to: String,
    pub task: Option<String>,
    pub subject: Option<String>,
    pub body: String,
    pub attachments: Vec<NewAttachment>,
}

impl Store {
    // ----- mail ------------------------------------------------------------

    pub(super) fn validate_author(&self, actor: &str) -> Result<()> {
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
        self.send_mail_ext(NewMessage {
            from: from.to_string(),
            to: to.to_string(),
            task,
            subject: None,
            body: body.to_string(),
            attachments: vec![],
        })
    }

    pub fn send_mail_ext(&mut self, new: NewMessage) -> Result<Message> {
        let NewMessage {
            from,
            to,
            task,
            subject,
            body,
            attachments,
        } = new;
        // All fallible work happens before `self.state` is touched — a failed
        // mutation must leave in-memory state unchanged (rollback only clears
        // pending events).
        self.validate_author(&from)?;
        if to != ACTOR_USER && self.agent(&to).is_none() {
            return Err(not_found(format!(
                "unknown recipient '{to}' (use 'user' or an agent id)"
            )));
        }
        if self
            .agent(&to)
            .is_some_and(|agent| agent.mailbox_status == Some(MailboxStatus::Archived))
        {
            return Err(invalid("archived mailboxes cannot receive mail"));
        }
        if body.trim().is_empty() {
            return Err(invalid("message body must not be empty"));
        }
        if let Some(s) = &subject {
            validate_subject(s).map_err(invalid)?;
        }
        if let Some(t) = &task
            && self.task(t).is_none()
        {
            return Err(not_found(format!("no task '{t}'")));
        }
        if attachments.len() > MAX_MAIL_ATTACHMENTS {
            return Err(invalid(format!(
                "a message carries at most {MAX_MAIL_ATTACHMENTS} attachments"
            )));
        }
        for (i, att) in attachments.iter().enumerate() {
            validate_attachment_name(&att.name).map_err(invalid)?;
            Self::validate_attachment_bytes(&att.bytes)?;
            if attachments[..i]
                .iter()
                .any(|prev| prev.name.eq_ignore_ascii_case(&att.name))
            {
                return Err(invalid(format!("duplicate attachment name '{}'", att.name)));
            }
        }
        let msg_id = gen_id("m");
        let now = now_iso();
        let mut stored = Vec::with_capacity(attachments.len());
        for att in attachments {
            let att_id = gen_id("f");
            // A failed commit after this may orphan blob files; harmless.
            self.write_blob(&msg_id, &att_id, &att.bytes)?;
            stored.push(Attachment {
                id: att_id,
                name: att.name.clone(),
                mime: att
                    .mime
                    .unwrap_or_else(|| crate::model::guess_mime(&att.name).to_string()),
                size: att.bytes.len() as u64,
                author: from.clone(),
                created_at: now.clone(),
                updated_at: now.clone(),
            });
        }
        let msg = Message {
            id: msg_id,
            from,
            to,
            task,
            subject,
            body,
            attachments: stored,
            sent_at: now,
            acked_at: None,
            archived_at: None,
        };
        self.state.messages.push(msg.clone());
        self.emit("message.sent", json!({"message": msg}));
        Ok(msg)
    }

    /// Find an attachment on a message by id, else case-insensitive name.
    pub fn resolve_mail_attachment(&self, message_id: &str, key: &str) -> Result<&Attachment> {
        let msg = self
            .state
            .messages
            .iter()
            .find(|m| m.id == message_id)
            .ok_or_else(|| not_found(format!("no message '{message_id}'")))?;
        msg.attachments
            .iter()
            .find(|a| a.id == key)
            .or_else(|| {
                msg.attachments
                    .iter()
                    .find(|a| a.name.eq_ignore_ascii_case(key))
            })
            .ok_or_else(|| not_found(format!("no attachment '{key}' on message '{message_id}'")))
    }

    pub fn mail_attachment_read(
        &self,
        message_id: &str,
        key: &str,
    ) -> Result<(Attachment, Vec<u8>)> {
        let att = self.resolve_mail_attachment(message_id, key)?.clone();
        let bytes = std::fs::read(self.blob_path(message_id, &att.id))
            .map_err(|e| super::StoreError::Io(format!("attachment blob unreadable: {e}")))?;
        Ok((att, bytes))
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

    /// Agent ids sharing this agent's (workspace, definition-or-name) group:
    /// the definition mailbox plus every session agent spawned from it.
    pub fn mailbox_group(&self, agent_id: &str) -> Vec<String> {
        let Some(anchor) = self.agent(agent_id) else {
            return vec![agent_id.to_string()];
        };
        let group_name = anchor.definition.as_deref().unwrap_or(&anchor.name);
        self.state
            .agents
            .iter()
            .filter(|a| {
                a.workspace == anchor.workspace
                    && a.definition.as_deref().unwrap_or(&a.name) == group_name
            })
            .map(|a| a.id.clone())
            .collect()
    }

    /// The full conversation between the user and one agent group (both
    /// directions) — the named agent plus its session agents.
    pub fn thread(&self, agent_id: &str) -> Vec<Message> {
        let group = self.mailbox_group(agent_id);
        let in_group = |id: &str| group.iter().any(|g| g == id);
        self.state
            .messages
            .iter()
            .filter(|m| {
                (in_group(&m.to) && m.from == ACTOR_USER)
                    || (in_group(&m.from) && m.to == ACTOR_USER)
                    || (in_group(&m.to) && m.from == ACTOR_SYSTEM)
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

    /// File messages out of the inbox view. Archiving implies ack — an
    /// archived-unread message would otherwise badge forever.
    pub fn archive_mail(&mut self, ids: &[String]) -> Result<u32> {
        let now = now_iso();
        let mut count = 0;
        for m in &mut self.state.messages {
            if ids.contains(&m.id) && m.archived_at.is_none() {
                m.archived_at = Some(now.clone());
                if m.acked_at.is_none() {
                    m.acked_at = Some(now.clone());
                }
                count += 1;
            }
        }
        if count > 0 {
            self.emit("message.changed", json!({"archived": count}));
        }
        Ok(count)
    }

    /// Restore archived messages to the inbox view; `acked_at` is kept.
    pub fn unarchive_mail(&mut self, ids: &[String]) -> Result<u32> {
        let mut count = 0;
        for m in &mut self.state.messages {
            if ids.contains(&m.id) && m.archived_at.is_some() {
                m.archived_at = None;
                count += 1;
            }
        }
        if count > 0 {
            self.emit("message.changed", json!({"unarchived": count}));
        }
        Ok(count)
    }

    pub fn prune_mail(&mut self, older_than_days: u32) -> Result<u32> {
        let cutoff = chrono::Utc::now() - chrono::Duration::days(i64::from(older_than_days));
        let keep = |m: &Message| {
            if m.archived_at.is_some() {
                return true; // archive means "keep" — the user filed it
            }
            let Some(acked) = &m.acked_at else {
                return true; // never prune unread mail
            };
            match chrono::DateTime::parse_from_rfc3339(acked) {
                Ok(at) => at.with_timezone(&chrono::Utc) > cutoff,
                Err(_) => true,
            }
        };
        let removed_ids: Vec<String> = self
            .state
            .messages
            .iter()
            .filter(|m| !keep(m) && !m.attachments.is_empty())
            .map(|m| m.id.clone())
            .collect();
        let before = self.state.messages.len();
        self.state.messages.retain(keep);
        let removed = (before - self.state.messages.len()) as u32;
        for id in removed_ids {
            self.remove_attachment_dir(&id);
        }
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
    use crate::daemon::store::{RegisterAgentForTaskParams, RegisterAgentParams, StoreError};

    fn store() -> (tempfile::TempDir, Store) {
        let tmp = tempfile::TempDir::new().unwrap();
        let s = Store::load_or_init(&tmp.path().join("state.json")).unwrap();
        (tmp, s)
    }

    fn new_msg(to: &str) -> NewMessage {
        NewMessage {
            from: ACTOR_USER.into(),
            to: to.into(),
            task: None,
            subject: None,
            body: "hello".into(),
            attachments: vec![],
        }
    }

    fn file(name: &str, bytes: &[u8]) -> NewAttachment {
        NewAttachment {
            name: name.into(),
            mime: None,
            bytes: bytes.to_vec(),
        }
    }

    #[test]
    fn subject_roundtrip_and_validation() {
        let (_tmp, mut s) = store();
        let msg = s
            .send_mail_ext(NewMessage {
                subject: Some("Build failed".into()),
                ..new_msg(ACTOR_USER)
            })
            .unwrap();
        assert_eq!(msg.subject.as_deref(), Some("Build failed"));
        assert!(matches!(
            s.send_mail_ext(NewMessage {
                subject: Some("a\nb".into()),
                ..new_msg(ACTOR_USER)
            }),
            Err(StoreError::Invalid(_))
        ));
    }

    #[test]
    fn send_with_attachments_and_read_back() {
        let (tmp, mut s) = store();
        let msg = s
            .send_mail_ext(NewMessage {
                attachments: vec![file("log.txt", b"boom"), file("shot.png", &[0x89, 0x50])],
                ..new_msg(ACTOR_USER)
            })
            .unwrap();
        assert_eq!(msg.attachments.len(), 2);
        assert_eq!(msg.attachments[0].author, ACTOR_USER);
        assert_eq!(msg.attachments[1].mime, "image/png");
        let blob = tmp
            .path()
            .join("attachments")
            .join(&msg.id)
            .join(&msg.attachments[0].id);
        assert!(blob.exists());

        // Read back by id and by case-insensitive name.
        let (att, bytes) = s
            .mail_attachment_read(&msg.id, &msg.attachments[0].id)
            .unwrap();
        assert_eq!(att.name, "log.txt");
        assert_eq!(bytes, b"boom");
        let (att, _) = s.mail_attachment_read(&msg.id, "LOG.TXT").unwrap();
        assert_eq!(att.id, msg.attachments[0].id);
        assert!(matches!(
            s.mail_attachment_read(&msg.id, "nope.txt"),
            Err(StoreError::NotFound(_))
        ));
    }

    #[test]
    fn send_attachment_rejections_leave_state_unchanged() {
        let (_tmp, mut s) = store();
        let dup = NewMessage {
            attachments: vec![file("a.txt", b"x"), file("A.TXT", b"y")],
            ..new_msg(ACTOR_USER)
        };
        assert!(matches!(s.send_mail_ext(dup), Err(StoreError::Invalid(_))));
        let big = NewMessage {
            attachments: vec![file(
                "big.bin",
                &vec![0u8; super::super::MAX_ATTACHMENT_BYTES + 1],
            )],
            ..new_msg(ACTOR_USER)
        };
        assert!(matches!(s.send_mail_ext(big), Err(StoreError::Invalid(_))));
        let many = NewMessage {
            attachments: (0..MAX_MAIL_ATTACHMENTS + 1)
                .map(|i| file(&format!("f{i}.txt"), b"x"))
                .collect(),
            ..new_msg(ACTOR_USER)
        };
        assert!(matches!(s.send_mail_ext(many), Err(StoreError::Invalid(_))));
        assert!(s.state.messages.is_empty());
    }

    #[test]
    fn archive_implies_ack_and_unarchive_keeps_it() {
        let (_tmp, mut s) = store();
        let msg = s.send_mail_ext(new_msg(ACTOR_USER)).unwrap();
        assert_eq!(s.unread_counts().get(ACTOR_USER), Some(&1));

        assert_eq!(s.archive_mail(std::slice::from_ref(&msg.id)).unwrap(), 1);
        let m = &s.state.messages[0];
        assert!(m.archived_at.is_some() && m.acked_at.is_some());
        assert_eq!(s.unread_counts().get(ACTOR_USER), None);
        // Already archived → no-op.
        assert_eq!(s.archive_mail(std::slice::from_ref(&msg.id)).unwrap(), 0);

        assert_eq!(s.unarchive_mail(std::slice::from_ref(&msg.id)).unwrap(), 1);
        let m = &s.state.messages[0];
        assert!(m.archived_at.is_none() && m.acked_at.is_some());
        assert_eq!(s.unarchive_mail(std::slice::from_ref(&msg.id)).unwrap(), 0);
    }

    #[test]
    fn prune_keeps_archived_and_cleans_blobs() {
        let (tmp, mut s) = store();
        let old = "2000-01-01T00:00:00Z".to_string();
        let kept = s.send_mail_ext(new_msg(ACTOR_USER)).unwrap();
        s.archive_mail(std::slice::from_ref(&kept.id)).unwrap();
        s.state.messages[0].acked_at = Some(old.clone());

        let doomed = s
            .send_mail_ext(NewMessage {
                attachments: vec![file("a.txt", b"x")],
                ..new_msg(ACTOR_USER)
            })
            .unwrap();
        s.state.messages[1].acked_at = Some(old);
        let blob_dir = tmp.path().join("attachments").join(&doomed.id);
        assert!(blob_dir.exists());

        assert_eq!(s.prune_mail(30).unwrap(), 1);
        assert_eq!(s.state.messages.len(), 1);
        assert_eq!(s.state.messages[0].id, kept.id, "archived mail survives");
        assert!(!blob_dir.exists(), "pruned message's blob dir removed");
    }

    #[test]
    fn thread_merges_definition_and_session_agents() {
        let (_tmp, mut s) = store();
        s.ensure_board("ws1").unwrap();
        s.ensure_board("ws2").unwrap();
        let boxes = s
            .reconcile_definition_mailboxes("ws1", &["dev".to_string()])
            .unwrap();
        let def = boxes[0].clone();
        // Registering the definition name upserts onto the mailbox agent —
        // same identity, not a separate session.
        let reann = s
            .register_agent(RegisterAgentParams {
                name: Some("dev"),
                workspace: Some("ws1".into()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(reann.id, def.id);
        // Task-owned session agents carry `definition: dev` under unique names.
        let task = s
            .create_task("ws1", "job", String::new(), None, None)
            .unwrap();
        let task_session = s
            .register_agent_for_task(RegisterAgentForTaskParams {
                id: None,
                name: Some("dev-t1"),
                workspace: "ws1".into(),
                harness: None,
                cwd: None,
                run_pid: None,
                run_socket: None,
                task_id: &task.id,
                definition: Some("dev".into()),
                incumbent_route_live: false,
            })
            .unwrap();
        assert_ne!(task_session.id, def.id);
        let task2 = s
            .create_task("ws1", "job2", String::new(), None, None)
            .unwrap();
        let session2 = s
            .register_agent_for_task(RegisterAgentForTaskParams {
                id: None,
                name: Some("dev-t2"),
                workspace: "ws1".into(),
                harness: None,
                cwd: None,
                run_pid: None,
                run_socket: None,
                task_id: &task2.id,
                definition: Some("dev".into()),
                incumbent_route_live: false,
            })
            .unwrap();
        // Same name in another workspace must stay out of the group.
        let other_ws = s
            .register_agent(RegisterAgentParams {
                name: Some("dev"),
                workspace: Some("ws2".into()),
                ..Default::default()
            })
            .unwrap();

        s.send_mail(ACTOR_USER, &def.id, None, "to def").unwrap();
        s.send_mail(&session2.id, ACTOR_USER, None, "from session")
            .unwrap();
        s.send_mail(&task_session.id, ACTOR_USER, None, "from task session")
            .unwrap();
        s.send_mail(ACTOR_SYSTEM, &task_session.id, None, "system notice")
            .unwrap();
        s.send_mail(&other_ws.id, ACTOR_USER, None, "other ws")
            .unwrap();

        let group = s.mailbox_group(&def.id);
        assert_eq!(group.len(), 3);
        assert!(!group.contains(&other_ws.id));

        let bodies: Vec<_> = s.thread(&def.id).iter().map(|m| m.body.clone()).collect();
        assert_eq!(
            bodies,
            [
                "to def",
                "from session",
                "from task session",
                "system notice"
            ]
        );
        // Anchoring on a session member yields the same merged thread.
        assert_eq!(s.thread(&task_session.id).len(), 4);
        // Unknown anchor falls back to the raw id (empty here).
        assert!(s.thread("a-nope").is_empty());
    }
}
