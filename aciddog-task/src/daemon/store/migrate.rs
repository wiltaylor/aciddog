use super::State;
use crate::model::DEFAULT_BOARD_NAME;

/// Bump when the persisted shape changes incompatibly. Versions with a
/// `migrate` arm below upgrade in place; anything else is renamed to
/// `state.json.bak` and the daemon starts fresh.
pub(super) const STATE_VERSION: u32 = 5;

/// v2 → v3: boards gained `workspace` + `name`. Every v2 board was its
/// workspace's only board with id == workspace id.
/// v3 → v4: columns lost `status` (the rightmost column is the done column);
/// serde drops the stale keys on the next save, so only the version moves.
/// v4 → v5: chats and chat messages were added compatibly (serde defaults),
/// so only the version moves.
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
