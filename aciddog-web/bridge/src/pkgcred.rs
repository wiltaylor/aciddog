//! Credential assignments for PACKAGE repositories (Settings → Packages →
//! Repositories). The `aciddog-pkg` CLI itself uses ambient git auth only
//! (with `GIT_TERMINAL_PROMPT=0`, so private repos fail instead of hanging);
//! the bridge closes the gap by remembering which stored git credential each
//! package repo uses and injecting it into every network-touching pkg
//! invocation as per-URL command-scope git config — env only, never argv.
//!
//! The assignment file holds names and urls, never secret material. Per-URL
//! scoping (`credential.<url>.helper`) means several repos with different
//! credentials coexist in one invocation, and unassigned repos keep their
//! ambient behaviour. SSH keys don't apply: the bridge only accepts https or
//! local-path package repo sources.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::gitcred::{self, CredKind};
use crate::pkg::PkgError;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct Assignments {
    #[serde(default)]
    version: u32,
    #[serde(default)]
    repos: Vec<Assignment>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Assignment {
    /// The pkg repo name (as configured in aciddog-pkg's repos.wcl).
    pub name: String,
    /// The repo's git URL (what git will ask credentials for).
    pub url: String,
    /// A gitcred store entry name — never secret material.
    pub credential: String,
}

fn file(gitcred_dir: &Path) -> PathBuf {
    gitcred_dir.join("pkg-repos.json")
}

fn load_assignments(gitcred_dir: &Path) -> Assignments {
    match std::fs::read(file(gitcred_dir)) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            tracing::warn!("corrupt pkg repo credential map: {e}");
            Assignments::default()
        }),
        Err(_) => Assignments::default(),
    }
}

fn save_assignments(gitcred_dir: &Path, a: &Assignments) -> Result<(), PkgError> {
    std::fs::create_dir_all(gitcred_dir).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("create {}: {e}", gitcred_dir.display()),
    })?;
    let path = file(gitcred_dir);
    let tmp = path.with_extension("json.tmp");
    let bytes = serde_json::to_vec_pretty(a).expect("assignments serialize");
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, &path))
        .map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: format!("write {}: {e}", path.display()),
        })
}

/// All current assignments (for the repos list and env building).
pub fn assignments(gitcred_dir: &Path) -> Vec<Assignment> {
    load_assignments(gitcred_dir).repos
}

/// Record (or replace) a repo's credential assignment.
pub fn assign(gitcred_dir: &Path, name: &str, url: &str, credential: &str) -> Result<(), PkgError> {
    let mut a = load_assignments(gitcred_dir);
    a.version = 1;
    a.repos.retain(|r| r.name != name);
    a.repos.push(Assignment {
        name: name.to_string(),
        url: url.to_string(),
        credential: credential.to_string(),
    });
    save_assignments(gitcred_dir, &a)
}

/// Drop a repo's assignment (no-op when absent).
pub fn unassign(gitcred_dir: &Path, name: &str) -> Result<(), PkgError> {
    let mut a = load_assignments(gitcred_dir);
    let before = a.repos.len();
    a.repos.retain(|r| r.name != name);
    if a.repos.len() == before {
        return Ok(());
    }
    save_assignments(gitcred_dir, &a)
}

/// Env pairs that give the pkg CLI's git children per-URL credentials for
/// every assigned repo: command-scope `credential.<url>.helper` entries (an
/// empty value first, so ambient helpers can't shadow the assigned one for
/// that URL) whose helper reads username/password from indexed env vars.
/// Unassigned repos keep ambient behaviour. Dangling credentials are skipped
/// with a warning rather than failing the whole operation.
pub fn git_env(gitcred_dir: &Path, pairs: &[(String, String)]) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut configs: Vec<(String, String)> = Vec::new();
    for (i, (url, cred_name)) in pairs.iter().enumerate() {
        if !url.starts_with("https://") {
            continue; // local-path repos need no credentials
        }
        let cred = match gitcred::load(gitcred_dir, cred_name) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(url = %url, credential = %cred_name, "pkg repo credential unusable: {e:?}");
                continue;
            }
        };
        let username = match cred.kind {
            CredKind::GithubToken => "x-access-token".to_string(),
            CredKind::UserPass => cred.username.clone().unwrap_or_default(),
            CredKind::SshKey => {
                tracing::warn!(url = %url, credential = %cred_name, "ssh keys don't apply to https package repos; skipping");
                continue;
            }
        };
        let secret = match cred.secret() {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(credential = %cred_name, "pkg repo credential secret unreadable: {e:?}");
                continue;
            }
        };
        let user_var = format!("ACIDDOG_PKG_GIT_USER_{i}");
        let pass_var = format!("ACIDDOG_PKG_GIT_PASS_{i}");
        env.push((user_var.clone(), username));
        env.push((pass_var.clone(), secret));
        let key = format!("credential.{url}.helper");
        configs.push((key.clone(), String::new())); // reset helpers for this URL
        configs.push((
            key,
            format!("!f() {{ echo \"username=${{{user_var}}}\"; echo \"password=${{{pass_var}}}\"; }}; f"),
        ));
    }
    if configs.is_empty() {
        return Vec::new();
    }
    env.push(("GIT_CONFIG_COUNT".into(), configs.len().to_string()));
    for (i, (k, v)) in configs.into_iter().enumerate() {
        env.push((format!("GIT_CONFIG_KEY_{i}"), k));
        env.push((format!("GIT_CONFIG_VALUE_{i}"), v));
    }
    env
}

