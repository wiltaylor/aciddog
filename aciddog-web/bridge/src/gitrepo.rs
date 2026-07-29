//! Workspace git repositories: clone into the workspace root (persisted as
//! `repo` blocks in workspace.wcl), worktrees under `<repo>/.tree/<name>`
//! branched off the detected default branch, fetch/ff-pull, and branch info
//! for the repo browser. Agent instances spawn with a worktree as cwd so
//! several can share one repo without interfering.
//!
//! Auth: a repo may name a credential from the gitcred store. Secrets reach
//! git only through child-process env (`GIT_SSH_COMMAND` pointing at the 0600
//! key file, or `GIT_ASKPASS` + env for https) — never argv, URLs, or logs;
//! error output is passed through `pkg::sanitize_cli_output`. Without a
//! credential the ambient ssh-agent / credential helpers apply.
//! `GIT_TERMINAL_PROMPT=0` everywhere so auth misses fail fast.
//!
//! Concurrency: mutating ops hold a per-repo async mutex; workspace.wcl
//! rewrites additionally serialize behind one global mutex (the file is
//! regenerated wholesale). Long network ops run under the pkg slow timeout.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::files::{self, FsError};
use crate::gitcred::{self, CredKind, Credential, GitCredError};
use crate::pkg::{sanitize_cli_output, validate_name};
use crate::routes::AppState;
use crate::workspace_store::{self, RepoDef};

const FAST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_URL_LEN: usize = 2048;

/// Per-repo mutation locks, keyed by canonical repo dir, plus one global
/// mutex for workspace.wcl rewrites (`write()` regenerates the file).
#[derive(Clone, Default)]
pub struct GitLocks {
    repos: Arc<std::sync::Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>>,
    pub wcl: Arc<tokio::sync::Mutex<()>>,
}

impl GitLocks {
    pub fn repo(&self, dir: &Path) -> Arc<tokio::sync::Mutex<()>> {
        let mut map = self.repos.lock().unwrap();
        map.entry(dir.to_path_buf()).or_default().clone()
    }
}

#[derive(Debug)]
pub enum GitError {
    InvalidInput(String),
    NotFound(String),
    /// Refused because agent sessions are running inside the target.
    Conflict(String),
    CliFailed(String),
    Timeout(String),
    Fs(FsError),
    Io(String),
}

impl From<FsError> for GitError {
    fn from(e: FsError) -> Self {
        GitError::Fs(e)
    }
}

impl From<GitCredError> for GitError {
    fn from(e: GitCredError) -> Self {
        match e {
            GitCredError::InvalidInput(m) => GitError::InvalidInput(m),
            GitCredError::NotFound(m) => GitError::NotFound(m),
            GitCredError::Io(m) => GitError::Io(m),
        }
    }
}

/* ------------------------------ validation ------------------------------- */

/// Git remote URLs. Unlike pkg.rs (https-only), ssh remotes are first-class
/// here — ssh keys are a credential type. Credentials never ride in the URL.
pub(crate) fn parse_git_url(s: &str) -> Result<String, GitError> {
    let s = s.trim();
    if s.is_empty() || s.len() > MAX_URL_LEN {
        return Err(GitError::InvalidInput("empty or oversized git url".into()));
    }
    if s.starts_with('-') || s.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(GitError::InvalidInput("invalid git url".into()));
    }
    if let Some(rest) = s.strip_prefix("https://") {
        let authority = rest.split('/').next().unwrap_or("");
        if authority.is_empty() || authority.contains('@') {
            return Err(GitError::InvalidInput(
                "invalid https url (credentials must not be embedded)".into(),
            ));
        }
        return Ok(s.to_string());
    }
    static SSH: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static SCP: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let ssh = SSH.get_or_init(|| {
        regex::Regex::new(r"^ssh://([A-Za-z0-9._-]+@)?[A-Za-z0-9.-]+(:\d+)?(/[A-Za-z0-9._~/-]*)?$")
            .unwrap()
    });
    let scp = SCP.get_or_init(|| {
        regex::Regex::new(r"^[A-Za-z0-9._-]+@[A-Za-z0-9.-]+:[A-Za-z0-9._~/-]+$").unwrap()
    });
    if ssh.is_match(s) || scp.is_match(s) {
        return Ok(s.to_string());
    }
    Err(GitError::InvalidInput(format!(
        "invalid git url '{s}': expected https://, ssh:// or user@host:path"
    )))
}

/* ------------------------------- runner ---------------------------------- */

/// A credential prepared for one git invocation: env vars only (secrets never
/// reach argv) plus the non-secret `-c credential.helper=` override that
/// stops configured helpers from shadowing the assigned credential.
pub struct CredEnv {
    vars: Vec<(String, String)>,
    disable_helpers: bool,
}

impl CredEnv {
    /// The credential as plain env pairs for a child process that runs git
    /// itself (e.g. `aciddog-pkg promote`), where the argv-based
    /// `-c credential.helper=` isn't available: the helper-disable rides as
    /// GIT_CONFIG_* env instead (git ≥ 2.31).
    pub fn as_env_pairs(&self) -> Vec<(String, String)> {
        let mut vars = self.vars.clone();
        if self.disable_helpers {
            vars.extend([
                ("GIT_CONFIG_COUNT".into(), "1".into()),
                ("GIT_CONFIG_KEY_0".into(), "credential.helper".into()),
                ("GIT_CONFIG_VALUE_0".into(), String::new()),
            ]);
        }
        vars
    }
}

