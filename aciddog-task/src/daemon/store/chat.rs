use serde_json::json;

use super::{Result, Store, invalid, not_found};
use crate::model::{
    ACTOR_USER, ChatMessage, ChatSession, ChatStatus, MailboxStatus, gen_id, now_iso,
    validate_board_id, validate_chat_title,
};

/// The mail body a chat message fans out as. Delivered through the ordinary
/// mailbox path, so the receiving agent's idle driver injects it verbatim.
fn chat_mail_body(chat: &ChatSession, author: &str, body: &str) -> String {
    format!(
        "[chat {id}: \"{title}\"] New message from {author}:\n{body}\n\n\
         You are a participant in this chat. Reply ONLY if you have something \
         genuinely valuable to add — most messages need no reply from you, and \
         staying silent is the correct default. To reply, run this shell \
         command: `aciddog-task chat post {id} \"<message>\"` (`aciddog-task` \
         is a CLI tool installed on this machine, not a chat command or \
         function — replies typed as plain text are not delivered). To read \
         the thread: `aciddog-task chat show {id}`. Do not use `mail send` to \
         reply to chat messages.",
        id = chat.id,
        title = chat.title,
    )
}

impl Store {
    // ----- chat sessions -----------------------------------------------------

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
        let mut seen = Vec::new();
        for id in participants {
            let agent = self
                .agent(id)
                .ok_or_else(|| not_found(format!("no agent '{id}'")))?;
            if agent.mailbox_status != Some(MailboxStatus::Active) {
                return Err(invalid(format!(
                    "agent '{id}' has no active definition mailbox"
                )));
            }
            if seen.contains(id) {
                return Err(invalid(format!("duplicate participant '{id}'")));
            }
            seen.push(id.clone());
        }
        let chat = ChatSession {
            id: gen_id("ch"),
            workspace: workspace.to_string(),
            title: title.to_string(),
            participants: participants.to_vec(),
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

    /// Append a message and fan it out as mail to every participant except
    /// the author — chat delivery rides the ordinary mailbox path.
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
        let mail_body = chat_mail_body(&chat, from, body);
        for participant in chat.participants.iter().filter(|p| *p != from) {
            // An archived mailbox means the definition was removed while the
            // chat stayed open; skip it rather than failing the whole post.
            if self
                .agent(participant)
                .is_some_and(|a| a.mailbox_status == Some(MailboxStatus::Active))
            {
                self.send_mail(from, participant, None, &mail_body)?;
            }
        }
        Ok(msg)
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
        // Ack this chat's undelivered fan-out mail — nobody should be woken
        // (mail-worker spawned) to answer a chat that no longer exists. The
        // body prefix is daemon-authored by `chat_mail_body`, so it reliably
        // identifies the chat's fan-out messages.
        let prefix = format!("[chat {id}:");
        let now = now_iso();
        let mut acked = 0u32;
        for message in &mut self.state.messages {
            if message.acked_at.is_none() && message.body.starts_with(&prefix) {
                message.acked_at = Some(now.clone());
                acked += 1;
            }
        }
        if acked > 0 {
            self.emit("message.changed", json!({"acked": acked}));
        }
        self.emit("chat.closed", json!({"chat": chat, "workspace": workspace}));
        Ok(chat)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_mail_body_carries_id_and_reply_instructions() {
        let chat = ChatSession {
            id: "ch-abc".into(),
            workspace: "ws1".into(),
            title: "Design review".into(),
            participants: vec!["a-1".into(), "a-2".into()],
            status: ChatStatus::Open,
            created_at: now_iso(),
            closed_at: None,
        };
        let body = chat_mail_body(&chat, "user", "what do we think?");
        assert!(body.contains("[chat ch-abc: \"Design review\"]"), "{body}");
        assert!(body.contains("from user"), "{body}");
        assert!(body.contains("what do we think?"), "{body}");
        assert!(body.contains("aciddog-task chat post ch-abc"), "{body}");
        assert!(body.contains("aciddog-task chat show ch-abc"), "{body}");
        assert!(body.contains("Reply ONLY"), "{body}");
    }
}
