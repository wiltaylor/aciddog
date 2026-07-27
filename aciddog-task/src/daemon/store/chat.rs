use serde_json::json;

use super::{Result, Store, invalid, not_found};
use crate::model::{
    ACTOR_USER, ChatMessage, ChatSession, ChatStatus, gen_id, now_iso, validate_board_id,
    validate_chat_title, validate_name,
};

/// One undelivered chat message with the context its reader needs.
#[derive(Debug, Clone, serde::Serialize)]
pub struct PendingChat {
    pub chat: String,
    pub title: String,
    pub message: ChatMessage,
}

impl Store {
    // ----- chat sessions -----------------------------------------------------

    /// Participants are workspace agent-definition names. The daemon has no
    /// view of workspace.wcl, so definition *existence* is the bridge's check
    /// (`chat_create_handler`); this validates shape only.
    pub fn create_chat(
        &mut self,
        workspace: &str,
        title: &str,
        participants: &[String],
    ) -> Result<ChatSession> {
        validate_board_id(workspace).map_err(invalid)?;
        validate_chat_title(title).map_err(invalid)?;
        if participants.is_empty() {
            return Err(invalid("a chat needs at least one participant"));
        }
        let mut seen: Vec<&String> = Vec::new();
        for name in participants {
            validate_name(name).map_err(invalid)?;
            if seen.contains(&name) {
                return Err(invalid(format!("duplicate participant '{name}'")));
            }
            seen.push(name);
        }
        let chat = ChatSession {
            id: gen_id("ch"),
            workspace: workspace.to_string(),
            title: title.to_string(),
            participants: participants.to_vec(),
            delivered: Default::default(),
            status: ChatStatus::Open,
            created_at: now_iso(),
            closed_at: None,
        };
        self.state.chats.push(chat.clone());
        self.emit("chat.created", json!({"chat": chat}));
        Ok(chat)
    }

    pub fn chats(&self, workspace: Option<&str>, open_only: bool) -> Vec<ChatSession> {
        self.state
            .chats
            .iter()
            .filter(|c| workspace.is_none_or(|w| c.workspace == w))
            .filter(|c| !open_only || c.status == ChatStatus::Open)
            .cloned()
            .collect()
    }

    pub fn chat(&self, id: &str) -> Result<&ChatSession> {
        self.state
            .chats
            .iter()
            .find(|c| c.id == id)
            .ok_or_else(|| not_found(format!("no chat '{id}'")))
    }

    /// A chat's messages, oldest first.
    pub fn chat_messages(&self, id: &str) -> Vec<ChatMessage> {
        self.state
            .chat_messages
            .iter()
            .filter(|m| m.chat == id)
            .cloned()
            .collect()
    }

    /// Append a message to the thread. Delivery is a pull: participants poll
    /// `chat_pending` against their own cursor, so there is no fan-out here.
    pub fn post_chat(&mut self, id: &str, from: &str, body: &str) -> Result<ChatMessage> {
        if body.trim().is_empty() {
            return Err(invalid("message body must not be empty"));
        }
        let chat = self.chat(id)?.clone();
        if chat.status != ChatStatus::Open {
            return Err(invalid(format!("chat '{id}' is closed")));
        }
        if from != ACTOR_USER && !chat.participants.iter().any(|p| p == from) {
            return Err(invalid(format!(
                "'{from}' is not a participant of chat '{id}'"
            )));
        }
        let msg = ChatMessage {
            id: gen_id("cm"),
            chat: chat.id.clone(),
            from: from.to_string(),
            body: body.to_string(),
            sent_at: now_iso(),
        };
        self.state.chat_messages.push(msg.clone());
        self.emit(
            "chat.message",
            json!({"message": msg, "workspace": chat.workspace}),
        );
        Ok(msg)
    }

    /// Messages a participant hasn't been delivered yet, oldest first, across
    /// the open chats it belongs to. `chat` narrows to a single session — what
    /// a dedicated per-chat instance polls; without it a standing (pinned)
    /// instance sees every chat it participates in.
    pub fn chat_pending(
        &self,
        workspace: &str,
        participant: &str,
        chat: Option<&str>,
    ) -> Vec<PendingChat> {
        let mut pending = Vec::new();
        for session in self.state.chats.iter().filter(|c| {
            c.workspace == workspace
                && c.status == ChatStatus::Open
                && chat.is_none_or(|id| c.id == id)
                && c.participants.iter().any(|p| p == participant)
        }) {
            // Everything after the cursor; the participant's own messages
            // advance it without being read back to them.
            let cursor = session.delivered.get(participant);
            let mut reached = cursor.is_none();
            for message in self
                .state
                .chat_messages
                .iter()
                .filter(|m| m.chat == session.id)
            {
                if !reached {
                    reached = cursor.is_some_and(|id| id == &message.id);
                    continue;
                }
                if message.from == participant {
                    continue;
                }
                pending.push(PendingChat {
                    chat: session.id.clone(),
                    title: session.title.clone(),
                    message: message.clone(),
                });
            }
        }
        pending.sort_by(|a, b| a.message.sent_at.cmp(&b.message.sent_at));
        pending
    }

