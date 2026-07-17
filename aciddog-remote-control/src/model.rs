#![cfg_attr(windows, allow(dead_code))]

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MachineKind {
    Native,
    Ssh,
    Command,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Machine {
    pub id: String,
    pub name: String,
    pub display_name: String,
    pub kind: MachineKind,
    pub approved: bool,
    pub online: bool,
    pub public_key: Option<String>,
    pub ssh: Option<SshConfig>,
    #[serde(default)]
    pub command: Option<CommandConfig>,
    #[serde(default)]
    pub vnc: Option<VncEndpoint>,
    #[serde(default)]
    pub blocked_commands: Vec<String>,
    pub created_at: String,
    pub last_seen_at: Option<String>,
}

/// A machine whose PTY is an arbitrary argv — the connect path for ephemeral
/// environments (`docker exec`, `vmlab exec`, ...). Stores no secrets.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandConfig {
    pub argv: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub env: Vec<(String, String)>,
    /// Run argv on this SSH machine instead of locally.
    #[serde(default)]
    pub via: Option<String>,
}

/// A VNC console reachable from the daemon host (auth-less RFB only, the
/// QEMU/`-vnc unix:` default). Remote tunnelled endpoints are not supported.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum VncEndpoint {
    Unix { path: String },
    Tcp { host: String, port: u16 },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshConfig {
    pub host: String,
    #[serde(default = "default_ssh_port")]
    pub port: u16,
    pub username: String,
    pub host_key: String,
    pub auth_kind: String,
    #[serde(default)]
    pub elevation_profile: Option<String>,
    #[serde(default)]
    pub enable_command: Option<String>,
    #[serde(default)]
    pub enable_prompt: Option<String>,
    #[serde(default)]
    pub enable_success: Option<String>,
}
fn default_ssh_port() -> u16 {
    22
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Grant {
    pub machine: String,
    #[serde(default)]
    pub elevation: bool,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default)]
    pub vnc: bool,
    #[serde(default)]
    pub blocked_commands: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capability {
    pub token: String,
    pub workspace: String,
    pub agent: String,
    #[serde(default)]
    pub instance: Option<String>,
    pub grants: Vec<Grant>,
    pub expires_at: i64,
    pub last_used_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShellSnapshot {
    pub id: String,
    pub machine: String,
    pub agent: String,
    pub elevated: bool,
    pub interactive: bool,
    pub cursor: u64,
    pub exited: bool,
    pub exit_code: Option<i32>,
    pub created_at: String,
}

pub fn valid_slug(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && value
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}
