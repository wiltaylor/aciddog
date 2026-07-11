//! Settings: git credential store. Named credentials (ssh key, username/
//! password, GitHub token) that workspace repos reference by name.
//!
//! Storage follows aciddog-subman's snapshot pattern: a 0700 base dir
//! (`~/.local/share/aciddog-web/git-credentials`, `HERDR_WEB_GITCRED_DIR`
//! override), one 0700 dir per credential holding `meta.json` + `secret`
//! (0600, atomic tmp+rename writes), and an exclusive flock on `.lock` for
//! every mutation. Secret material never appears in list responses, WCL
//! files, URLs, argv, or logs — it travels only in POST bodies on the way in
//! and child-process env/key-file paths on the way out (see gitrepo.rs).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::pkg::validate_name;
use crate::routes::AppState;

const MAX_SECRET_LEN: usize = 64 * 1024;
const MAX_USERNAME_LEN: usize = 128;
const MAX_LABEL_LEN: usize = 128;

#[derive(Debug)]
pub enum GitCredError {
    InvalidInput(String),
    NotFound(String),
    Io(String),
}

impl From<std::io::Error> for GitCredError {
    fn from(e: std::io::Error) -> Self {
        GitCredError::Io(e.to_string())
    }
}

impl From<GitCredError> for ApiError {
    fn from(e: GitCredError) -> Self {
        match e {
            GitCredError::InvalidInput(m) => ApiError::bad_request(m),
            GitCredError::NotFound(m) => ApiError::not_found(m),
            GitCredError::Io(m) => ApiError::internal(m),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredKind {
    SshKey,
    UserPass,
    GithubToken,
}

/// The public (list) shape — everything except the secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Meta {
    pub version: u32,
    pub name: String,
    pub kind: CredKind,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    /// Unix seconds.
    pub created_at: u64,
}

/// What gitrepo.rs needs to authenticate a git invocation. The ssh key is
/// used from its 0600 store path directly; https secrets are read into memory
/// only to become child-process env.
pub struct Credential {
    pub kind: CredKind,
    pub username: Option<String>,
    pub secret_path: PathBuf,
}

impl Credential {
    /// The secret string for https kinds (trailing newline from pasting
    /// trimmed). Don't call for ssh keys — use `secret_path`.
    pub fn secret(&self) -> Result<String, GitCredError> {
        let raw = std::fs::read_to_string(&self.secret_path)
            .map_err(|e| GitCredError::Io(format!("read credential secret: {e}")))?;
        Ok(raw.trim_end_matches(['\n', '\r']).to_string())
    }
}

/* ------------------------------- store ---------------------------------- */

/// Create a directory (and parents) with 0700 permissions.
fn ensure_private_dir(path: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    match std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
    {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e),
    }
}

/// Write raw bytes to a path with 0600 permissions (atomic tmp+rename).
fn write_private(dst: &Path, bytes: &[u8]) -> Result<(), GitCredError> {
    if let Some(parent) = dst.parent() {
        ensure_private_dir(parent)?;
    }
    let mut name = dst.file_name().unwrap_or_default().to_os_string();
    name.push(".gitcred-tmp");
    let tmp = dst.with_file_name(name);
    std::fs::write(&tmp, bytes).map_err(|e| GitCredError::Io(format!("write secret: {e}")))?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, dst)?;
    Ok(())
}

/// Holds an exclusive flock on `<base>/.lock` for the guard's lifetime.
/// Every mutation takes this (handlers run store ops on spawn_blocking).
struct LockGuard {
    _file: std::fs::File,
}

fn lock(base: &Path) -> Result<LockGuard, GitCredError> {
    use std::os::fd::AsRawFd;
    ensure_private_dir(base)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(base.join(".lock"))
        .map_err(|e| GitCredError::Io(format!("open credential lock: {e}")))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) };
    if rc != 0 {
        return Err(GitCredError::Io(
            "failed to lock the credential store".into(),
        ));
    }
    Ok(LockGuard { _file: file })
}

fn cred_dir(base: &Path, name: &str) -> PathBuf {
    base.join(name)
}

fn read_meta(base: &Path, name: &str) -> Result<Meta, GitCredError> {
    let path = cred_dir(base, name).join("meta.json");
    let bytes = std::fs::read(&path)
        .map_err(|_| GitCredError::NotFound(format!("no git credential named \"{name}\"")))?;
    serde_json::from_slice(&bytes)
        .map_err(|e| GitCredError::Io(format!("parse {}: {e}", path.display())))
}

