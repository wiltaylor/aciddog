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

use aciddog_common::gitconfig;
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

/* -------------------------- generated ssh config ------------------------- */

/// One `Host` block of a generated per-workspace ssh config.
///
/// `alias` is `None` for the ordinary case — the block is keyed on the real
/// host name and the repo's URL is left alone. It is `Some(..)` only when a
/// second repo on the *same* `(user, host, port)` wants a *different* key:
/// that block is keyed on the alias, carries `HostName <host>`, and the
/// caller rewrites that repo's URL onto the alias with `url.<…>.insteadOf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHost {
    pub alias: Option<String>,
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    pub key: PathBuf,
}

impl SshHost {
    /// The name the `Host` block is keyed on — the alias when there is one.
    fn block_name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.host)
    }
}

/// An `ssh_config` value we are about to quote must not be able to end the
/// quoted string or the line.
fn ssh_value_ok(s: &str) -> bool {
    !s.is_empty() && !s.contains('"') && !s.chars().any(|c| c.is_control())
}

/// The generated per-workspace ssh config: one `Host` block per repo host,
/// each naming its *own* `IdentityFile`. `GIT_SSH_COMMAND` is process-global
/// and cannot be scoped per URL, so this file is how a workspace whose repos
/// sit on different ssh keys gets all of them — `ssh -F <this file>` resolves
/// the right key per host instead of forcing the first key onto everything.
///
/// Written to `<base>/ssh/<workspace_id>.config` (0600, the dir 0700) with
/// the same atomic tmp+rename as the secrets it points at. It holds **key
/// paths only, never key material** — the 0600 mode is uniformity, not a
/// secret. Regenerated on every env build, so "the file matches the env that
/// points at it" holds by construction: nothing else ever reads it.
///
/// The trailing `Host *` + the two `Include`s is load-bearing in both its
/// position and its nesting. `-F` otherwise discards **both** the human's
/// `~/.ssh/config` (ProxyJump, custom ports, unrelated hosts) and the
/// system-wide `/etc/ssh/ssh_config` (site policy — on this distro that is
/// where crypto-policies and GSSAPI settings come from), so both are
/// included back, in ssh's own precedence order: user first, system second.
/// The block must come **last** because ssh keeps the first value it obtains
/// for a keyword, so our blocks win; and it must sit **inside a `Host *`
/// block**, because a bare `Include` after a `Host` block is scoped to that
/// block and skipped for every other host. A missing include target is not
/// an error.
///
/// Accepted wart: `IdentityFile` is a list keyword, so an *included* block
/// matching one of our hosts appends its key *after* ours — ours is offered
/// first and theirs is only a fallback, and OpenSSH cannot reset the list.
/// That is why the includes cannot be assumed inert: on a system config
/// using `Match final` (the Red Hat family ships one) ssh re-parses the
/// whole file with `HostName` resolved, so a block named after a real host
/// can match a connection that began at an alias. `gitrepo::ssh_blocks`
/// keeps our own blocks out of that reach by aliasing *every* repo on a
/// contested hostname; only the user's and the system's own blocks can
/// still append.
pub fn ensure_workspace_ssh_config(
    base: &Path,
    workspace_id: &str,
    hosts: &[SshHost],
) -> Result<PathBuf, GitCredError> {
    if workspace_id.is_empty()
        || !workspace_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    {
        return Err(GitCredError::InvalidInput(format!(
            "workspace id \"{workspace_id}\" cannot name an ssh config file"
        )));
    }
    let mut out = format!(
        "# generated by aciddog-web for workspace {workspace_id} — do not edit, regenerated on every session spawn\n"
    );
    for h in hosts {
        let key = h.key.display().to_string();
        for value in [h.block_name(), &h.host, &key] {
            if !ssh_value_ok(value) {
                return Err(GitCredError::InvalidInput(
                    "ssh config value contains a quote or control character".into(),
                ));
            }
        }
        out.push_str(&format!("\nHost {}\n", h.block_name()));
        out.push_str(&format!("  HostName {}\n", h.host));
        if let Some(user) = &h.user {
            if !ssh_value_ok(user) {
                return Err(GitCredError::InvalidInput(
                    "ssh config value contains a quote or control character".into(),
                ));
            }
            out.push_str(&format!("  User {user}\n"));
        }
        if let Some(port) = h.port {
            out.push_str(&format!("  Port {port}\n"));
        }
        // The same four options gitrepo::cred_env uses for the bridge's own
        // git children — only correctly scoped now.
        out.push_str(&format!("  IdentityFile \"{key}\"\n"));
        out.push_str("  IdentitiesOnly yes\n");
        out.push_str("  BatchMode yes\n");
        out.push_str("  StrictHostKeyChecking accept-new\n");
    }
    out.push_str("\nHost *\n  Include ~/.ssh/config\n  Include /etc/ssh/ssh_config\n");
    let path = base.join("ssh").join(format!("{workspace_id}.config"));
    write_private(&path, out.as_bytes())?;
    Ok(path)
}