/// Resolve a repo's optional credential name into env for the child process.
pub fn cred_env(
    cfg: &crate::config::Config,
    name: Option<&str>,
) -> Result<Option<CredEnv>, GitError> {
    let Some(name) = name else { return Ok(None) };
    let cred: Credential = gitcred::load(&cfg.gitcred_dir, name)?;
    let env = match cred.kind {
        CredKind::SshKey => {
            let key = cred.secret_path.display().to_string();
            if key.contains('\'') {
                return Err(GitError::Io("credential path contains a quote".into()));
            }
            CredEnv {
                vars: vec![(
                    "GIT_SSH_COMMAND".into(),
                    format!(
                        "ssh -i '{key}' -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=accept-new"
                    ),
                )],
                disable_helpers: false,
            }
        }
        CredKind::UserPass | CredKind::GithubToken => {
            let askpass = gitcred::ensure_askpass(&cfg.gitcred_dir)?;
            let username = match cred.kind {
                CredKind::GithubToken => "x-access-token".to_string(),
                _ => cred.username.clone().unwrap_or_default(),
            };
            CredEnv {
                vars: vec![
                    ("GIT_ASKPASS".into(), askpass.display().to_string()),
                    ("ACIDDOG_GIT_USERNAME".into(), username),
                    ("ACIDDOG_GIT_PASSWORD".into(), cred.secret()?),
                ],
                disable_helpers: true,
            }
        }
    };
    Ok(Some(env))
}

/// The env var prefix workspace-repo helpers read their username/password
/// from. Deliberately distinct from `pkgcred`'s: both build a
/// `GIT_CONFIG_COUNT` set, and that counter is a single global slot per
/// process, so the two must never be merged into one child.
const WORKSPACE_VAR_PREFIX: &str = "ACIDDOG_WS_GIT";

/// Credential env for a process spawned *into* a workspace — an agent
/// session or a terminal pane — so the git commands it runs itself (fetch,
/// pull, push) authenticate with the credentials its `repo` blocks name.
/// The bridge's own git children take the argv-capable [`cred_env`] path
/// instead; this one has to survive being inherited by an arbitrary shell,
/// so everything rides in env.
///
/// https repos get a per-URL `credential.<url>.helper` each, so several
/// repos with different credentials coexist. Repos with no `credential` keep
/// ambient behaviour, and an unusable credential is warned about, never
/// fatal: an agent that starts without credentials beats an agent that does
/// not start.
///
/// Known limitation: `GIT_SSH_COMMAND` is process-global and cannot be
/// scoped per URL, so a workspace declaring two or more repos on *different*
/// ssh keys only gets the first (the rest are warned about). t-729b4e7e1ebf
/// tracks the general fix (a generated per-workspace ssh_config).
pub fn workspace_cred_env(gitcred_dir: &Path, repos: &[RepoDef]) -> Vec<(String, String)> {
    let mut https: Vec<(String, String)> = Vec::new();
    let mut ssh: Option<(String, String)> = None; // (key path, GIT_SSH_COMMAND)
    for repo in repos {
        let Some(cred_name) = repo.credential.as_deref() else {
            continue; // no credential = ambient auth, exactly as before
        };
        let cred = match gitcred::load(gitcred_dir, cred_name) {
            Ok(cred) => cred,
            Err(e) => {
                tracing::warn!(repo = %repo.name, credential = %cred_name, "workspace repo credential unusable: {e:?}");
                continue;
            }
        };
        match cred.kind {
            // The https kinds are resolved (and re-loaded) by the shared
            // builder, which owns the indexing.
            CredKind::UserPass | CredKind::GithubToken => {
                https.push((repo.url.clone(), cred_name.to_string()))
            }
            CredKind::SshKey => {
                let key = cred.secret_path.display().to_string();
                if key.contains('\'') {
                    tracing::warn!(repo = %repo.name, credential = %cred_name, "credential path contains a quote; skipping");
                    continue;
                }
                match &ssh {
                    Some((first, _)) if *first != key => {
                        tracing::warn!(repo = %repo.name, credential = %cred_name, "GIT_SSH_COMMAND is process-global; keeping the first ssh key and ignoring this one");
                    }
                    Some(_) => {} // same key, nothing to add
                    None => {
                        let command = format!(
                            "ssh -i '{key}' -o IdentitiesOnly=yes -o BatchMode=yes -o StrictHostKeyChecking=accept-new"
                        );
                        ssh = Some((key, command));
                    }
                }
            }
        }
    }
    let mut env = gitcred::git_config_env(gitcred_dir, &https, WORKSPACE_VAR_PREFIX);
    if let Some((_, command)) = ssh {
        env.push(("GIT_SSH_COMMAND".into(), command));
    }
    env
}

/// Run `git -C <dir> …` with the credential env layered over a hermetic
/// baseline. Returns the raw Output; callers decide what failure means.
async fn git_repo(
    dir: &Path,
    args: &[&str],
    cred: Option<&CredEnv>,
    timeout: Duration,
) -> Result<std::process::Output, GitError> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C").arg(dir);
    if cred.is_some_and(|c| c.disable_helpers) {
        cmd.args(["-c", "credential.helper="]);
    }
    cmd.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null());
    if let Some(cred) = cred {
        for (k, v) in &cred.vars {
            cmd.env(k, v);
        }
    }
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(out) => out.map_err(|e| GitError::Io(format!("run git: {e}"))),
        Err(_) => Err(GitError::Timeout(format!(
            "git {} timed out",
            args.first().copied().unwrap_or("")
        ))),
    }
}

/// Auth/access-shaped git failures are the user's configuration to fix
/// (missing, wrong or under-scoped credential), not a server fault — surface
/// them as InvalidInput with a hint instead of a 5xx that reads like an
/// outage. Everything else stays CliFailed.
fn classify_git_failure(command: &str, output: String) -> GitError {
    const ACCESS_MARKS: &[&str] = &[
        "could not read Username",
        "could not read Password",
        "Authentication failed",
        "Permission denied",
        "Repository not found",
        "Host key verification failed",
        "terminal prompts disabled",
    ];
    if ACCESS_MARKS.iter().any(|mark| output.contains(mark)) {
        return GitError::InvalidInput(format!(
            "git {command} was refused access: {output}\nPrivate repositories need a git \
             credential that can read them — for GitHub tokens that means `repo` scope \
             (classic) or Contents read access (fine-grained); a read:packages-only token \
             cannot clone source."
        ));
    }
    GitError::CliFailed(format!("git {command} failed: {output}"))
}

