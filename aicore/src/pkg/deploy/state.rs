//! Deploy bookkeeping: which files and settings keys aicore wrote, per
//! package × (harness, scope) target. Machine-owned JSON — the WCL
//! requirement covers user-facing files; nobody edits this.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::merge::Written;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct DeployState {
    #[serde(default)]
    pub version: u32,
    /// Keyed by package name.
    #[serde(default)]
    pub deployments: BTreeMap<String, PackageDeployment>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PackageDeployment {
    pub version: String,
    /// Why this deployment exists: "direct" and/or "profile:<name>".
    #[serde(default)]
    pub via: Vec<String>,
    /// Keyed by "<harness>" (scope is implied by which state file this is).
    #[serde(default)]
    pub targets: BTreeMap<String, TargetState>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TargetState {
    #[serde(default)]
    pub files: Vec<FileRecord>,
    #[serde(default)]
    pub settings: Vec<SettingsRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FileRecord {
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingsRecord {
    pub file: String,
    pub written: Vec<Written>,
}

impl DeployState {
    pub fn load(path: &Path) -> Result<DeployState> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("corrupt deploy state {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(DeployState::default()),
            Err(e) => Err(e).context(format!("failed to read {}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    /// How many deployments (any package, any target) record this file —
    /// the refcount that keeps shared destinations (e.g. `.agents/skills`,
    /// read by both pi and omp) alive until the last owner is undeployed.
    pub fn file_owners(&self, path: &str) -> usize {
        self.deployments
            .values()
            .flat_map(|d| d.targets.values())
            .flat_map(|t| &t.files)
            .filter(|f| f.path == path)
            .count()
    }

    /// Previously recorded settings writes for (package, harness, file).
    pub fn previous_written(&self, pkg: &str, harness: &str, file: &str) -> Vec<Written> {
        self.deployments
            .get(pkg)
            .and_then(|d| d.targets.get(harness))
            .map(|t| {
                t.settings
                    .iter()
                    .filter(|s| s.file == file)
                    .flat_map(|s| s.written.iter().cloned())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn previous_file_hash(&self, pkg: &str, harness: &str, path: &str) -> Option<String> {
        self.deployments
            .get(pkg)?
            .targets
            .get(harness)?
            .files
            .iter()
            .find(|f| f.path == path)
            .map(|f| f.sha256.clone())
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(Sha256::digest(bytes))
}