/// All credentials, sorted by name; unreadable entries are skipped with a
/// warning (they must never break the settings page).
pub fn list(base: &Path) -> Vec<Meta> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(base) else {
        return out;
    };
    for item in entries.flatten() {
        if !item.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let meta_file = item.path().join("meta.json");
        let Ok(bytes) = std::fs::read(&meta_file) else {
            continue;
        };
        match serde_json::from_slice::<Meta>(&bytes) {
            Ok(meta) => out.push(meta),
            Err(e) => {
                tracing::warn!(path = %meta_file.display(), "skipping unreadable credential meta: {e}")
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Resolve a credential for a git invocation (gitrepo.rs).
pub fn load(base: &Path, name: &str) -> Result<Credential, GitCredError> {
    validate_name(name)
        .map_err(|_| GitCredError::InvalidInput(format!("invalid credential name \"{name}\"")))?;
    let meta = read_meta(base, name)?;
    let secret_path = cred_dir(base, name).join("secret");
    if !secret_path.is_file() {
        return Err(GitCredError::Io(format!(
            "git credential \"{name}\" has no secret file — recreate it"
        )));
    }
    Ok(Credential {
        kind: meta.kind,
        username: meta.username,
        secret_path,
    })
}

fn save(base: &Path, meta: Meta, secret: &str) -> Result<(), GitCredError> {
    let _guard = lock(base)?;
    // Replacing keeps the original creation time.
    let created_at = read_meta(base, &meta.name)
        .map(|m| m.created_at)
        .unwrap_or(meta.created_at);
    let meta = Meta { created_at, ..meta };
    // ssh needs the key file to end with a newline; pasted keys often don't.
    let mut bytes = secret.as_bytes().to_vec();
    if meta.kind == CredKind::SshKey && !bytes.ends_with(b"\n") {
        bytes.push(b'\n');
    }
    let dir = cred_dir(base, &meta.name);
    write_private(&dir.join("secret"), &bytes)?;
    write_private(
        &dir.join("meta.json"),
        &serde_json::to_vec_pretty(&meta).map_err(|e| GitCredError::Io(e.to_string()))?,
    )?;
    Ok(())
}

fn delete(base: &Path, name: &str) -> Result<(), GitCredError> {
    let _guard = lock(base)?;
    let dir = cred_dir(base, name);
    if !dir.join("meta.json").is_file() {
        return Err(GitCredError::NotFound(format!(
            "no git credential named \"{name}\""
        )));
    }
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// The static GIT_ASKPASS helper for https credentials: answers git's
/// username prompt with $ACIDDOG_GIT_USERNAME and everything else (the
/// password prompt) with $ACIDDOG_GIT_PASSWORD. Written once, 0700.
pub fn ensure_askpass(base: &Path) -> Result<PathBuf, GitCredError> {
    const SCRIPT: &str = "#!/bin/sh\ncase \"$1\" in\n  [Uu]sername*) printf '%s\\n' \"$ACIDDOG_GIT_USERNAME\" ;;\n  *)            printf '%s\\n' \"$ACIDDOG_GIT_PASSWORD\" ;;\nesac\n";
    let path = base.join("askpass.sh");
    if std::fs::read_to_string(&path).is_ok_and(|s| s == SCRIPT) {
        return Ok(path);
    }
    write_private(&path, SCRIPT.as_bytes())?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700))?;
    Ok(path)
}

fn now_unix() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/* ------------------------------ handlers -------------------------------- */

fn list_json(base: &Path) -> Value {
    json!({ "credentials": list(base) })
}

pub async fn list_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let base = state.cfg.gitcred_dir.clone();
    let out = tokio::task::spawn_blocking(move || list_json(&base))
        .await
        .map_err(|e| ApiError::internal(format!("list credentials: {e}")))?;
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct SaveReq {
    name: String,
    kind: CredKind,
    #[serde(default)]
    username: Option<String>,
    #[serde(default)]
    label: Option<String>,
    /// The secret: PEM private key / password / token. Body-only — never argv.
    secret: String,
}

pub async fn save_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<SaveReq>,
) -> Result<Json<Value>, ApiError> {
    validate_name(&req.name)
        .map_err(|_| ApiError::bad_request("credential name must be kebab-case, max 64 chars"))?;
    if req.secret.is_empty() || req.secret.len() > MAX_SECRET_LEN || req.secret.contains('\0') {
        return Err(ApiError::bad_request(format!(
            "secret must be non-empty, at most {MAX_SECRET_LEN} bytes, and contain no NUL bytes"
        )));
    }
    let username = req
        .username
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty());
    match (req.kind, &username) {
        (CredKind::UserPass, None) => {
            return Err(ApiError::bad_request(
                "user_pass credentials need a username",
            ));
        }
        (CredKind::UserPass, Some(u)) => {
            let ok = u.len() <= MAX_USERNAME_LEN
                && !u.starts_with('-')
                && u.chars()
                    .all(|c| c.is_ascii_graphic() && c != ':' || c == ' ');
            if !ok {
                return Err(ApiError::bad_request(
                    "username must be printable, contain no ':' and not start with '-'",
                ));
            }
        }
        // Only user_pass carries a username; token kind implies x-access-token.
        (_, Some(_)) => {
            return Err(ApiError::bad_request(
                "username is only valid for user_pass credentials",
            ));
        }
        _ => {}
    }
    let label = req
        .label
        .map(|l| l.trim().chars().take(MAX_LABEL_LEN).collect::<String>())
        .filter(|l| !l.is_empty());
    let meta = Meta {
        version: 1,
        name: req.name,
        kind: req.kind,
        username,
        label,
        created_at: now_unix(),
    };
    let base = state.cfg.gitcred_dir.clone();
    let out = tokio::task::spawn_blocking(move || {
        save(&base, meta, &req.secret)?;
        Ok::<_, GitCredError>(list_json(&base))
    })
    .await
    .map_err(|e| ApiError::internal(format!("save credential: {e}")))??;
    Ok(Json(out))
}