/// Success output as trimmed stdout; failure as a sanitized, classified error.
async fn git_ok(
    dir: &Path,
    args: &[&str],
    cred: Option<&CredEnv>,
    timeout: Duration,
) -> Result<String, GitError> {
    let out = git_repo(dir, args, cred, timeout).await?;
    if !out.status.success() {
        let mut all = out.stderr;
        all.extend_from_slice(&out.stdout);
        return Err(classify_git_failure(
            args.first().copied().unwrap_or(""),
            sanitize_cli_output(&all),
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Quiet probe: success bool only.
async fn git_check(dir: &Path, args: &[&str]) -> Result<bool, GitError> {
    Ok(git_repo(dir, args, None, FAST_TIMEOUT)
        .await?
        .status
        .success())
}

fn slow(cfg: &crate::config::Config) -> Duration {
    Duration::from_secs(cfg.pkg_timeout_secs.max(30))
}

/* ----------------------------- git helpers ------------------------------- */

/// The repo's default branch (main/master/trunk), local information only.
pub(crate) async fn default_branch(dir: &Path) -> Result<String, GitError> {
    if let Ok(head) = git_ok(
        dir,
        &[
            "symbolic-ref",
            "--quiet",
            "--short",
            "refs/remotes/origin/HEAD",
        ],
        None,
        FAST_TIMEOUT,
    )
    .await
    {
        if let Some(branch) = head.strip_prefix("origin/") {
            return Ok(branch.to_string());
        }
    }
    for cand in ["main", "master", "trunk"] {
        let remote = format!("refs/remotes/origin/{cand}");
        if git_check(dir, &["rev-parse", "--verify", "--quiet", &remote]).await? {
            return Ok(cand.to_string());
        }
    }
    for cand in ["main", "master", "trunk"] {
        let local = format!("refs/heads/{cand}");
        if git_check(dir, &["rev-parse", "--verify", "--quiet", &local]).await? {
            return Ok(cand.to_string());
        }
    }
    // Last resort: whatever the main checkout has checked out.
    git_ok(
        dir,
        &["symbolic-ref", "--quiet", "--short", "HEAD"],
        None,
        FAST_TIMEOUT,
    )
    .await
    .map_err(|_| GitError::CliFailed("cannot determine the default branch".into()))
}

/// Idempotently exclude `/.tree/` from git status via the common-dir's
/// info/exclude (a worktree's `.git` is a file; the common dir is shared).
async fn ensure_tree_excluded(dir: &Path) -> Result<(), GitError> {
    let common = git_ok(dir, &["rev-parse", "--git-common-dir"], None, FAST_TIMEOUT).await?;
    let common = if Path::new(&common).is_absolute() {
        PathBuf::from(common)
    } else {
        dir.join(common)
    };
    let exclude = common.join("info/exclude");
    let current = std::fs::read_to_string(&exclude).unwrap_or_default();
    if current.lines().any(|l| l.trim() == "/.tree/") {
        return Ok(());
    }
    if let Some(parent) = exclude.parent() {
        std::fs::create_dir_all(parent).map_err(|e| GitError::Io(e.to_string()))?;
    }
    let mut next = current;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str("/.tree/\n");
    std::fs::write(&exclude, next).map_err(|e| GitError::Io(e.to_string()))?;
    Ok(())
}

/// One checkout parsed from `git worktree list --porcelain`.
struct WorktreeEntry {
    path: PathBuf,
    head: String,
    branch: Option<String>,
}

fn parse_worktree_list(text: &str) -> Vec<WorktreeEntry> {
    let mut out = Vec::new();
    let mut cur: Option<WorktreeEntry> = None;
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(entry) = cur.take() {
                out.push(entry);
            }
            cur = Some(WorktreeEntry {
                path: PathBuf::from(path),
                head: String::new(),
                branch: None,
            });
        } else if let Some(head) = line.strip_prefix("HEAD ") {
            if let Some(entry) = cur.as_mut() {
                entry.head = head.chars().take(12).collect();
            }
        } else if let Some(branch) = line.strip_prefix("branch ") {
            if let Some(entry) = cur.as_mut() {
                entry.branch = Some(
                    branch
                        .strip_prefix("refs/heads/")
                        .unwrap_or(branch)
                        .to_string(),
                );
            }
        }
    }
    if let Some(entry) = cur.take() {
        out.push(entry);
    }
    out
}

/* --------------------------- workspace plumbing -------------------------- */

fn workspace_root(state: &AppState, workspace_id: &str) -> Result<PathBuf, ApiError> {
    let root = state
        .sessions
        .workspace_root(workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {workspace_id}")))?;
    std::fs::canonicalize(&root)
        .map_err(|e| ApiError::internal(format!("canonicalize workspace root: {e}")))
}

fn read_repos(root: &Path) -> Result<Vec<RepoDef>, ApiError> {
    if !root.join("workspace.wcl").is_file() {
        return Ok(Vec::new());
    }
    Ok(workspace_store::read(root)
        .map_err(|e| ApiError::internal(format!("read workspace.wcl: {e:#}")))?
        .repos)
}

fn find_repo(root: &Path, name: &str) -> Result<RepoDef, ApiError> {
    read_repos(root)?
        .into_iter()
        .find(|r| r.name == name)
        .ok_or_else(|| ApiError::not_found(format!("repo {name}")))
}

/// The repo's on-disk checkout dir, confined under fs_root + the workspace.
fn repo_dir(state: &AppState, root: &Path, name: &str) -> Result<PathBuf, ApiError> {
    validate_name(name).map_err(|_| ApiError::bad_request("invalid repo name"))?;
    let dir = files::resolve(&state.cfg.fs_root, &root.join(name).display().to_string())
        .map_err(ApiError::from)?;
    if dir.parent() != Some(root) {
        return Err(ApiError::bad_request("repo is not inside the workspace"));
    }
    Ok(dir)
}

/// Agent sessions (aciddog-run) whose cwd sits under `dir`.
async fn sessions_under(
    state: &AppState,
    workspace_id: &str,
    dir: &Path,
) -> Result<Vec<u32>, ApiError> {
    let sessions = crate::routes::runner_sessions(state, workspace_id).await?;
    Ok(sessions
        .into_iter()
        .filter(|s| std::fs::canonicalize(&s.cwd).is_ok_and(|cwd| cwd.starts_with(dir)))
        .map(|s| s.pid)
        .collect())
}

/* ------------------------------- handlers -------------------------------- */

#[derive(Deserialize)]
pub struct WorkspaceQ {
    workspace_id: String,
}

pub async fn list_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<WorkspaceQ>,
) -> Result<Json<Value>, ApiError> {
    let root = workspace_root(&state, &q.workspace_id)?;
    let repos: Vec<Value> = read_repos(&root)?
        .into_iter()
        .map(|r| {
            let cloned = root.join(&r.name).join(".git").exists();
            json!({ "name": r.name, "url": r.url, "credential": r.credential, "cloned": cloned })
        })
        .collect();
    Ok(Json(json!({ "repos": repos })))
}

#[derive(Deserialize)]
pub struct AddReq {
    workspace_id: String,
    url: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    credential: Option<String>,
}

/// Derive a repo name from the URL basename (`…/aciddog.git` → `aciddog`).
fn derive_name(url: &str) -> String {
    let tail = url
        .trim_end_matches('/')
        .rsplit(['/', ':'])
        .next()
        .unwrap_or("repo");
    let tail = tail.strip_suffix(".git").unwrap_or(tail);
    workspace_store::slugify(tail)
}

pub async fn add_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AddReq>,
) -> Result<Json<Value>, ApiError> {
    let root = workspace_root(&state, &req.workspace_id)?;
    let url = parse_git_url(&req.url)?;
    let credential = req
        .credential
        .map(|c| c.trim().to_string())
        .filter(|c| !c.is_empty());
    let cred = cred_env(&state.cfg, credential.as_deref())?;

    // Allocate the name and write the wcl block under the global lock; the
    // clone itself runs outside it (long) holding only the per-repo lock.
    let name = {
        let _wcl = state.git_locks.wcl.lock().await;
        let existing = read_repos(&root)?;
        let name = match &req.name {
            Some(n) => {
                let n = validate_name(n.trim())
                    .map_err(|_| ApiError::bad_request("invalid repo name"))?
                    .to_string();
                if existing.iter().any(|r| r.name == n) {
                    return Err(ApiError::bad_request(format!(
                        "a repo named \"{n}\" already exists"
                    )));
                }
                if root.join(&n).exists() {
                    return Err(ApiError::bad_request(format!(
                        "directory \"{n}\" already exists in the workspace"
                    )));
                }
                n
            }
            None => {
                let stem = derive_name(&url);
                let mut name = stem.clone();
                let mut suffix = 2;
                while existing.iter().any(|r| r.name == name) || root.join(&name).exists() {
                    name = format!("{stem}-{suffix}");
                    suffix += 1;
                }
                name
            }
        };
        let def = RepoDef {
            name: name.clone(),
            url: url.clone(),
            credential: credential.clone(),
        };
        let root = root.clone();
        tokio::task::spawn_blocking(move || workspace_store::upsert_repo(&root, def))
            .await
            .map_err(|e| ApiError::internal(format!("save repo: {e}")))?
            .map_err(|e| ApiError::bad_request(format!("save repo: {e:#}")))?;
        name
    };

    let dir = root.join(&name);
    let _repo = state.git_locks.repo(&dir);
    let _repo = _repo.lock().await;
    let cloned = git_ok(
        &root,
        &["clone", "--", &url, &name],
        cred.as_ref(),
        slow(&state.cfg),
    )
    .await;
    if let Err(e) = cloned {
        // Roll back: drop the wcl block and any partial checkout.
        let _ = std::fs::remove_dir_all(&dir);
        let _wcl = state.git_locks.wcl.lock().await;
        let root = root.clone();
        let name = name.clone();
        let _ =
            tokio::task::spawn_blocking(move || workspace_store::delete_repo(&root, &name)).await;
        return Err(e.into());
    }
    // Best-effort: make origin/HEAD exist (default-branch detection) and hide
    // .tree from status. Neither failing should fail the add.
    let _ = git_repo(
        &dir,
        &["remote", "set-head", "origin", "-a"],
        cred.as_ref(),
        FAST_TIMEOUT,
    )
    .await;
    if let Err(e) = ensure_tree_excluded(&dir).await {
        tracing::warn!(repo = %name, "failed to write .tree exclude: {e:?}");
    }
    state.sessions.refresh_workspace_repos(&req.workspace_id);
    Ok(Json(json!({
        "repo": { "name": name, "url": url, "credential": credential, "cloned": true }
    })))
}

#[derive(Deserialize)]
pub struct RemoveReq {
    workspace_id: String,
    name: String,
    #[serde(default)]
    delete_files: bool,
}

pub async fn remove_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RemoveReq>,
) -> Result<Json<Value>, ApiError> {
    let root = workspace_root(&state, &req.workspace_id)?;
    find_repo(&root, &req.name)?;
    let dir = root.join(&req.name);
    if dir.exists() {
        let pids = sessions_under(&state, &req.workspace_id, &dir).await?;
        if !pids.is_empty() {
            return Err(GitError::Conflict(format!(
                "agent instances are running inside this repo (pids {}); stop them first",
                pids.iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .into());
        }
    }
    let _repo = state.git_locks.repo(&dir);
    let _repo = _repo.lock().await;
    {
        let _wcl = state.git_locks.wcl.lock().await;
        let root = root.clone();
        let name = req.name.clone();
        tokio::task::spawn_blocking(move || workspace_store::delete_repo(&root, &name))
            .await
            .map_err(|e| ApiError::internal(format!("remove repo: {e}")))?
            .map_err(|e| ApiError::bad_request(format!("remove repo: {e:#}")))?;
    }
    if req.delete_files && dir.exists() {
        // Same guards as workspace delete: never follow a symlink, never
        // reach outside the workspace.
        let canon = repo_dir(&state, &root, &req.name)?;
        if std::fs::symlink_metadata(&canon)
            .map_err(|e| ApiError::internal(e.to_string()))?
            .file_type()
            .is_symlink()
        {
            return Err(ApiError::bad_request("refusing to delete a symlink repo"));
        }
        tokio::task::spawn_blocking(move || std::fs::remove_dir_all(&canon))
            .await
            .map_err(|e| ApiError::internal(format!("delete repo files: {e}")))?
            .map_err(|e| ApiError::internal(format!("delete repo files: {e}")))?;
    }
    state.sessions.refresh_workspace_repos(&req.workspace_id);
    let repositories: Vec<String> = state
        .sessions
        .snapshot()
        .workspaces
        .iter()
        .find(|w| w.id == req.workspace_id)
        .map(|w| w.repos.iter().map(|r| r.name.clone()).collect())
        .unwrap_or_default();
    let _ = crate::taskman::call(
        &state.cfg.taskd_sock,
        "repository.reconcile",
        json!({"board": req.workspace_id, "repositories": repositories}),
    )
    .await;
    Ok(Json(json!({ "removed": req.name })))
}

#[derive(Deserialize)]
pub struct RepoQ {
    workspace_id: String,
    name: String,
}

pub async fn info_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<RepoQ>,
) -> Result<Json<Value>, ApiError> {
    let root = workspace_root(&state, &q.workspace_id)?;
    find_repo(&root, &q.name)?;
    let dir = repo_dir(&state, &root, &q.name)?;
    let default = default_branch(&dir).await?;

    let listed = git_ok(
        &dir,
        &["worktree", "list", "--porcelain"],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    let tree_base = dir.join(".tree");
    let mut checkouts = Vec::new();
    for (i, entry) in parse_worktree_list(&listed).into_iter().enumerate() {
        let is_main = i == 0;
        // Only surface the main checkout and worktrees we manage (.tree/*).
        let name = if is_main {
            "main".to_string()
        } else {
            match entry.path.strip_prefix(&tree_base) {
                Ok(rest) => rest.display().to_string(),
                Err(_) => continue,
            }
        };
        checkouts.push(checkout_info(&entry, is_main, name, &default).await?);
    }
    Ok(Json(
        json!({ "default_branch": default, "checkouts": checkouts }),
    ))
}

async fn checkout_info(
    entry: &WorktreeEntry,
    is_main: bool,
    name: String,
    default: &str,
) -> Result<Value, GitError> {
    let dir = &entry.path;
    let dirty = !git_ok(dir, &["status", "--porcelain"], None, FAST_TIMEOUT)
        .await?
        .is_empty();
    // Ahead/behind vs upstream when set, else vs origin/<default>, else null.
    let (mut ahead, mut behind, mut base) = (None, None, "default");
    let candidate = if git_check(dir, &["rev-parse", "--abbrev-ref", "@{upstream}"]).await? {
        base = "upstream";
        Some("@{upstream}...HEAD".to_string())
    } else {
        let remote_default = format!("refs/remotes/origin/{default}");
        if git_check(dir, &["rev-parse", "--verify", "--quiet", &remote_default]).await? {
            Some(format!("origin/{default}...HEAD"))
        } else {
            None
        }
    };
    if let Some(range) = candidate {
        if let Ok(counts) = git_ok(
            dir,
            &["rev-list", "--left-right", "--count", &range],
            None,
            FAST_TIMEOUT,
        )
        .await
        {
            let mut parts = counts.split_whitespace();
            behind = parts.next().and_then(|v| v.parse::<u64>().ok());
            ahead = parts.next().and_then(|v| v.parse::<u64>().ok());
        }
    }
    Ok(json!({
        "kind": if is_main { "main" } else { "worktree" },
        "name": name,
        "path": entry.path.display().to_string(),
        "branch": entry.branch,
        "head": entry.head,
        "dirty": dirty,
        "ahead": ahead,
        "behind": behind,
        "base": base,
    }))
}

pub async fn fetch_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RepoQ>,
) -> Result<Json<Value>, ApiError> {
    let root = workspace_root(&state, &req.workspace_id)?;
    let def = find_repo(&root, &req.name)?;
    let dir = repo_dir(&state, &root, &req.name)?;
    let cred = cred_env(&state.cfg, def.credential.as_deref())?;
    let _repo = state.git_locks.repo(&dir);
    let _repo = _repo.lock().await;
    let out = git_repo(
        &dir,
        &["fetch", "--prune", "origin"],
        cred.as_ref(),
        slow(&state.cfg),
    )
    .await?;
    if !out.status.success() {
        return Err(GitError::CliFailed(format!(
            "git fetch failed: {}",
            sanitize_cli_output(&out.stderr)
        ))
        .into());
    }
    Ok(Json(json!({ "output": sanitize_cli_output(&out.stderr) })))
}

pub async fn pull_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RepoQ>,
) -> Result<Json<Value>, ApiError> {
    let root = workspace_root(&state, &req.workspace_id)?;
    let def = find_repo(&root, &req.name)?;
    let dir = repo_dir(&state, &root, &req.name)?;
    let cred = cred_env(&state.cfg, def.credential.as_deref())?;
    let _repo = state.git_locks.repo(&dir);
    let _repo = _repo.lock().await;
    git_ok(&dir, &["fetch", "origin"], cred.as_ref(), slow(&state.cfg)).await?;
    // Fast-forward only — the main checkout is the agents' shared base and
    // must never grow merge commits from the UI.
    let target = if git_check(&dir, &["rev-parse", "--abbrev-ref", "@{upstream}"]).await? {
        "@{upstream}".to_string()
    } else {
        format!("origin/{}", default_branch(&dir).await?)
    };
    let merged = git_ok(&dir, &["merge", "--ff-only", &target], None, FAST_TIMEOUT).await?;
    Ok(Json(json!({ "output": merged })))
}

