use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvStatus {
    Creating,
    Ready,
    Error,
    Destroying,
    Destroyed,
}

impl EnvStatus {
    pub fn is_live(self) -> bool {
        matches!(self, EnvStatus::Creating | EnvStatus::Ready)
    }
}

/// A single ephemeral environment. Persisted so the daemon can reconcile,
/// enforce caps, and reap on TTL across restarts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvRecord {
    pub id: String,
    pub name: String,
    pub template: Option<String>,
    pub backend: String,
    pub host: String,
    /// remote-control machine name once registered.
    pub machine: Option<String>,
    pub spec_json: String,
    /// Container id / lab work dir — the provider's handle.
    pub provider_ref: Option<String>,
    pub status: EnvStatus,
    pub error: Option<String>,
    pub owner_workspace: String,
    pub owner_agent: String,
    pub owner_instance: Option<String>,
    pub created_at: String,
    pub expires_at: Option<i64>,
    pub destroyed_at: Option<String>,
}

/// What an agent capability may do. Templates it may spin up, whether it may
/// pass arbitrary specs, and per-agent concurrency/TTL limits.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EnvGrant {
    #[serde(default)]
    pub templates: Vec<String>,
    #[serde(default)]
    pub arbitrary: bool,
    #[serde(default = "default_max_environments")]
    pub max_environments: u32,
    #[serde(default)]
    pub ttl_minutes: Option<u64>,
}

impl Default for EnvGrant {
    fn default() -> Self {
        EnvGrant {
            templates: Vec::new(),
            arbitrary: false,
            max_environments: default_max_environments(),
            ttl_minutes: None,
        }
    }
}

fn default_max_environments() -> u32 {
    2
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Capability {
    pub token: String,
    pub workspace: String,
    pub agent: String,
    #[serde(default)]
    pub instance: Option<String>,
    pub grant: EnvGrant,
    pub expires_at: i64,
}

/// The validated, merged environment spec a provider acts on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedSpec {
    pub backend: String,
    pub host: String,
    // docker
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub shell: Option<String>,
    #[serde(default)]
    pub mounts: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub memory: Option<String>,
    #[serde(default)]
    pub cpus: Option<f64>,
    #[serde(default)]
    pub network: Option<String>,
    #[serde(default)]
    pub vnc_port: Option<u16>,
    // vmlab
    #[serde(default)]
    pub lab_dir: Option<String>,
    #[serde(default)]
    pub vm: Option<String>,
    #[serde(default)]
    pub vnc: bool,
    // policy
    #[serde(default)]
    pub blocked_commands: Vec<String>,
    #[serde(default)]
    pub ttl_minutes: Option<u64>,
}

/// A slug for env names / remote-control machine names: kebab-case, <=64.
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
