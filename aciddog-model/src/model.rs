use serde::{Deserialize, Serialize};

/// CPU architecture of a model target. Weights are arch-independent, but
/// runner images may differ per arch (e.g. CUDA x86_64 vs DGX Spark aarch64).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Arch {
    X86_64,
    Aarch64,
}

impl Arch {
    pub fn parse(uname_m: &str) -> Option<Arch> {
        match uname_m.trim() {
            "x86_64" | "amd64" => Some(Arch::X86_64),
            "aarch64" | "arm64" => Some(Arch::Aarch64),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GpuInfo {
    pub index: u32,
    pub name: String,
    pub vram_mb: u64,
}

/// Hardware inventory probed from a target over its remote shell.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareInfo {
    pub arch: Arch,
    pub cpu_model: Option<String>,
    pub cpus: u32,
    pub ram_mb: u64,
    pub gpus: Vec<GpuInfo>,
    pub unified_memory: bool,
    /// Size/free space of the filesystem holding the target's model dir.
    pub disk_total_mb: u64,
    pub disk_free_mb: u64,
    pub probed_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeployStatus {
    Pending,
    Pulling,
    Starting,
    Running,
    Unhealthy,
    Error,
    Stopping,
    Stopped,
}

impl DeployStatus {
    pub fn is_live(self) -> bool {
        matches!(
            self,
            DeployStatus::Pending
                | DeployStatus::Pulling
                | DeployStatus::Starting
                | DeployStatus::Running
                | DeployStatus::Unhealthy
        )
    }
    pub fn as_str(self) -> &'static str {
        match self {
            DeployStatus::Pending => "pending",
            DeployStatus::Pulling => "pulling",
            DeployStatus::Starting => "starting",
            DeployStatus::Running => "running",
            DeployStatus::Unhealthy => "unhealthy",
            DeployStatus::Error => "error",
            DeployStatus::Stopping => "stopping",
            DeployStatus::Stopped => "stopped",
        }
    }
    pub fn parse(s: &str) -> DeployStatus {
        match s {
            "pending" => DeployStatus::Pending,
            "pulling" => DeployStatus::Pulling,
            "starting" => DeployStatus::Starting,
            "running" => DeployStatus::Running,
            "unhealthy" => DeployStatus::Unhealthy,
            "stopping" => DeployStatus::Stopping,
            "stopped" => DeployStatus::Stopped,
            _ => DeployStatus::Error,
        }
    }
}

/// A model-runner deployment: one docker-compose project on one target,
/// serving one model behind an OpenAI-compatible API port.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Deployment {
    pub id: String,
    pub name: String,
    pub target: String,
    pub model: String,
    pub runner: String,
    /// User option values + port override, kept for reconcile/re-render.
    pub overrides_json: String,
    pub compose_project: String,
    /// compose.yaml path on the target.
    pub compose_path: String,
    /// Host port on the target exposing the OpenAI-compatible API.
    pub api_port: u16,
    /// Absolute model dir on the target mounted as the MODEL volume.
    pub model_path: String,
    pub status: DeployStatus,
    pub error: Option<String>,
    pub created_at: String,
    pub stopped_at: Option<String>,
}

/// Pull job lifecycle: weights travel registry → daemon cache → target.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullStatus {
    Queued,
    Resolving,
    FetchingCache,
    Transferring,
    Finalizing,
    Ready,
    Error,
    Canceled,
}

impl PullStatus {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            PullStatus::Ready | PullStatus::Error | PullStatus::Canceled
        )
    }
    pub fn as_str(self) -> &'static str {
        match self {
            PullStatus::Queued => "queued",
            PullStatus::Resolving => "resolving",
            PullStatus::FetchingCache => "fetching_cache",
            PullStatus::Transferring => "transferring",
            PullStatus::Finalizing => "finalizing",
            PullStatus::Ready => "ready",
            PullStatus::Error => "error",
            PullStatus::Canceled => "canceled",
        }
    }
    pub fn parse(s: &str) -> PullStatus {
        match s {
            "queued" => PullStatus::Queued,
            "resolving" => PullStatus::Resolving,
            "fetching_cache" => PullStatus::FetchingCache,
            "transferring" => PullStatus::Transferring,
            "finalizing" => PullStatus::Finalizing,
            "ready" => PullStatus::Ready,
            "canceled" => PullStatus::Canceled,
            _ => PullStatus::Error,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PullJob {
    pub id: String,
    /// OCI reference the job pulls.
    pub reference: String,
    /// Resolved manifest digest (None until `resolving` completes).
    pub manifest_digest: Option<String>,
    /// Config target name the weights land on.
    pub target: String,
    /// Model preset name (for display + deploy correlation).
    pub model: String,
    pub status: PullStatus,
    pub layers_total: u32,
    pub layers_done: u32,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub current_layer: Option<String>,
    pub error: Option<String>,
    pub resumable: bool,
    /// Final model dir on the target once ready.
    pub dest_dir: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub finished_at: Option<String>,
}

/// One file of a resolved model artifact (an OCI layer mapped to a filename).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelFile {
    pub digest: String,
    pub size: u64,
    pub filename: String,
    pub media_type: String,
}

/// A resolved OCI model artifact: manifest digest + its file layers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedModel {
    pub reference: String,
    pub manifest_digest: String,
    pub files: Vec<ModelFile>,
    pub total_bytes: u64,
}

/// A model installed on a target (a completed pull).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TargetModel {
    pub target: String,
    pub manifest_digest: String,
    pub reference: String,
    pub dest_dir: String,
    pub installed_at: String,
}

/// A named OCI registry runner images and model weights live in. Credentials
/// attach per-host through the regcred assignment store.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Registry {
    pub name: String,
    pub host: String,
    /// Allow plain-HTTP access (self-hosted LAN registries without TLS).
    pub insecure: bool,
    pub created_at: String,
}

/// A slug for deployment names / compose projects: kebab-case, <=64.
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

pub fn trim_slug(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    cleaned.chars().take(64).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arch_parses_uname_output() {
        assert_eq!(Arch::parse("x86_64\n"), Some(Arch::X86_64));
        assert_eq!(Arch::parse("aarch64"), Some(Arch::Aarch64));
        assert_eq!(Arch::parse("arm64"), Some(Arch::Aarch64));
        assert_eq!(Arch::parse("riscv64"), None);
    }

    #[test]
    fn statuses_round_trip() {
        for s in [
            DeployStatus::Pending,
            DeployStatus::Pulling,
            DeployStatus::Starting,
            DeployStatus::Running,
            DeployStatus::Unhealthy,
            DeployStatus::Error,
            DeployStatus::Stopping,
            DeployStatus::Stopped,
        ] {
            assert_eq!(DeployStatus::parse(s.as_str()), s);
        }
        for s in [
            PullStatus::Queued,
            PullStatus::Resolving,
            PullStatus::FetchingCache,
            PullStatus::Transferring,
            PullStatus::Finalizing,
            PullStatus::Ready,
            PullStatus::Error,
            PullStatus::Canceled,
        ] {
            assert_eq!(PullStatus::parse(s.as_str()), s);
        }
        assert!(DeployStatus::Pulling.is_live());
        assert!(!DeployStatus::Stopped.is_live());
        assert!(PullStatus::Ready.is_terminal());
        assert!(!PullStatus::Transferring.is_terminal());
    }

    #[test]
    fn slugs_validate_and_trim() {
        assert!(valid_slug("qwen3-32b"));
        assert!(!valid_slug("-bad"));
        assert!(!valid_slug("Bad"));
        assert_eq!(trim_slug("Qwen3 32B!"), "qwen3-32b-");
    }
}