/// Per-URL, command-scope git credential config as child-process env: for
/// each `(url, credential name)` pair a `credential.<url>.helper` entry (an
/// empty value first, so an ambient helper can't shadow the assigned one for
/// that URL) whose inline helper echoes a username/password read from indexed
/// env vars — the secret itself never enters the config value, argv or a log
/// line. `var_prefix` names those vars (`<prefix>_USER_{i}` /
/// `<prefix>_PASS_{i}`); every consumer needs its own, because the
/// `GIT_CONFIG_COUNT` indices are a single global slot per process and two
/// independently-built sets must never be merged into one child.
///
/// Only https URLs take part (ssh authenticates through `GIT_SSH_COMMAND`,
/// which is not per-URL, and local paths need nothing). Unusable credentials
/// are skipped with a warning rather than failing the caller, and an empty
/// result carries no stray `GIT_CONFIG_COUNT`.
///
/// `extra` is plain git config (key, value) appended after the helpers —
/// the ssh `url.<alias>.insteadOf` rewrites ride here. They have to share
/// *this* set rather than build their own: `GIT_CONFIG_COUNT` is a single
/// global slot per process, so a second set would clobber the first.
pub fn git_config_env(
    base: &Path,
    pairs: &[(String, String)],
    var_prefix: &str,
    extra: &[(String, String)],
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut configs: Vec<(String, String)> = Vec::new();
    for (i, (url, cred_name)) in pairs.iter().enumerate() {
        if !url.starts_with("https://") {
            continue; // local-path and ssh remotes need no per-URL helper
        }
        let cred = match load(base, cred_name) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(url = %url, credential = %cred_name, "git credential unusable: {e:?}");
                continue;
            }
        };
        let username = match cred.kind {
            CredKind::GithubToken => "x-access-token".to_string(),
            CredKind::UserPass => cred.username.clone().unwrap_or_default(),
            CredKind::SshKey => {
                tracing::warn!(url = %url, credential = %cred_name, "ssh keys don't apply to https remotes; skipping");
                continue;
            }
        };
        let secret = match cred.secret() {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(credential = %cred_name, "git credential secret unreadable: {e:?}");
                continue;
            }
        };
        let user_var = format!("{var_prefix}_USER_{i}");
        let pass_var = format!("{var_prefix}_PASS_{i}");
        env.push((user_var.clone(), username));
        env.push((pass_var.clone(), secret));
        let key = format!("credential.{url}.helper");
        configs.push((key.clone(), String::new())); // reset helpers for this URL
        configs.push((
            key,
            format!("!f() {{ echo \"username=${{{user_var}}}\"; echo \"password=${{{pass_var}}}\"; }}; f"),
        ));
    }
    configs.extend(extra.iter().cloned());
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

/* --------------------------- injection guard ----------------------------- */

/// Every `GIT_CONFIG_*` variable a child would actually read: the bridge's own
/// environment (children inherit it) overlaid with what `cmd` sets or removes.
///
/// The overlay is the whole point. [`git_config_env`] is atomic and provably
/// well-formed on its own, so validating the vector it returns proves nothing —
/// the set git parses only exists as (inherited ∪ applied), and it was an
/// inherited *fragment* that took git away from the session in t-51e53d5a3f64.
pub fn effective_git_config(
    cmd: &tokio::process::Command,
) -> std::collections::BTreeMap<String, String> {
    let mut effective = gitconfig::protocol_vars(std::env::vars());
    for (key, value) in cmd.as_std().get_envs() {
        let Some(key) = key.to_str() else { continue };
        if !gitconfig::is_protocol_var(key) {
            continue;
        }
        match value {
            Some(value) => {
                effective.insert(key.to_string(), value.to_string_lossy().into_owned());
            }
            None => {
                effective.remove(key);
            }
        }
    }
    effective
}

/* ------------------------- the bridge's sealed command -------------------- */

