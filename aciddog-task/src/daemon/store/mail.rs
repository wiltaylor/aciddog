use serde_json::json;

use super::{Result, Store, invalid, not_found};
use crate::model::{ACTOR_SYSTEM, ACTOR_USER, MailboxStatus, Message, Task, gen_id, now_iso};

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
