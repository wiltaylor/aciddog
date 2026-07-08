//! Single source of truth for the agent-socket path. Used by the bridge
//! (`config.rs`) and included into the separate `webui` CLI binary via a
//! `#[path]` mod, so the two can never drift.

use std::path::PathBuf;

/// `$WEBUI_AGENT_SOCK`, defaulting to `~/.webui/agent.sock`.
pub fn agent_socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("WEBUI_AGENT_SOCK") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".webui").join("agent.sock")
}