/// A command builder the git-config guard can read and rewrite — the bridge's
/// own name for [`gitconfig::CommandEnv`], and a **local** trait, which is the
/// whole reason it exists.
///
/// `CommandEnv` is foreign (aciddog-common) and so are both builders that have
/// to satisfy it here (`tokio::process::Command`, `portable_pty::CommandBuilder`),
/// so the orphan rule forbids implementing the one for the other directly. The
/// same constraint hit aciddog-run in #38, which answered it with a newtype per
/// builder. Two builders is where that answer stops paying: a local trait plus
/// **one** generic adapter (`Adapt`, below) covers both, and — unlike a newtype
/// — it leaves every caller naming the builder it actually holds, so
/// `workspace_spawn::Child<tokio::process::Command>` stays the type five
/// modules already spell.
///
/// It is the same three operations `CommandEnv` asks for, in the same order and
/// with the same contracts; `workspace_spawn::ChildCommand` takes it as a
/// supertrait and adds only a working directory (#40).
pub trait GuardEnv {
    /// Every protocol variable the child would **actually read** — see
    /// [`gitconfig::CommandEnv::effective_git_config`]. The two builders answer
    /// this in completely different ways, which is why it is a trait method and
    /// not something the guard derives from `set_env` calls.
    fn effective_git_config(&self) -> std::collections::BTreeMap<String, String>;
    /// `env(key, value)` in the builder's own vocabulary.
    fn set_env(&mut self, key: &str, value: &str);
    /// `env_remove(key)` in the builder's own vocabulary.
    fn remove_env(&mut self, key: &str);
}

impl GuardEnv for tokio::process::Command {
    fn effective_git_config(&self) -> std::collections::BTreeMap<String, String> {
        effective_git_config(self)
    }

    fn set_env(&mut self, key: &str, value: &str) {
        self.env(key, value);
    }

    fn remove_env(&mut self, key: &str) {
        self.env_remove(key);
    }
}

/// The PTY builder. `CommandBuilder` seeds itself from `environ` and
/// `as_command` clears and re-applies the lot, so `iter_full_env_as_str` *is*
/// the effective child env and no overlay onto `std::env::vars` is needed —
/// unlike a tokio `Command`, which carries only its deltas.
impl GuardEnv for portable_pty::CommandBuilder {
    fn effective_git_config(&self) -> std::collections::BTreeMap<String, String> {
        gitconfig::protocol_vars(self.iter_full_env_as_str())
    }

    fn set_env(&mut self, key: &str, value: &str) {
        self.env(key, value);
    }

    fn remove_env(&mut self, key: &str) {
        self.env_remove(key);
    }
}

/// The orphan-rule bridge, and the entire cost of it: a local type the foreign
/// [`gitconfig::CommandEnv`] *can* be implemented for, generic over the local
/// [`GuardEnv`] so that one impl serves every builder the bridge spawns.
///
/// Private, and never handed out: it exists between [`seal`] and
/// [`Sealed::spawn_with`] and nowhere else.
struct Adapt<C>(C);

impl<C: GuardEnv> gitconfig::CommandEnv for Adapt<C> {
    fn effective_git_config(&self) -> std::collections::BTreeMap<String, String> {
        self.0.effective_git_config()
    }

    fn set_env(&mut self, key: &str, value: &str) {
        self.0.set_env(key, value);
    }

    fn remove_env(&mut self, key: &str) {
        self.0.remove_env(key);
    }
}

/// A guarded command, which is therefore a command nothing further can be
/// applied to: no `env`, no `&mut`, and the only way back to a builder is
/// [`Sealed::spawn_with`] at the spawn call.
///
/// A wrapper over `gitconfig::Sealed<Adapt<C>>` rather than that type itself
/// for two reasons, both about the bridge rather than the rule. The adapter is
/// an orphan-rule artefact and no caller should have to name it. And every
/// existing reader of a built command — `as_std()`, the suites' `env_of`,
/// [`effective_git_config`] — asks for a `&C`, which is exactly what the seal
/// permits, so [`Deref`](std::ops::Deref) hands one out. There is deliberately
/// **no** `DerefMut`: read-only access is the seal's whole guarantee, and the
/// `&mut` an `env` call needs is the thing that must not exist.
#[must_use = "a sealed command that is never spawned is a child that never ran"]
pub struct Sealed<C: GuardEnv>(gitconfig::Sealed<Adapt<C>>);

impl<C: GuardEnv> Sealed<C> {
    /// Hand the guarded builder to the spawn call. Consuming, and the only way
    /// back to a bare builder — the closure is written at the spawn site and
    /// the command dies with it, so nothing guarded-but-still-mutable is left
    /// lying around for a later `env` call to find.
    pub fn spawn_with<R>(self, spawn: impl FnOnce(C) -> R) -> R {
        self.0.spawn_with(|adapted| spawn(adapted.0))
    }
}

impl<C: GuardEnv> std::ops::Deref for Sealed<C> {
    type Target = C;

    fn deref(&self) -> &C {
        &self.0.command().0
    }
}