    /// Advance a participant's cursor to `message`, marking it and everything
    /// before it delivered.
    pub fn ack_chat(&mut self, chat: &str, participant: &str, message: &str) -> Result<()> {
        if !self
            .state
            .chat_messages
            .iter()
            .any(|m| m.id == message && m.chat == chat)
        {
            return Err(not_found(format!(
                "no message '{message}' in chat '{chat}'"
            )));
        }
        let session = self
            .state
            .chats
            .iter_mut()
            .find(|c| c.id == chat)
            .ok_or_else(|| not_found(format!("no chat '{chat}'")))?;
        if !session.participants.iter().any(|p| p == participant) {
            return Err(invalid(format!(
                "'{participant}' is not a participant of chat '{chat}'"
            )));
        }
        session
            .delivered
            .insert(participant.to_string(), message.to_string());
        let chat = session.clone();
        self.emit("chat.delivered", json!({"chat": chat}));
        Ok(())
    }

    pub fn close_chat(&mut self, id: &str) -> Result<ChatSession> {
        let workspace = {
            let chat = self.chat(id)?;
            if chat.status == ChatStatus::Closed {
                return Err(invalid(format!("chat '{id}' is already closed")));
            }
            chat.workspace.clone()
        };
        let chat = self
            .state
            .chats
            .iter_mut()
            .find(|c| c.id == id)
            .expect("chat existence checked above");
        chat.status = ChatStatus::Closed;
        chat.closed_at = Some(now_iso());
        let chat = chat.clone();
        // Closing stops delivery on its own: `chat_pending` only reads open
        // sessions, so nothing stays queued for a dead chat.
        self.emit("chat.closed", json!({"chat": chat, "workspace": workspace}));
        Ok(chat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let tmp = tempfile::TempDir::new().unwrap();
        let s = Store::load_or_init(&tmp.path().join("state.json")).unwrap();
        (tmp, s)
    }

    fn seeded() -> (tempfile::TempDir, Store, ChatSession) {
        let (tmp, mut s) = store();
        let chat = s
            .create_chat("ws1", "Design review", &["jack".into(), "jill".into()])
            .expect("create");
        (tmp, s, chat)
    }

    #[test]
    fn participants_are_definition_names_needing_no_mailbox() {
        let (_tmp, mut s, chat) = seeded();
        assert_eq!(chat.participants, vec!["jack", "jill"]);
        assert!(
            s.agent("jack").is_none(),
            "chat requires no agent row at all"
        );
        assert!(
            s.create_chat("ws1", "dupes", &["jack".into(), "jack".into()])
                .is_err()
        );
        assert!(s.create_chat("ws1", "none", &[]).is_err());
        assert!(
            s.create_chat("ws1", "bad", &["Not A Slug".into()]).is_err(),
            "participants are validated as definition names"
        );
    }

    #[test]
    fn pending_walks_the_cursor_and_skips_own_messages() {
        let (_tmp, mut s, chat) = seeded();
        let first = s.post_chat(&chat.id, "user", "what do we think?").unwrap();

        assert_eq!(s.chat_pending("ws1", "jack", None).len(), 1);
        assert_eq!(s.chat_pending("ws1", "jill", None).len(), 1);

        s.ack_chat(&chat.id, "jack", &first.id).unwrap();
        assert!(s.chat_pending("ws1", "jack", None).is_empty());
        assert_eq!(
            s.chat_pending("ws1", "jill", None).len(),
            1,
            "cursors are per participant"
        );

        let reply = s.post_chat(&chat.id, "jack", "looks good").unwrap();
        assert!(
            s.chat_pending("ws1", "jack", None).is_empty(),
            "an author is not delivered their own message"
        );
        let jill = s.chat_pending("ws1", "jill", None);
        assert_eq!(jill.len(), 2, "jill is still behind by both");
        assert_eq!(jill[1].message.id, reply.id);
        assert_eq!(jill[0].title, "Design review");
    }

    #[test]
    fn pending_scopes_to_one_chat_and_to_open_sessions() {
        let (_tmp, mut s, a) = seeded();
        let b = s
            .create_chat("ws1", "Standup", &["jack".into()])
            .expect("create");
        s.post_chat(&a.id, "user", "one").unwrap();
        s.post_chat(&b.id, "user", "two").unwrap();

        assert_eq!(s.chat_pending("ws1", "jack", None).len(), 2);
        assert_eq!(s.chat_pending("ws1", "jack", Some(&a.id)).len(), 1);
        assert!(s.chat_pending("ws2", "jack", None).is_empty());
        assert!(s.chat_pending("ws1", "stranger", None).is_empty());

        s.close_chat(&b.id).unwrap();
        assert_eq!(
            s.chat_pending("ws1", "jack", None).len(),
            1,
            "a closed chat stops delivering"
        );
        assert!(s.post_chat(&b.id, "user", "three").is_err());
    }

    #[test]
    fn non_participants_cannot_post_or_ack() {
        let (_tmp, mut s, chat) = seeded();
        let msg = s.post_chat(&chat.id, "user", "hi").unwrap();
        assert!(s.post_chat(&chat.id, "stranger", "hi").is_err());
        assert!(s.ack_chat(&chat.id, "stranger", &msg.id).is_err());
        assert!(s.ack_chat(&chat.id, "jack", "cm-missing").is_err());
    }
}