#[derive(Deserialize)]
pub struct WorktreeCreateReq {
    workspace_id: String,
    repo: String,
    name: String,
}

pub async fn worktree_create_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<WorktreeCreateReq>,
) -> Result<Json<Value>, ApiError> {
    let root = workspace_root(&state, &req.workspace_id)?;
    find_repo(&root, &req.repo)?;
    let dir = repo_dir(&state, &root, &req.repo)?;
    let _repo = state.git_locks.repo(&dir);
    let _repo = _repo.lock().await;
    let created = create_worktree(&dir, &req.name).await?;
    crate::pkg_sync::spawn_worktree_sync(&state, &root, &req.repo, &created);
    Ok(Json(json!({
        "path": created.display().to_string(),
        "branch": req.name,
    })))
}

/// Shared by the handler and agent spawn (`new_worktree`): create
/// `<repo>/.tree/<name>` on branch `<name>` (reusing the branch if it already
/// exists, else branching off the default branch). Caller holds the repo lock.
pub(crate) async fn create_worktree(dir: &Path, name: &str) -> Result<PathBuf, GitError> {
    validate_name(name)
        .map_err(|_| GitError::InvalidInput("worktree name must be a kebab-case slug".into()))?;
    let target = dir.join(".tree").join(name);
    if target.exists() {
        return Err(GitError::InvalidInput(format!(
            "worktree \"{name}\" already exists"
        )));
    }
    ensure_tree_excluded(dir).await?;
    let rel = format!(".tree/{name}");
    let branch_ref = format!("refs/heads/{name}");
    if git_check(dir, &["rev-parse", "--verify", "--quiet", &branch_ref]).await? {
        git_ok(
            dir,
            &["worktree", "add", "--", &rel, name],
            None,
            FAST_TIMEOUT,
        )
        .await?;
    } else {
        let default = default_branch(dir).await?;
        git_ok(
            dir,
            &["worktree", "add", "-b", name, "--", &rel, &default],
            None,
            FAST_TIMEOUT,
        )
        .await?;
    }
    Ok(target)
}

