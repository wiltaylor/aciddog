use super::State;
use crate::model::DEFAULT_BOARD_NAME;

/// Bump when the persisted shape changes incompatibly. Versions with a
/// `migrate` arm below upgrade in place; anything else is renamed to
/// `state.json.bak` and the daemon starts fresh.
pub(super) const STATE_VERSION: u32 = 6;

/// v2 → v3: boards gained `workspace` + `name`. Every v2 board was its
/// workspace's only board with id == workspace id.
/// v3 → v4: columns lost `status` (the rightmost column is the done column);
/// serde drops the stale keys on the next save, so only the version moves.
/// v4 → v5: chats and chat messages were added compatibly (serde defaults),
/// so only the version moves.
/// v5 → v6: chat stopped riding the mailbox path. Participants and message
/// authors were mailbox agent ids and are now workspace agent-definition
/// names, so both are remapped through the agent registry.
pub(super) fn migrate(mut state: State) -> State {
    if state.version == 2 {
        for b in &mut state.boards {
            b.workspace = b.id.clone();
            b.name = DEFAULT_BOARD_NAME.into();
        }
        state.version = 3;
    }
    if state.version == 3 {
        state.version = 4;
    }
    if state.version == 4 {
        state.version = 5;
    }
    if state.version == 5 {
        // Definition mailboxes registered under the definition's own name, so
        // the row's `definition` (else `name`) is the new participant key. An
        // id with no surviving row is left as-is: it no longer matches any
        // definition, which is the same outcome as a deleted participant.
        let names: std::collections::HashMap<&str, String> = state
            .agents
            .iter()
            .map(|a| {
                (
                    a.id.as_str(),
                    a.definition.clone().unwrap_or_else(|| a.name.clone()),
                )
            })
            .collect();
        for message in &mut state.chat_messages {
            if let Some(name) = names.get(message.from.as_str()) {
                message.from = name.clone();
            }
        }
        for chat in &mut state.chats {
            for participant in &mut chat.participants {
                if let Some(name) = names.get(participant.as_str()) {
                    *participant = name.clone();
                }
            }
            // Existing history already went out as mail. Start every cursor at
            // the newest message so nobody is re-delivered the whole backlog.
            let last = state
                .chat_messages
                .iter()
                .rfind(|m| m.chat == chat.id)
                .map(|m| m.id.clone());
            chat.delivered = match last {
                Some(id) => chat
                    .participants
                    .iter()
                    .map(|p| (p.clone(), id.clone()))
                    .collect(),
                None => Default::default(),
            };
        }
        state.version = 6;
    }
    // `worktree` was added compatibly in v4. Existing repository cards use
    // their already-stable task id, matching newly created cards.
    for task in &mut state.tasks {
        if task.repository.is_some() && task.worktree.is_none() {
            task.worktree = Some(task.id.clone());
        }
    }
    // Blocked supersedes queued (blocking now clears `queued_at`, and a
    // blocked card holds no WIP slot). Older states could carry both; the
    // freed slots promote lazily on the next mutation touching the column.
    for task in &mut state.tasks {
        if task.blocked.is_some() {
            task.queued_at = None;
        }
    }
    state
}