#[derive(Deserialize)]
pub struct DeleteReq {
    name: String,
}

pub async fn delete_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<DeleteReq>,
) -> Result<Json<Value>, ApiError> {
    validate_name(&req.name).map_err(|_| ApiError::bad_request("invalid credential name"))?;
    let base = state.cfg.gitcred_dir.clone();
    let out = tokio::task::spawn_blocking(move || {
        delete(&base, &req.name)?;
        Ok::<_, GitCredError>(list_json(&base))
    })
    .await
    .map_err(|e| ApiError::internal(format!("delete credential: {e}")))??;
    Ok(Json(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta(name: &str, kind: CredKind, username: Option<&str>) -> Meta {
        Meta {
            version: 1,
            name: name.into(),
            kind,
            username: username.map(String::from),
            label: None,
            created_at: 1234,
        }
    }

    #[test]
    fn save_list_load_delete_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("store");
        save(
            &base,
            meta("gh-work", CredKind::GithubToken, None),
            "tok-123\n",
        )
        .unwrap();
        save(&base, meta("ssh-main", CredKind::SshKey, None), "PEMDATA").unwrap();

        let listed = list(&base);
        assert_eq!(
            listed.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
            vec!["gh-work", "ssh-main"]
        );
        // The list JSON never contains secret material.
        let as_json = serde_json::to_string(&list_json(&base)).unwrap();
        assert!(!as_json.contains("tok-123"));
        assert!(!as_json.contains("PEMDATA"));

        let cred = load(&base, "gh-work").unwrap();
        assert_eq!(cred.kind, CredKind::GithubToken);
        assert_eq!(cred.secret().unwrap(), "tok-123");
        // ssh keys get a trailing newline appended for OpenSSH.
        assert_eq!(
            std::fs::read_to_string(load(&base, "ssh-main").unwrap().secret_path).unwrap(),
            "PEMDATA\n"
        );

        delete(&base, "gh-work").unwrap();
        assert!(load(&base, "gh-work").is_err());
        assert!(matches!(
            delete(&base, "gh-work"),
            Err(GitCredError::NotFound(_))
        ));
    }

    #[test]
    fn store_files_are_private() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("store");
        save(&base, meta("t", CredKind::GithubToken, None), "s").unwrap();
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&base), 0o700);
        assert_eq!(mode(&base.join("t")), 0o700);
        assert_eq!(mode(&base.join("t/secret")), 0o600);
        assert_eq!(mode(&base.join("t/meta.json")), 0o600);
        let askpass = ensure_askpass(&base).unwrap();
        assert_eq!(mode(&askpass), 0o700);
        // Idempotent.
        assert_eq!(ensure_askpass(&base).unwrap(), askpass);
    }

    #[test]
    fn replace_keeps_created_at() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("store");
        save(&base, meta("t", CredKind::GithubToken, None), "one").unwrap();
        let first = read_meta(&base, "t").unwrap().created_at;
        let mut newer = meta("t", CredKind::GithubToken, None);
        newer.created_at = 9999;
        save(&base, newer, "two").unwrap();
        assert_eq!(read_meta(&base, "t").unwrap().created_at, first);
        assert_eq!(load(&base, "t").unwrap().secret().unwrap(), "two");
    }
}