#[derive(Deserialize)]
pub struct WorktreeDeleteReq {
    workspace_id: String,
    repo: String,
    name: String,
    #[serde(default)]
    force: bool,
    #[serde(default)]
    delete_branch: bool,
}

pub async fn worktree_delete_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<WorktreeDeleteReq>,
) -> Result<Json<Value>, ApiError> {
    let root = workspace_root(&state, &req.workspace_id)?;
    find_repo(&root, &req.repo)?;
    let dir = repo_dir(&state, &root, &req.repo)?;
    validate_name(&req.name).map_err(|_| ApiError::bad_request("invalid worktree name"))?;
    let target = dir.join(".tree").join(&req.name);
    if target.exists() && !req.force {
        let pids = sessions_under(&state, &req.workspace_id, &target).await?;
        if !pids.is_empty() {
            return Err(GitError::Conflict(format!(
                "agent instances are running in this worktree (pids {}); stop them or force",
                pids.iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            ))
            .into());
        }
    }
    let _repo = state.git_locks.repo(&dir);
    let _repo = _repo.lock().await;
    let rel = format!(".tree/{}", req.name);
    let mut args = vec!["worktree", "remove"];
    if req.force {
        args.push("--force");
    }
    args.extend(["--", rel.as_str()]);
    git_ok(&dir, &args, None, FAST_TIMEOUT).await?;
    // Merged-only branch cleanup; never -D. Report, don't fail.
    let mut branch_deleted = false;
    if req.delete_branch {
        branch_deleted = git_repo(&dir, &["branch", "-d", &req.name], None, FAST_TIMEOUT)
            .await
            .is_ok_and(|o| o.status.success());
    }
    Ok(Json(
        json!({ "removed": req.name, "branch_deleted": branch_deleted }),
    ))
}