/// The env for a normal pkg invocation: every assigned repo's credential.
pub fn env_for_all(gitcred_dir: &Path) -> Vec<(String, String)> {
    let pairs: Vec<(String, String)> = assignments(gitcred_dir)
        .into_iter()
        .map(|a| (a.url, a.credential))
        .collect();
    git_env(gitcred_dir, &pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_cred(base: &Path, name: &str, kind: &str, username: Option<&str>, secret: &str) {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("meta.json"),
            serde_json::json!({
                "version": 1, "name": name, "kind": kind,
                "username": username, "label": null, "created_at": 1234,
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("secret"), secret).unwrap();
    }

    #[test]
    fn assignments_round_trip_and_unassign() {
        let tmp = tempfile::tempdir().unwrap();
        assign(tmp.path(), "core", "https://example.com/core", "gh").unwrap();
        assign(tmp.path(), "extra", "https://example.com/extra", "gh2").unwrap();
        // Replace in place.
        assign(tmp.path(), "core", "https://example.com/core", "gh3").unwrap();
        let a = assignments(tmp.path());
        assert_eq!(a.len(), 2);
        assert_eq!(
            a.iter().find(|x| x.name == "core").unwrap().credential,
            "gh3"
        );
        unassign(tmp.path(), "core").unwrap();
        assert_eq!(assignments(tmp.path()).len(), 1);
        unassign(tmp.path(), "core").unwrap(); // absent = no-op
    }

    #[test]
    fn git_env_builds_per_url_helpers() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "gh", "github_token", None, "tok-123\n");
        write_cred(tmp.path(), "up", "user_pass", Some("alice"), "pw");
        let env = git_env(
            tmp.path(),
            &[
                ("https://github.com/you/core".into(), "gh".into()),
                ("https://git.example.com/x".into(), "up".into()),
                ("/local/path".into(), "gh".into()), // local: skipped
                ("https://gone.example".into(), "nope".into()), // dangling: skipped
            ],
        );
        let get = |k: &str| env.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        // Two usable pairs -> 4 config entries (reset + helper each).
        assert_eq!(get("GIT_CONFIG_COUNT").unwrap(), "4");
        assert_eq!(get("ACIDDOG_PKG_GIT_USER_0").unwrap(), "x-access-token");
        assert_eq!(get("ACIDDOG_PKG_GIT_PASS_0").unwrap(), "tok-123");
        assert_eq!(get("ACIDDOG_PKG_GIT_USER_1").unwrap(), "alice");
        assert_eq!(
            get("GIT_CONFIG_KEY_0").unwrap(),
            "credential.https://github.com/you/core.helper"
        );
        assert_eq!(get("GIT_CONFIG_VALUE_0").unwrap(), "");
        assert!(get("GIT_CONFIG_VALUE_1")
            .unwrap()
            .contains("ACIDDOG_PKG_GIT_PASS_0"));
        // The secret never appears inside config values (env-indirected).
        assert!(env
            .iter()
            .all(|(k, v)| k.starts_with("ACIDDOG_PKG_GIT_") || !v.contains("tok-123")));

        // Nothing usable -> empty env (no stray GIT_CONFIG_COUNT).
        assert!(git_env(tmp.path(), &[("/x".into(), "gh".into())]).is_empty());
    }
}