/// Guard `cmd`'s effective `GIT_CONFIG_*` set and seal it: the last hop before
/// a spawn, and the bridge's binding of `aciddog_common::gitconfig`'s rule to
/// its own two builders.
///
/// Call it after every `env` pair is on the builder — including a definition's
/// own `env`, which can set these variables too. That ordering is no longer a
/// comment: the guard *consumes* the command, so a pair applied afterwards is a
/// compile error (#20, #40).
///
/// `child` names the target in the log lines (`"cron job (workspace ws-1)"`).
/// There is no `applied` parameter: naming the pairs a site injected is the
/// *injection*'s business, so the sites that inject a set call
/// `gitconfig::log_injection` where they apply it, and the guard — whose
/// subject is the effective set and never the applied vector — no longer drags
/// a log-only argument through every signature between the two (#40).
pub fn seal<C: GuardEnv>(cmd: C, child: &str) -> Sealed<C> {
    Sealed(gitconfig::seal(Adapt(cmd), child, &[]))
}

/// Last hop before a script/agent child spawns: log what is being injected and
/// repair the effective `GIT_CONFIG_*` set if it is one git would refuse. Call
/// it *after* every `env` pair is on the command — including a definition's own
/// `env`, which can set these variables too.
///
/// `child` names the target in the log line (`"cron job (workspace ws-1)"`).
/// `applied` is the pair vector this site injected, for the debug line only.
///
/// **Superseded by [`seal`] and unused since #40**, which moved every bridge
/// spawner onto the sealed command; kept only because deleting the un-sealed
/// entry points is #41, the contract half of the expand-contract, and a
/// migration that also deleted them would be both halves at once.
#[allow(dead_code)]
pub fn guard_command_env(
    cmd: &mut tokio::process::Command,
    child: &str,
    applied: &[(String, String)],
) {
    gitconfig::log_injection(child, applied);
    let Some(repair) = gitconfig::inspect(&effective_git_config(cmd)) else {
        return;
    };
    repair.log(child);
    for (k, v) in &repair.set {
        cmd.env(k, v);
    }
    for k in &repair.remove {
        cmd.env_remove(k);
    }
}