/* --------------------------- agent spawn target --------------------------- */

/// Resolve the cwd for a headless agent spawn: workspace root, a repo's main
/// checkout, an existing worktree, or a freshly created one.
pub async fn resolve_spawn_dir(
    state: &AppState,
    root: &Path,
    repo: Option<&str>,
    worktree: Option<&str>,
    new_worktree: Option<&str>,
) -> Result<PathBuf, ApiError> {
    let Some(repo) = repo else {
        if worktree.is_some() || new_worktree.is_some() {
            return Err(ApiError::bad_request("worktree targeting requires a repo"));
        }
        return Ok(root.to_path_buf());
    };
    find_repo(root, repo)?;
    let dir = repo_dir(state, root, repo)?;
    match (worktree, new_worktree) {
        (None, None) => Ok(dir),
        (Some(_), Some(_)) => Err(ApiError::bad_request(
            "worktree and new_worktree are mutually exclusive",
        )),
        (Some(wt), None) => {
            validate_name(wt).map_err(|_| ApiError::bad_request("invalid worktree name"))?;
            let target = dir.join(".tree").join(wt);
            if !target.is_dir() {
                return Err(ApiError::not_found(format!("worktree {wt}")));
            }
            Ok(target)
        }
        (None, Some(wt)) => {
            let _repo = state.git_locks.repo(&dir);
            let _repo = _repo.lock().await;
            let created = create_worktree(&dir, wt).await?;
            crate::pkg_sync::spawn_worktree_sync(state, root, repo, &created);
            Ok(created)
        }
    }
}

