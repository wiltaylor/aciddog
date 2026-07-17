//! Registry credential store: gitcred-style private file layout (one 0700
//! dir per credential, 0600 meta + secret files) plus a registry-host →
//! credential assignment map. Secrets never appear in list responses; they
//! only leave this module as in-memory auth material for the OCI client.

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::dirs::{Dirs, write_private};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredMeta {
    pub name: String,
    /// "user_pass" or "token".
    pub kind: String,
    #[serde(default)]
    pub username: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assignment {
    pub host: String,
    pub credential: String,
}

/// In-memory auth material for one registry.
#[derive(Debug, Clone)]
pub struct RegistryAuth {
    pub username: String,
    pub password: String,
}

pub struct CredStore {
    base: PathBuf,
    registries_file: PathBuf,
}

impl CredStore {
    pub fn new(dirs: &Dirs) -> Self {
        Self {
            base: dirs.credentials(),
            registries_file: dirs.registries_file(),
        }
    }

    fn dir(&self, name: &str) -> Result<PathBuf> {
        if !crate::model::valid_slug(name) {
            bail!("credential name must be a kebab-case slug")
        }
        Ok(self.base.join(name))
    }

    pub fn save(&self, name: &str, kind: &str, username: Option<&str>, secret: &str) -> Result<()> {
        if !matches!(kind, "user_pass" | "token") {
            bail!("credential kind must be user_pass or token")
        }
        if kind == "user_pass" && username.unwrap_or("").is_empty() {
            bail!("user_pass credentials require a username")
        }
        if secret.is_empty() {
            bail!("credential secret must not be empty")
        }
        let dir = self.dir(name)?;
        aciddog_common::dirs::ensure_private_dir(&dir)?;
        let meta = CredMeta {
            name: name.into(),
            kind: kind.into(),
            username: username.map(str::to_owned),
        };
        write_private(
            &dir.join("meta.json"),
            serde_json::to_vec(&meta)?.as_slice(),
        )?;
        write_private(&dir.join("secret"), secret.as_bytes())?;
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<CredMeta>> {
        let mut out = Vec::new();
        let Ok(entries) = std::fs::read_dir(&self.base) else {
            return Ok(out);
        };
        for entry in entries.flatten() {
            let meta_path = entry.path().join("meta.json");
            if let Ok(bytes) = std::fs::read(&meta_path)
                && let Ok(meta) = serde_json::from_slice::<CredMeta>(&bytes)
            {
                out.push(meta);
            }
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    pub fn delete(&self, name: &str) -> Result<()> {
        let dir = self.dir(name)?;
        if dir.exists() {
            std::fs::remove_dir_all(&dir)?;
        }
        // Drop any assignments pointing at it.
        let remaining: Vec<Assignment> = self
            .assignments()?
            .into_iter()
            .filter(|a| a.credential != name)
            .collect();
        self.write_assignments(&remaining)
    }

    pub fn assignments(&self) -> Result<Vec<Assignment>> {
        match std::fs::read(&self.registries_file) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes).unwrap_or_default()),
            Err(_) => Ok(Vec::new()),
        }
    }

    fn write_assignments(&self, assignments: &[Assignment]) -> Result<()> {
        write_private(
            &self.registries_file,
            serde_json::to_vec_pretty(assignments)?.as_slice(),
        )?;
        Ok(())
    }

    /// Assign (or with `credential = None` unassign) a registry host.
    pub fn assign(&self, host: &str, credential: Option<&str>) -> Result<()> {
        if host.is_empty() || host.contains('/') {
            bail!("host must be a bare registry host (e.g. ghcr.io)")
        }
        let mut assignments: Vec<Assignment> = self
            .assignments()?
            .into_iter()
            .filter(|a| a.host != host)
            .collect();
        if let Some(name) = credential {
            if !self.dir(name)?.join("meta.json").exists() {
                bail!("unknown credential {name:?}")
            }
            assignments.push(Assignment {
                host: host.into(),
                credential: name.into(),
            });
        }
        assignments.sort_by(|a, b| a.host.cmp(&b.host));
        self.write_assignments(&assignments)
    }

    /// Auth material for a registry host; None means pull anonymously.
    pub fn auth_for(&self, host: &str) -> Result<Option<RegistryAuth>> {
        let Some(assignment) = self.assignments()?.into_iter().find(|a| a.host == host) else {
            return Ok(None);
        };
        let dir = self.dir(&assignment.credential)?;
        let meta: CredMeta = serde_json::from_slice(
            &std::fs::read(dir.join("meta.json"))
                .with_context(|| format!("credential {:?} is missing", assignment.credential))?,
        )?;
        let secret = std::fs::read_to_string(dir.join("secret"))
            .with_context(|| format!("credential {:?} has no secret", assignment.credential))?
            .trim_end_matches('\n')
            .to_string();
        Ok(Some(RegistryAuth {
            username: meta.username.unwrap_or_else(|| "token".into()),
            password: secret,
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, CredStore) {
        let temp = tempfile::tempdir().unwrap();
        unsafe {
            std::env::remove_var("ACIDDOG_MODEL_SOCKET");
        }
        let dirs = Dirs {
            config: temp.path().join("config"),
            data: temp.path().join("data"),
            state: temp.path().join("state"),
            runtime: temp.path().join("runtime"),
        };
        dirs.ensure().unwrap();
        let store = CredStore::new(&dirs);
        (temp, store)
    }

    #[test]
    fn save_list_delete_never_exposes_secrets() {
        let (_t, s) = store();
        s.save("ghcr", "token", None, "supersecret").unwrap();
        s.save("harbor", "user_pass", Some("wil"), "hunter2")
            .unwrap();
        let listed = s.list().unwrap();
        assert_eq!(listed.len(), 2);
        assert!(serde_json::to_string(&listed).unwrap().contains("wil"));
        assert!(!serde_json::to_string(&listed).unwrap().contains("hunter2"));
        s.delete("ghcr").unwrap();
        assert_eq!(s.list().unwrap().len(), 1);
    }

    #[test]
    fn assignments_map_hosts_to_credentials() {
        let (_t, s) = store();
        s.save("ghcr", "token", None, "tok").unwrap();
        assert!(s.assign("ghcr.io", Some("nope")).is_err());
        s.assign("ghcr.io", Some("ghcr")).unwrap();
        let auth = s.auth_for("ghcr.io").unwrap().unwrap();
        assert_eq!(auth.username, "token");
        assert_eq!(auth.password, "tok");
        assert!(s.auth_for("docker.io").unwrap().is_none());
        s.assign("ghcr.io", None).unwrap();
        assert!(s.auth_for("ghcr.io").unwrap().is_none());
        // Deleting a credential drops its assignments.
        s.assign("ghcr.io", Some("ghcr")).unwrap();
        s.delete("ghcr").unwrap();
        assert!(s.assignments().unwrap().is_empty());
    }

    #[test]
    fn validates_input() {
        let (_t, s) = store();
        assert!(s.save("Bad Name", "token", None, "x").is_err());
        assert!(s.save("ok", "weird", None, "x").is_err());
        assert!(s.save("ok", "user_pass", None, "x").is_err());
        assert!(s.save("ok", "token", None, "").is_err());
        assert!(s.assign("ghcr.io/repo", Some("ok")).is_err());
    }
}
