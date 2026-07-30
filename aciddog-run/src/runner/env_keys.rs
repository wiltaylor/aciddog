//! The identity variables a session exports, and therefore the ones a
//! spawned harness must never simply inherit.
//!
//! A session exports `ACIDDOG_TASK_AGENT` / `ACIDDOG_TASK_TASK` into its
//! harness so the agent's own `aciddog-task` commands know who they are
//! (`runner/mod.rs`). Every process the agent then starts inherits them — a
//! test, a script, a command typed in its shell — and if that process is (or
//! reaches) `aciddog-run`, it used to come up wearing the same badge: same
//! registration, same mailbox, check-in prompts for a card someone else is
//! editing (t-4593a4d222d6).
//!
//! Identity therefore belongs to a session, not to an environment. `pty::spawn`
//! removes every key below before applying the variables this session actually
//! owns, so a legitimate harness is unchanged while a stray one inherits no
//! identity at all.
//!
//! `tests/common/mod.rs` scrubs this same list (plus its own hermeticity
//! knobs) when it spawns `aciddog-run` — one list, so the two cannot drift.

/// Identity, routing and role keys `aciddog-run` reads or exports. Removed
/// from every harness command before the session pushes back what it owns.
pub const IDENTITY_KEYS: [&str; 9] = [
    // Task identity: who this agent is, and the card it holds.
    "ACIDDOG_TASK_AGENT",
    "ACIDDOG_TASK_TASK",
    // Where the daemon is, and which board is the default.
    "ACIDDOG_TASK_SOCKET",
    "ACIDDOG_TASK_WORKSPACE",
    // Session roles: drain-then-exit, standing instance.
    "ACIDDOG_MAIL_WORKER",
    "ACIDDOG_PINNED_AGENT",
    // Chat identity: the definition name a session answers as, the single
    // channel a dedicated instance serves, and where transcripts land.
    "ACIDDOG_CHAT_AGENT",
    "ACIDDOG_CHAT_ID",
    "ACIDDOG_CHAT_LOG_DIR",
];