/// [`guard_command_env`] for the PTY spawner. `CommandBuilder` seeds itself
/// from `environ` and `as_command` clears and re-applies the lot, so
/// `iter_full_env_as_str` *is* the effective child env — no overlay needed.
///
/// aciddog-run's harness spawner carries its own copy of these few lines: it is
/// on a different `portable-pty` major, so the `CommandBuilder` is a different
/// type. The rule they share lives in `aciddog_common::gitconfig`.
///
/// **Superseded by [`seal`] and unused since #40** — see [`guard_command_env`];
/// deleting it is #41.
#[allow(dead_code)]
pub fn guard_pty_env(
    cmd: &mut portable_pty::CommandBuilder,
    child: &str,
    applied: &[(String, String)],
) {
    gitconfig::log_injection(child, applied);
    let effective = gitconfig::protocol_vars(cmd.iter_full_env_as_str());
    let Some(repair) = gitconfig::inspect(&effective) else {
        return;
    };
    repair.log(child);
    for (k, v) in &repair.set {
        cmd.env(k, v);
    }
    for k in &repair.remove {
        cmd.env_remove(k);
    }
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

    /// [`GuardEnv`]'s contract is the **effective** set — what the child will
    /// actually read, inherited entries included — and honouring it for both of
    /// the bridge's builders is the whole of the bridge's share of the guard.
    /// Reporting only what a caller applied would prove nothing: that vector is
    /// atomic by construction, and it was an *inherited* fragment that took git
    /// away from a session entirely (t-51e53d5a3f64).
    ///
    /// The two answer it in genuinely different ways — a tokio `Command`
    /// carries only its deltas and has to be overlaid on `std::env::vars`,
    /// while a `CommandBuilder` seeds itself from `environ` and already *is*
    /// the child's environment — so both are asserted, and the assertions are
    /// the invariants rather than any particular count: what this process
    /// inherited is the test runner's business, not this suite's.
    #[test]
    fn both_builders_report_what_their_child_would_read() {
        let ambient = gitconfig::protocol_vars(std::env::vars());

        let mut host = tokio::process::Command::new("/bin/true");
        assert_eq!(
            GuardEnv::effective_git_config(&host),
            ambient,
            "a builder with no deltas hands on exactly what it inherited"
        );
        host.set_env(gitconfig::COUNT, "7");
        assert_eq!(
            GuardEnv::effective_git_config(&host)
                .get(gitconfig::COUNT)
                .map(String::as_str),
            Some("7"),
            "an applied pair overrides the inherited one"
        );
        host.remove_env(gitconfig::COUNT);
        assert!(
            !GuardEnv::effective_git_config(&host).contains_key(gitconfig::COUNT),
            "a removal has to take the inherited entry with it, not only the applied one"
        );

        let mut pane = portable_pty::CommandBuilder::new("/bin/true");
        assert_eq!(
            GuardEnv::effective_git_config(&pane),
            ambient,
            "the PTY builder carries the whole environment, not a delta"
        );
        pane.set_env(gitconfig::COUNT, "7");
        assert_eq!(
            GuardEnv::effective_git_config(&pane)
                .get(gitconfig::COUNT)
                .map(String::as_str),
            Some("7")
        );
        pane.remove_env(gitconfig::COUNT);
        assert!(!GuardEnv::effective_git_config(&pane).contains_key(gitconfig::COUNT));
    }

    /// The repair has to be on the command the **spawn call** receives, not
    /// only in a `Repair` value or on some copy the seal kept — and it has to
    /// be visible through the read-only view every suite in this crate takes of
    /// a built command (`Deref`, which is what `as_std()` and the `env_of`
    /// helpers go through). Both views, because the adapter that carries the
    /// builder from one to the other is this crate's own (#40).
    #[test]
    fn sealing_repairs_the_command_the_spawn_call_receives() {
        let mut cmd = tokio::process::Command::new("/bin/true");
        // A count with no pairs behind it: the shape git refuses outright.
        cmd.env(gitconfig::COUNT, "20");
        let sealed = seal(cmd, "test child");

        let read = effective_git_config(&sealed);
        assert_ne!(
            read.get(gitconfig::COUNT).map(String::as_str),
            Some("20"),
            "the declared count survived: {read:?}"
        );
        assert_eq!(gitconfig::inspect(&read), None, "{read:?}");

        let spawned = sealed.spawn_with(|cmd| effective_git_config(&cmd));
        assert_eq!(
            gitconfig::inspect(&spawned),
            None,
            "the builder handed to the spawn call still needs repairing: {spawned:?}"
        );
    }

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

    fn ssh_host(alias: Option<&str>, user: Option<&str>, host: &str, port: Option<u16>) -> SshHost {
        SshHost {
            alias: alias.map(String::from),
            user: user.map(String::from),
            host: host.into(),
            port,
            key: PathBuf::from(format!("/keys/{host}")),
        }
    }

    #[test]
    fn workspace_ssh_config_gives_every_host_its_own_key() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("store");
        let path = ensure_workspace_ssh_config(
            &base,
            "ws1",
            &[
                ssh_host(None, Some("git"), "github.com", None),
                ssh_host(None, None, "gitlab.internal", Some(2222)),
            ],
        )
        .unwrap();
        assert_eq!(path, base.join("ssh/ws1.config"));
        let text = std::fs::read_to_string(&path).unwrap();

        // One block per host, each naming its own key — the whole point.
        assert!(text.contains("\nHost github.com\n  HostName github.com\n  User git\n  IdentityFile \"/keys/github.com\"\n"));
        assert!(text.contains(
            "\nHost gitlab.internal\n  HostName gitlab.internal\n  Port 2222\n  IdentityFile \"/keys/gitlab.internal\"\n"
        ));
        // User/Port appear only when the URL carried them.
        assert!(!text.contains("Host github.com\n  HostName github.com\n  User git\n  Port"));
        assert!(!text.contains("Host gitlab.internal\n  HostName gitlab.internal\n  User"));
        // The four options gitrepo::cred_env uses, now scoped per host.
        assert_eq!(text.matches("  IdentitiesOnly yes\n").count(), 2);
        assert_eq!(text.matches("  BatchMode yes\n").count(), 2);
        assert_eq!(
            text.matches("  StrictHostKeyChecking accept-new\n").count(),
            2
        );

        // The fallback must be LAST (ssh keeps the first value it obtains for
        // a keyword, so our blocks win) and INSIDE a `Host *` block (a bare
        // Include is scoped to the preceding Host and skipped for the rest).
        // Both halves of ssh's normal config come back — `-F` discards the
        // system-wide file as well as the user's — in ssh's own precedence
        // order, user before system.
        assert!(
            text.ends_with("\nHost *\n  Include ~/.ssh/config\n  Include /etc/ssh/ssh_config\n")
        );

        // Paths only — the file is not a place a key can leak into.
        assert!(!text.contains("PRIVATE KEY"));
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&base.join("ssh")), 0o700);
        assert_eq!(mode(&path), 0o600);
    }

    #[test]
    fn workspace_ssh_config_aliases_and_rewrites_cleanly() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("store");
        let mut second = ssh_host(
            Some("aciddog-ws1-internal"),
            Some("git"),
            "github.com",
            None,
        );
        second.key = PathBuf::from("/keys/other");
        let path = ensure_workspace_ssh_config(
            &base,
            "ws1",
            &[ssh_host(None, Some("git"), "github.com", None), second],
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        // The alias block is keyed on the alias but points at the real host.
        assert!(text.contains(
            "\nHost aciddog-ws1-internal\n  HostName github.com\n  User git\n  IdentityFile \"/keys/other\"\n"
        ));
        assert!(text.contains("\nHost github.com\n"));

        // A regenerated file replaces the old one wholesale, never appends.
        let again = ensure_workspace_ssh_config(
            &base,
            "ws1",
            &[ssh_host(None, None, "only.example", None)],
        )
        .unwrap();
        assert_eq!(again, path);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("Host only.example"));
        assert!(!text.contains("github.com"));
        assert_eq!(text.matches("Host *").count(), 1);

        // Nothing that could break out of the quoting or the line gets in,
        // and a workspace id must not be able to name a file elsewhere.
        let mut bad = ssh_host(None, None, "h", None);
        bad.key = PathBuf::from("/keys/\"evil");
        assert!(matches!(
            ensure_workspace_ssh_config(&base, "ws1", &[bad]),
            Err(GitCredError::InvalidInput(_))
        ));
        assert!(matches!(
            ensure_workspace_ssh_config(&base, "../escape", &[]),
            Err(GitCredError::InvalidInput(_))
        ));
    }

    /// The assertion that actually proves the fix: ask the real `ssh` what
    /// it resolves per host under `-F <generated file>`. `ssh -G` is offline
    /// and instant (it only parses config), so this costs nothing — but it
    /// is skipped where `ssh` isn't installed rather than failing there.
    /// Only a *missing binary* skips: an `ssh` that ran and rejected our
    /// config fails the test, since a malformed generated file is exactly
    /// when this assertion has something to say.
    #[test]
    fn ssh_resolves_a_different_key_per_host_from_the_generated_config() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("store");
        // A hermetic HOME, so the `Include ~/.ssh/config` fallback is ours to
        // assert rather than whoever runs the suite.
        let home = temp.path().join("home");
        std::fs::create_dir_all(home.join(".ssh")).unwrap();
        std::fs::write(
            home.join(".ssh/config"),
            "Host uncovered.example\n  Port 4242\n",
        )
        .unwrap();

        // The shape `gitrepo::ssh_blocks` actually emits: an uncontested host
        // keeps its literal name, and a contested one has EVERY repo aliased
        // — nothing is named `github.com`. The second alias carries a
        // non-default Port, so this also guards the regression where a block
        // sharing a `Host` name leaked its Port onto the other repo.
        let mut first = ssh_host(Some("aciddog-ws1-first"), Some("git"), "github.com", None);
        first.key = PathBuf::from("/keys/first");
        let mut second = ssh_host(
            Some("aciddog-ws1-second"),
            Some("git"),
            "github.com",
            Some(2222),
        );
        second.key = PathBuf::from("/keys/second");
        let path = ensure_workspace_ssh_config(
            &base,
            "ws1",
            &[
                first,
                ssh_host(None, Some("git"), "gitlab.internal", None),
                second,
            ],
        )
        .unwrap();

        let resolve = |host: &str| -> Option<Vec<String>> {
            let out = match std::process::Command::new("ssh")
                .arg("-F")
                .arg(&path)
                .args(["-G", host])
                .env("HOME", &home)
                .stdin(std::process::Stdio::null())
                .output()
            {
                Ok(out) => out,
                // The only skip: no `ssh` to ask. Anything else is a real
                // failure and must not be swallowed.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return None,
                Err(e) => panic!("running ssh: {e}"),
            };
            assert!(
                out.status.success(),
                "ssh rejected the generated config ({}): {}",
                out.status,
                String::from_utf8_lossy(&out.stderr)
            );
            Some(
                String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .map(str::to_string)
                    .collect(),
            )
        };
        let Some(gitlab) = resolve("gitlab.internal") else {
            return; // no ssh on PATH — §9 covers this manually
        };
        let first = |lines: &[String], key: &str| {
            lines
                .iter()
                .find_map(|l| l.strip_prefix(&format!("{key} ")).map(str::to_string))
        };
        // `IdentityFile` is a LIST keyword, so "which key" is not enough —
        // an extra block reaching this host would APPEND rather than replace,
        // and the first entry would still look right. Count as well as read.
        let keys = |lines: &[String]| -> Vec<String> {
            lines
                .iter()
                .filter_map(|l| l.strip_prefix("identityfile ").map(str::to_string))
                .collect()
        };

        // Each host resolves its OWN key, and ONLY its own — the bug this
        // replaces resolved the first workspace key for every host.
        assert_eq!(keys(&gitlab), vec!["/keys/gitlab.internal"]);
        // Both aliases on the contested host stay isolated. This is the
        // assertion that catches a `Match final` system config re-matching a
        // block named after the real host against an alias' resolved
        // HostName: the leaked key lands SECOND, so only the count sees it.
        let first_alias = resolve("aciddog-ws1-first").unwrap();
        assert_eq!(
            first(&first_alias, "hostname").as_deref(),
            Some("github.com")
        );
        assert_eq!(keys(&first_alias), vec!["/keys/first"]);
        // ...and its port stays the default, i.e. the other alias' Port 2222
        // did not bleed across.
        assert_eq!(first(&first_alias, "port").as_deref(), Some("22"));
        let second_alias = resolve("aciddog-ws1-second").unwrap();
        assert_eq!(
            first(&second_alias, "hostname").as_deref(),
            Some("github.com")
        );
        assert_eq!(keys(&second_alias), vec!["/keys/second"]);
        assert_eq!(first(&second_alias, "port").as_deref(), Some("2222"));

        // A host no repo names falls through to the human's own config (the
        // `Host *` + `Include` block) and is NOT forced onto a workspace key.
        // The system-wide half comes back through the second Include; it is
        // asserted as text above, since its content is the machine's.
        let other = resolve("uncovered.example").unwrap();
        assert_eq!(first(&other, "port").as_deref(), Some("4242"));
        assert!(!other.iter().any(|l| l.contains("/keys/")), "{other:?}");
    }

    #[test]
    fn git_config_env_builds_per_url_helpers_under_the_given_prefix() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("store");
        save(&base, meta("gh", CredKind::GithubToken, None), "tok-123\n").unwrap();
        save(&base, meta("up", CredKind::UserPass, Some("alice")), "pw").unwrap();
        save(&base, meta("key", CredKind::SshKey, None), "PEMDATA").unwrap();
        let env = git_config_env(
            &base,
            &[
                ("https://github.com/you/core".into(), "gh".into()),
                ("https://git.example.com/x".into(), "up".into()),
                ("/local/path".into(), "gh".into()), // not https: skipped
                ("https://gone.example".into(), "nope".into()), // dangling: skipped
                ("https://ssh.example/x".into(), "key".into()), // ssh kind: skipped
            ],
            "ACIDDOG_TEST_GIT",
            &[],
        );
        let get = |k: &str| env.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());

        // Two usable pairs -> 4 config entries (reset + helper each), and the
        // GIT_CONFIG_* indices are contiguous even though pairs were skipped.
        assert_eq!(get("GIT_CONFIG_COUNT").unwrap(), "4");
        for i in 0..4 {
            assert!(get(&format!("GIT_CONFIG_KEY_{i}")).is_some());
            assert!(get(&format!("GIT_CONFIG_VALUE_{i}")).is_some());
        }
        assert!(get("GIT_CONFIG_KEY_4").is_none());
        // The empty-value reset comes first for each URL, so an ambient
        // helper can't shadow the assigned one.
        assert_eq!(
            get("GIT_CONFIG_KEY_0").unwrap(),
            "credential.https://github.com/you/core.helper"
        );
        assert_eq!(get("GIT_CONFIG_VALUE_0").unwrap(), "");
        assert_eq!(
            get("GIT_CONFIG_KEY_1").unwrap(),
            "credential.https://github.com/you/core.helper"
        );
        assert!(get("GIT_CONFIG_VALUE_1")
            .unwrap()
            .contains("ACIDDOG_TEST_GIT_PASS_0"));
        assert_eq!(
            get("GIT_CONFIG_KEY_2").unwrap(),
            "credential.https://git.example.com/x.helper"
        );
        assert_eq!(get("GIT_CONFIG_VALUE_2").unwrap(), "");

        // Kind decides the username; the secret rides in its own var, with
        // the trailing newline of a pasted token trimmed.
        assert_eq!(get("ACIDDOG_TEST_GIT_USER_0").unwrap(), "x-access-token");
        assert_eq!(get("ACIDDOG_TEST_GIT_PASS_0").unwrap(), "tok-123");
        assert_eq!(get("ACIDDOG_TEST_GIT_USER_1").unwrap(), "alice");
        assert_eq!(get("ACIDDOG_TEST_GIT_PASS_1").unwrap(), "pw");
        // Skipped pairs contribute nothing at all.
        assert!(get("ACIDDOG_TEST_GIT_USER_2").is_none());
        assert!(get("ACIDDOG_TEST_GIT_USER_3").is_none());
        assert!(get("ACIDDOG_TEST_GIT_USER_4").is_none());

        // No secret under any key but the intended one.
        assert!(env
            .iter()
            .all(|(k, v)| k.starts_with("ACIDDOG_TEST_GIT_") || !v.contains("tok-123")));

        // Nothing usable -> empty env (no stray GIT_CONFIG_COUNT, which would
        // otherwise collide with another builder's set in the same process).
        assert!(git_config_env(&base, &[("/x".into(), "gh".into())], "P", &[]).is_empty());
        assert!(git_config_env(&base, &[], "P", &[]).is_empty());
    }

    #[test]
    fn git_config_env_appends_extras_to_the_same_indexed_set() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("store");
        save(&base, meta("gh", CredKind::GithubToken, None), "tok").unwrap();
        let extra = [(
            "url.git@alias:o/c.git.insteadOf".to_string(),
            "git@github.com:o/c.git".to_string(),
        )];
        let env = git_config_env(
            &base,
            &[("https://github.com/you/core".into(), "gh".into())],
            "P",
            &extra,
        );
        let get = |k: &str| env.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        // Extras share the helpers' set — GIT_CONFIG_COUNT is one global slot
        // per process, so a second set would clobber the first — and the
        // indices stay contiguous across both.
        assert_eq!(get("GIT_CONFIG_COUNT").unwrap(), "3");
        assert_eq!(
            get("GIT_CONFIG_KEY_2").unwrap(),
            "url.git@alias:o/c.git.insteadOf"
        );
        assert_eq!(get("GIT_CONFIG_VALUE_2").unwrap(), "git@github.com:o/c.git");
        assert!(get("GIT_CONFIG_KEY_3").is_none());
        assert_eq!(
            env.iter().filter(|(k, _)| k == "GIT_CONFIG_COUNT").count(),
            1
        );

        // Extras alone still emit a set (an ssh-only workspace with a
        // collision has rewrites but no helpers)...
        let only = git_config_env(&base, &[], "P", &extra);
        assert_eq!(get_from(&only, "GIT_CONFIG_COUNT").unwrap(), "1");
        assert_eq!(
            get_from(&only, "GIT_CONFIG_KEY_0").unwrap(),
            "url.git@alias:o/c.git.insteadOf"
        );
        // ...but both empty is still an empty vec.
        assert!(git_config_env(&base, &[], "P", &[]).is_empty());
    }

    fn get_from(env: &[(String, String)], key: &str) -> Option<String> {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    /// The builder and the guard are two statements of one invariant, written
    /// in different places, so they can drift. Every shape this builder emits
    /// must be a shape the guard passes through untouched — a builder change
    /// that starts tripping the guard would silently cost sessions their
    /// credentials instead of failing here (t-51e53d5a3f64).
    #[test]
    fn every_shape_the_builder_emits_satisfies_the_guard() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("store");
        save(&base, meta("gh", CredKind::GithubToken, None), "tok").unwrap();
        save(&base, meta("up", CredKind::UserPass, Some("alice")), "pw").unwrap();
        save(&base, meta("key", CredKind::SshKey, None), "PEMDATA").unwrap();
        let rewrite = [(
            "url.git@aciddog-ws1-a:o/c.git.insteadOf".to_string(),
            "git@github.com:o/c.git".to_string(),
        )];
        let guard_passes = |what: &str, pairs: &[(String, String)], extra: &[(String, String)]| {
            let env = git_config_env(&base, pairs, "ACIDDOG_TEST_GIT", extra);
            let emitted = gitconfig::protocol_vars(env.iter().cloned());
            assert_eq!(
                gitconfig::inspect(&emitted),
                None,
                "the builder emitted a set the guard would repair ({what}): {emitted:?}"
            );
        };
        let https = |url: &str, cred: &str| (url.to_string(), cred.to_string());

        guard_passes("no repos", &[], &[]);
        guard_passes(
            "one https repo",
            &[https("https://github.com/o/a", "gh")],
            &[],
        );
        guard_passes(
            "two https repos, two credentials",
            &[
                https("https://github.com/o/a", "gh"),
                https("https://git.example.com/o/b", "up"),
            ],
            &[],
        );
        guard_passes(
            "https plus an unusable, an ssh-kind and a non-https repo",
            &[
                https("https://github.com/o/a", "gh"),
                https("https://ssh.example/x", "key"),
                https("/local/path", "gh"),
                https("https://gone.example", "nope"),
            ],
            &[],
        );
        guard_passes(
            "https plus ssh rewrites",
            &[https("https://github.com/o/a", "gh")],
            &rewrite,
        );
        guard_passes("ssh rewrites only", &[], &rewrite);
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