/// Ticket instances reuse `<repo>/.tree/<ticket>` when present, otherwise
/// create it once from the repository's default branch.
pub(crate) async fn resolve_ticket_dir(
    state: &AppState,
    root: &Path,
    repo: Option<&str>,
    ticket: &str,
) -> Result<PathBuf, ApiError> {
    let Some(repo) = repo else {
        return Ok(root.to_path_buf());
    };
    find_repo(root, repo)?;
    let dir = repo_dir(state, root, repo)?;
    validate_name(ticket).map_err(|_| ApiError::bad_request("invalid ticket id for worktree"))?;
    let target = dir.join(".tree").join(ticket);
    let _repo = state.git_locks.repo(&dir);
    let _repo = _repo.lock().await;
    if target.is_dir() {
        return Ok(target);
    }
    if target.exists() {
        return Err(ApiError::bad_request(format!(
            "ticket worktree {ticket} is not a directory"
        )));
    }
    let created = create_worktree(&dir, ticket).await?;
    crate::pkg_sync::spawn_worktree_sync(state, root, repo, &created);
    Ok(created)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A credential in the store, written directly (the store's own writer is
    /// private to gitcred).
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

    fn repo(name: &str, url: &str, credential: Option<&str>) -> RepoDef {
        RepoDef {
            name: name.into(),
            url: url.into(),
            credential: credential.map(String::from),
        }
    }

    fn get(env: &[(String, String)], key: &str) -> Option<String> {
        env.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn workspace_cred_env_covers_every_https_repo() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "gh", "github_token", None, "tok-123\n");
        write_cred(tmp.path(), "up", "user_pass", Some("alice"), "pw-456");
        let env = workspace_cred_env(
            tmp.path(),
            &[
                repo("core", "https://github.com/you/core.git", Some("gh")),
                repo("extra", "https://git.example.com/extra.git", Some("up")),
                repo("plain", "https://github.com/you/plain.git", None),
            ],
        );
        // Two credentialed repos -> two per-URL helpers (reset + helper each).
        assert_eq!(get(&env, "GIT_CONFIG_COUNT").unwrap(), "4");
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_0").unwrap(),
            "credential.https://github.com/you/core.git.helper"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_2").unwrap(),
            "credential.https://git.example.com/extra.git.helper"
        );
        assert_eq!(
            get(&env, "ACIDDOG_WS_GIT_USER_0").unwrap(),
            "x-access-token"
        );
        assert_eq!(get(&env, "ACIDDOG_WS_GIT_PASS_0").unwrap(), "tok-123");
        assert_eq!(get(&env, "ACIDDOG_WS_GIT_USER_1").unwrap(), "alice");
        assert_eq!(get(&env, "ACIDDOG_WS_GIT_PASS_1").unwrap(), "pw-456");
        // The credential-less repo contributes nothing — no third helper and
        // no key naming it.
        assert!(get(&env, "GIT_CONFIG_KEY_4").is_none());
        assert!(env.iter().all(|(_, v)| !v.contains("plain")));
        // Secrets appear only under their own vars, never in a config value.
        assert!(env.iter().all(|(k, v)| k.starts_with("ACIDDOG_WS_GIT_")
            || (!v.contains("tok-123") && !v.contains("pw-456"))));
        // No credentials at all -> nothing injected, ambient auth as before.
        assert!(
            workspace_cred_env(tmp.path(), &[repo("plain", "https://x.example/p", None)])
                .is_empty()
        );
    }

    #[test]
    fn workspace_cred_env_uses_ssh_command_for_key_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "key", "ssh_key", None, "PEMDATA\n");
        let env = workspace_cred_env(
            tmp.path(),
            &[repo(
                "core",
                "ssh://git@github.com/you/core.git",
                Some("key"),
            )],
        );
        let cmd = get(&env, "GIT_SSH_COMMAND").unwrap();
        assert!(cmd.contains(&format!("-i '{}'", tmp.path().join("key/secret").display())));
        assert!(cmd.contains("IdentitiesOnly=yes"));
        assert!(cmd.contains("BatchMode=yes"));
        assert!(cmd.contains("StrictHostKeyChecking=accept-new"));
        // ssh authenticates through the command, not per-URL git config.
        assert!(get(&env, "GIT_CONFIG_COUNT").is_none());
        // The key is used from its 0600 store path — never copied into env.
        assert!(env.iter().all(|(_, v)| !v.contains("PEMDATA")));
    }

    #[test]
    fn workspace_cred_env_keeps_the_first_of_two_ssh_keys() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "key-a", "ssh_key", None, "A\n");
        write_cred(tmp.path(), "key-b", "ssh_key", None, "B\n");
        let env = workspace_cred_env(
            tmp.path(),
            &[
                repo("first", "ssh://git@example.com/a.git", Some("key-a")),
                repo("second", "ssh://git@example.com/b.git", Some("key-b")),
                // The same key twice is not a conflict.
                repo("third", "ssh://git@example.com/c.git", Some("key-a")),
            ],
        );
        // GIT_SSH_COMMAND is process-global: exactly one, and it's the first.
        assert_eq!(
            env.iter().filter(|(k, _)| k == "GIT_SSH_COMMAND").count(),
            1
        );
        let cmd = get(&env, "GIT_SSH_COMMAND").unwrap();
        assert!(cmd.contains("key-a/secret"));
        assert!(!cmd.contains("key-b/secret"));
    }

    #[test]
    fn workspace_cred_env_survives_a_missing_credential() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "gh", "github_token", None, "tok");
        // A repo naming a credential that isn't in the store must not stop
        // the others — an agent with partial credentials still starts.
        let env = workspace_cred_env(
            tmp.path(),
            &[
                repo("gone", "https://example.com/gone.git", Some("missing")),
                repo("core", "https://github.com/you/core.git", Some("gh")),
            ],
        );
        assert_eq!(get(&env, "GIT_CONFIG_COUNT").unwrap(), "2");
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_0").unwrap(),
            "credential.https://github.com/you/core.git.helper"
        );
        // A credential whose secret file was removed is skipped the same way.
        std::fs::remove_file(tmp.path().join("gh/secret")).unwrap();
        assert!(workspace_cred_env(
            tmp.path(),
            &[repo("core", "https://github.com/you/core.git", Some("gh"))]
        )
        .is_empty());
    }

    #[test]
    fn access_failures_classify_as_invalid_input_with_hint() {
        let denied = classify_git_failure(
            "clone",
            "fatal: could not read Username for 'https://github.com': terminal prompts disabled"
                .into(),
        );
        match denied {
            GitError::InvalidInput(m) => {
                assert!(m.contains("refused access"));
                assert!(m.contains("credential"));
            }
            other => panic!("expected InvalidInput, got {other:?}"),
        }
        let auth = classify_git_failure("fetch", "remote: Authentication failed".into());
        assert!(matches!(auth, GitError::InvalidInput(_)));
        let plain = classify_git_failure("clone", "fatal: repository corrupted".into());
        assert!(matches!(plain, GitError::CliFailed(_)));
    }

    #[test]
    fn git_url_validation() {
        for ok in [
            "https://github.com/you/repo.git",
            "https://example.com/a/b",
            "ssh://git@github.com/you/repo.git",
            "ssh://host.example.com:2222/srv/git/x",
            "git@github.com:you/repo.git",
        ] {
            assert!(parse_git_url(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "https://user:pw@github.com/x.git",
            "https://user@github.com/x.git",
            "-o=evil",
            "git@host:path with space",
            "file:///etc",
            "http://insecure.example.com/x.git",
            "ext::sh -c evil",
        ] {
            assert!(parse_git_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn derive_name_from_urls() {
        assert_eq!(derive_name("https://github.com/you/AcidDog.git"), "aciddog");
        assert_eq!(derive_name("git@github.com:you/my_repo.git"), "my-repo");
        assert_eq!(derive_name("https://example.com/x/"), "x");
    }

    #[test]
    fn worktree_porcelain_parsing() {
        let text = "worktree /w/repo\nHEAD 0123456789abcdef\nbranch refs/heads/main\n\nworktree /w/repo/.tree/feat\nHEAD fedcba9876543210\nbranch refs/heads/feat\n\nworktree /w/repo/.tree/det\nHEAD 1111111111111111\ndetached\n";
        let parsed = parse_worktree_list(text);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].path, PathBuf::from("/w/repo"));
        assert_eq!(parsed[0].branch.as_deref(), Some("main"));
        assert_eq!(parsed[0].head, "0123456789ab");
        assert_eq!(parsed[1].branch.as_deref(), Some("feat"));
        assert_eq!(parsed[2].branch, None);
    }

    /* ----- fixture-repo integration tests (local git, no network) ----- */

    async fn sh_git(dir: &Path, args: &[&str]) {
        let out = tokio::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .await
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A local repo with one commit on `main`.
    async fn fixture_repo(dir: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        sh_git(dir, &["init", "-b", "main"]).await;
        std::fs::write(dir.join("readme.md"), "hello\n").unwrap();
        sh_git(dir, &["add", "."]).await;
        sh_git(dir, &["commit", "-m", "init"]).await;
    }

    #[tokio::test]
    async fn default_branch_detection_falls_back() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("r");
        fixture_repo(&repo).await;
        // No origin at all → local main.
        assert_eq!(default_branch(&repo).await.unwrap(), "main");
    }

    #[tokio::test]
    async fn worktree_create_list_delete_round_trip() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("r");
        fixture_repo(&repo).await;

        let wt = create_worktree(&repo, "feat-x").await.unwrap();
        assert!(wt.join("readme.md").is_file());
        // Branch is feat-x, off main.
        let head = git_ok(
            &wt,
            &["symbolic-ref", "--short", "HEAD"],
            None,
            FAST_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(head, "feat-x");
        // .tree is excluded from status in the main checkout.
        let status = git_ok(&repo, &["status", "--porcelain"], None, FAST_TIMEOUT)
            .await
            .unwrap();
        assert!(status.is_empty(), "status not clean: {status}");
        // Exclude write is idempotent.
        ensure_tree_excluded(&repo).await.unwrap();
        let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap_or_default();
        assert_eq!(exclude.matches("/.tree/").count(), 1);

        // Duplicate name refused; listing sees both checkouts.
        assert!(create_worktree(&repo, "feat-x").await.is_err());
        let listed = git_ok(
            &repo,
            &["worktree", "list", "--porcelain"],
            None,
            FAST_TIMEOUT,
        )
        .await
        .unwrap();
        assert_eq!(parse_worktree_list(&listed).len(), 2);

        // Remove, then the branch survives (delete_branch is a separate step).
        git_ok(
            &repo,
            &["worktree", "remove", "--", ".tree/feat-x"],
            None,
            FAST_TIMEOUT,
        )
        .await
        .unwrap();
        assert!(!wt.exists());
        assert!(git_check(
            &repo,
            &["rev-parse", "--verify", "--quiet", "refs/heads/feat-x"]
        )
        .await
        .unwrap());
    }

    #[tokio::test]
    async fn clone_from_local_origin_and_detect_default() {
        let temp = tempfile::tempdir().unwrap();
        let origin = temp.path().join("origin");
        fixture_repo(&origin).await;
        let work = temp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let origin_str = origin.display().to_string();
        git_ok(
            &work,
            &["clone", "--", &origin_str, "r"],
            None,
            FAST_TIMEOUT,
        )
        .await
        .unwrap();
        let clone = work.join("r");
        assert_eq!(default_branch(&clone).await.unwrap(), "main");
        ensure_tree_excluded(&clone).await.unwrap();
        let wt = create_worktree(&clone, "agent-1").await.unwrap();
        // Worktree branches off the default branch and is clean.
        let status = git_ok(&wt, &["status", "--porcelain"], None, FAST_TIMEOUT)
            .await
            .unwrap();
        assert!(status.is_empty());
    }
}
