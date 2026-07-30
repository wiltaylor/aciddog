//! Workspace git repositories: clone into the workspace root (persisted as
//! `repo` blocks in workspace.wcl), worktrees under `<repo>/.tree/<name>`
//! branched off the detected default branch, fetch/ff-pull, and branch info
//! for the repo browser. Agent instances spawn with a worktree as cwd so
//! several can share one repo without interfering.
//!
//! git itself is not run here: every invocation goes through [`crate::git`],
//! which owns the hermetic baseline (prompt-disable, askpass removal, null
//! stdin, timeout, `kill_on_drop`, the injection guard) and the reading of
//! failure. This file names *operations* — clone, fetch, worktree add — and
//! decides what each one means for a workspace.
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

use aciddog_common::gitconfig;
use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::files::{self, FsError};
use crate::git::{Branch, Cred, Git, Op};
use crate::gitcred::{self, CredKind, Credential, GitCredError};
use crate::pkg::validate_name;
use crate::routes::AppState;
use crate::workspace_store::{self, RepoDef};

const MAX_URL_LEN: usize = 2048;

/// Per-repo mutation locks, keyed by canonical repo dir.
///
/// There used to be a second one here — a global `wcl` mutex three handlers in
/// this file took around their `workspace.wcl` rewrites, and the five
/// definition-save handlers in other modules did not. #39 moved that
/// serialization into `workspace_store::mutate`, where it is per-root and
/// covers **every** writer including `write_identity`; a lock only three of
/// eight writers hold is not one.
#[derive(Clone, Default)]
pub struct GitLocks {
    repos: Arc<std::sync::Mutex<HashMap<PathBuf, Arc<tokio::sync::Mutex<()>>>>>,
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

/// How a git failure reaches the API. The mapping is the whole reason
/// [`crate::git`] classifies at all: an auth-shaped refusal is the user's
/// configuration to fix and belongs on a 400 with the hint attached, while
/// everything else reads as a server fault. Every caller in this file gets it
/// by construction now — three of them used to build their own error from a
/// raw `Output` and so could only ever produce the 5xx.
///
/// Handlers spell this hop (`.map_err(GitError::from)?`) because `?` chains
/// exactly one `From` and the second one, `GitError` → `ApiError`, already
/// exists. The alternative — a `From<git::Failure> for ApiError` — would put
/// git's vocabulary in `error.rs`, which knows nothing about git and should
/// not have to.
impl From<crate::git::Failure> for GitError {
    fn from(e: crate::git::Failure) -> Self {
        match e {
            crate::git::Failure::Access(m) => GitError::InvalidInput(m),
            crate::git::Failure::Refused(m) => GitError::CliFailed(m),
            crate::git::Failure::Timeout(m) => GitError::Timeout(m),
            crate::git::Failure::Spawn(m) => GitError::Io(m),
        }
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

/// The ssh endpoint a remote URL points at. `path` keeps the separator that
/// introduced it (`/…` for `ssh://`, nothing for scp-style), so an aliased
/// URL can be rebuilt by swapping the host alone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SshTarget {
    pub user: Option<String>,
    pub host: String,
    pub port: Option<u16>,
    path: String,
    /// scp-style `user@host:path` rather than `ssh://…`.
    scp: bool,
}

impl SshTarget {
    /// The same URL with `host` replaced by an ssh_config `Host` alias — the
    /// right-hand side of a `url.<this>.insteadOf = <original>` rewrite. The
    /// port stays where it was: the alias block repeats it anyway, so either
    /// spelling resolves the same.
    pub(crate) fn with_host(&self, alias: &str) -> String {
        let user = self
            .user
            .as_ref()
            .map(|u| format!("{u}@"))
            .unwrap_or_default();
        if self.scp {
            return format!("{user}{alias}:{}", self.path);
        }
        let port = self.port.map(|p| format!(":{p}")).unwrap_or_default();
        format!("ssh://{user}{alias}{port}{}", self.path)
    }
}

/// Split an ssh remote URL into `(user, host, port, path)`. Accepts exactly
/// the two ssh forms [`parse_git_url`] does — `ssh://[user@]host[:port]/path`
/// and scp-style `user@host:path` — and returns `None` for anything else
/// (https, local paths, garbage), which is the "not an ssh host" answer.
pub(crate) fn parse_ssh_url(s: &str) -> Option<SshTarget> {
    if parse_git_url(s).is_err() {
        return None;
    }
    if let Some(rest) = s.strip_prefix("ssh://") {
        let (authority, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let (user, hostport) = match authority.rsplit_once('@') {
            Some((u, h)) => (Some(u.to_string()), h),
            None => (None, authority),
        };
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) => (h, Some(p.parse::<u16>().ok()?)),
            None => (hostport, None),
        };
        if host.is_empty() {
            return None;
        }
        return Some(SshTarget {
            user,
            host: host.to_string(),
            port,
            path: path.to_string(),
            scp: false,
        });
    }
    // scp-style: the regex in parse_git_url guarantees both separators.
    let (user, rest) = s.split_once('@')?;
    let (host, path) = rest.split_once(':')?;
    Some(SshTarget {
        user: Some(user.to_string()),
        host: host.to_string(),
        port: None,
        path: path.to_string(),
        scp: true,
    })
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
    ///
    /// This is a *second*, independently-built `GIT_CONFIG_*` set, and
    /// `GIT_CONFIG_COUNT` is one global slot per process: it does not merge
    /// with an inherited set, it replaces index 0 and drops everything the
    /// other set had beyond its own count. Nothing can enforce "the two never
    /// meet in one child" — inheritance makes meeting the default — so the
    /// meeting is *reported* instead: a silently ignored per-URL credential
    /// looks exactly like one that was never assigned (t-51e53d5a3f64).
    pub fn as_env_pairs(&self) -> Vec<(String, String)> {
        let mut vars = self.vars.clone();
        if self.disable_helpers {
            vars.extend([
                (gitconfig::COUNT.into(), "1".into()),
                (gitconfig::key_var(0), "credential.helper".into()),
                (gitconfig::value_var(0), String::new()),
            ]);
            // Reported through the shared rule, so "is anything actually
            // lost?" is answered in one place: only a *longer* inherited set
            // loses entries here, and warning on the mere presence of one
            // would fire on every ordinary child and teach the reader to
            // ignore the line.
            let inherited = std::env::var(gitconfig::COUNT).ok();
            if let Some((inherited, _)) = gitconfig::collision(inherited.as_deref(), &vars) {
                tracing::warn!(
                    inherited = %inherited,
                    "a longer GIT_CONFIG_* set is being inherited under a credential's helper-disable set (count 1); its entries from index 1 on stop being read and whatever credential they carried is silently gone"
                );
            }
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
/// ssh repos cannot be scoped per URL through `GIT_SSH_COMMAND` — it is one
/// process-global env var — so they are scoped through a *generated
/// ssh_config* instead ([`gitcred::ensure_workspace_ssh_config`]): one `Host`
/// block per repo host naming that repo's own key, and
/// `GIT_SSH_COMMAND = ssh -F <that file>`. Any number of keys therefore
/// coexist, and a host no repo names is left to the human's and the
/// system's own ssh config rather than forced onto a workspace key.
///
/// Repos that agree on endpoint *and* key share one block. When a hostname
/// ends up carrying more than one block, **every** repo on that hostname is
/// moved to an `aciddog-<ws>-<repo>` alias — see [`ssh_blocks`] for why none
/// may keep the bare hostname — each with a `url.<alias url>.insteadOf` git
/// config rewrite. A hostname with a single block keeps its literal name and
/// needs no rewrite, which is the overwhelmingly common case.
pub fn workspace_cred_env(
    gitcred_dir: &Path,
    workspace_id: &str,
    repos: &[RepoDef],
) -> Vec<(String, String)> {
    let mut https: Vec<(String, String)> = Vec::new();
    // One entry per usable ssh repo, in workspace.wcl order. Blocks can only
    // be decided once every repo has been seen (a collision late in the list
    // retroactively aliases the first repo on that host), so this pass only
    // collects.
    let mut ssh: Vec<(&RepoDef, SshTarget, PathBuf)> = Vec::new();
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
                // The path is quoted into both GIT_SSH_COMMAND (shell-ish)
                // and the config file (ssh_config quoting), so neither quote
                // may appear in it.
                if key.contains('\'') || key.contains('"') {
                    tracing::warn!(repo = %repo.name, credential = %cred_name, "credential path contains a quote; skipping");
                    continue;
                }
                let Some(target) = parse_ssh_url(&repo.url) else {
                    tracing::warn!(repo = %repo.name, credential = %cred_name, "ssh credential on a non-ssh url; skipping");
                    continue;
                };
                ssh.push((repo, target, cred.secret_path.clone()));
            }
        }
    }
    let (hosts, mut rewrites) = ssh_blocks(workspace_id, &ssh);
    // Write the config before emitting anything that depends on it: if the
    // write fails, the rewrites would point at aliases nothing resolves, so
    // they are dropped along with GIT_SSH_COMMAND and the session falls back
    // to ambient ssh. Never fatal — an agent that starts beats one that
    // doesn't.
    let mut ssh_command = None;
    if !hosts.is_empty() {
        match gitcred::ensure_workspace_ssh_config(gitcred_dir, workspace_id, &hosts) {
            Ok(path) => {
                let path = path.display().to_string();
                if path.contains('\'') {
                    tracing::warn!(workspace = %workspace_id, "ssh config path contains a quote; skipping ssh credentials");
                    rewrites.clear();
                } else {
                    ssh_command = Some(format!("ssh -F '{path}'"));
                }
            }
            Err(e) => {
                tracing::warn!(workspace = %workspace_id, "could not write the workspace ssh config: {e:?}");
                rewrites.clear();
            }
        }
    }
    let mut env = gitcred::git_config_env(gitcred_dir, &https, WORKSPACE_VAR_PREFIX, &rewrites);
    if let Some(command) = ssh_command {
        env.push(("GIT_SSH_COMMAND".into(), command));
    }
    env
}

/// Group the workspace's ssh repos into `Host` blocks, aliasing where a
/// hostname is contested, and return the blocks plus the URL rewrites that
/// point each aliased repo at its block.
///
/// Repos agreeing on `(user, host, port)` *and* key share one block. Two
/// rules then decide the block names, and both are about what ssh actually
/// does with a config file rather than what the file looks like:
///
/// 1. A `Host` pattern matches on the **hostname alone**, and ssh *merges*
///    two blocks sharing a name — first value wins per keyword, except
///    `IdentityFile`, which is a list and appends. So blocks differing only
///    in user or port still cannot share a name: the second would drag its
///    `Port` onto the first repo and offer both keys to both.
/// 2. When a hostname carries more than one block, **none** of them may keep
///    the bare hostname — every repo on it is aliased. Leaving one plain
///    `Host <hostname>` block behind is not enough, because a system config
///    using `Match final` (Red Hat family ships one: `50-redhat.conf` opens
///    with `Match final all`, and this project's own container is Fedora)
///    makes ssh parse the whole configuration a **second** time with
///    `HostName` already resolved — on that pass `Host <hostname>` matches a
///    connection that began as an alias and appends its `IdentityFile`. With
///    nothing named after the real host, the second pass matches nothing and
///    the isolation holds. A hostname carrying a *single* block is safe: it
///    merely re-matches itself and ssh dedupes.
///
/// So aliases stay confined to genuinely contested hostnames, and the
/// common one-repo-per-host case keeps its literal name and no rewrite.
fn ssh_blocks(
    workspace_id: &str,
    entries: &[(&RepoDef, SshTarget, PathBuf)],
) -> (Vec<gitcred::SshHost>, Vec<(String, String)>) {
    let mut hosts: Vec<gitcred::SshHost> = Vec::new();
    // Per block: the repo that introduced it (names its alias, so the name
    // is stable against reordering later repos) and, per entry, its block.
    let mut owner: Vec<&str> = Vec::new();
    let mut block_of: Vec<usize> = Vec::new();
    for (repo, target, key) in entries {
        let found = hosts.iter().position(|h| {
            h.host == target.host
                && h.user.as_deref() == target.user.as_deref()
                && h.port == target.port
                && h.key == *key
        });
        block_of.push(found.unwrap_or_else(|| {
            hosts.push(gitcred::SshHost {
                alias: None,
                user: target.user.clone(),
                host: target.host.clone(),
                port: target.port,
                key: key.clone(),
            });
            owner.push(&repo.name);
            hosts.len() - 1
        }));
    }
    let contested: Vec<bool> = {
        let mut per_host: HashMap<&str, usize> = HashMap::new();
        for h in &hosts {
            *per_host.entry(h.host.as_str()).or_default() += 1;
        }
        hosts
            .iter()
            .map(|h| per_host[h.host.as_str()] > 1)
            .collect()
    };
    for (i, host) in hosts.iter_mut().enumerate() {
        if contested[i] {
            host.alias = Some(format!(
                "aciddog-{workspace_id}-{}",
                sanitize_alias(owner[i])
            ));
        }
    }
    // Every repo whose block is aliased needs its URL pointed there —
    // including the one that introduced the block, and including repos that
    // merely reuse it. Emitted in workspace.wcl order.
    let mut rewrites = Vec::new();
    for ((repo, target, _), &block) in entries.iter().zip(&block_of) {
        if let Some(alias) = &hosts[block].alias {
            rewrites.push((
                format!("url.{}.insteadOf", target.with_host(alias)),
                repo.url.clone(),
            ));
        }
    }
    (hosts, rewrites)
}

/// A repo name reduced to what an ssh_config `Host` alias may contain. The
/// cap matches [`validate_name`]'s own 64, so a valid repo name — already
/// kebab-case, and unique within its workspace — survives intact and two
/// repos can never sanitize to the same alias.
fn sanitize_alias(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(64)
        .collect()
}

impl CredEnv {
    /// This credential as [`crate::git`] sees it. The env pairs travel as
    /// they are; `disable_helpers` — the one part that cannot ride in env,
    /// because git only reads `-c` before the subcommand — becomes the
    /// module's own [`Cred::without_helpers`], which is the single spelling
    /// of it now rather than the two that used to disagree here and in
    /// [`CredEnv::as_env_pairs`].
    fn as_cred(&self) -> Cred<'_> {
        let cred = Cred::env(&self.vars);
        if self.disable_helpers {
            cred.without_helpers()
        } else {
            cred
        }
    }
}

/// The credential for a repo that may not have one. `None` means ambient
/// auth — the machine's ssh-agent and configured helpers — which is what a
/// public repo and a repo with no `credential` block both want.
fn cred_of(cred: Option<&CredEnv>) -> Cred<'_> {
    cred.map_or(Cred::AMBIENT, CredEnv::as_cred)
}

/// The leash for the operations that talk to a remote. Local ops keep
/// [`crate::git::FAST_TIMEOUT`], which is the default on every handle.
fn slow(cfg: &crate::config::Config) -> Duration {
    Duration::from_secs(cfg.pkg_timeout_secs.max(30))
}

/* ----------------------------- git helpers ------------------------------- */

/// The repo's default branch (main/master/trunk), local information only.
pub(crate) async fn default_branch(dir: &Path) -> Result<String, GitError> {
    let git = Git::at(dir);
    if let Ok(head) = git.run(Op::OriginHead).await {
        if let Some(branch) = head.out.strip_prefix("origin/") {
            return Ok(branch.to_string());
        }
    }
    for cand in ["main", "master", "trunk"] {
        let remote = format!("refs/remotes/origin/{cand}");
        if git.probe(Op::RefExists(&remote)).await? {
            return Ok(cand.to_string());
        }
    }
    for cand in ["main", "master", "trunk"] {
        let local = format!("refs/heads/{cand}");
        if git.probe(Op::RefExists(&local)).await? {
            return Ok(cand.to_string());
        }
    }
    // Last resort: whatever the main checkout has checked out.
    git.run(Op::HeadBranch)
        .await
        .map(|head| head.out)
        .map_err(|_| GitError::CliFailed("cannot determine the default branch".into()))
}

/// Idempotently exclude `/.tree/` from git status via the common-dir's
/// info/exclude (a worktree's `.git` is a file; the common dir is shared).
async fn ensure_tree_excluded(dir: &Path) -> Result<(), GitError> {
    let common = Git::at(dir).run(Op::CommonDir).await?.out;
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

    // Name allocation and the block write are one unit: the name is chosen by
    // reading the repo list, so choosing it outside the write's parse means a
    // concurrent add can take the name in between. Both now happen inside the
    // one `mutate` — which is also why the requested/derived split moved in
    // here rather than staying above (#39). The clone itself runs afterwards
    // (long) holding only the per-repo lock.
    let requested = match &req.name {
        Some(n) => Some(
            validate_name(n.trim())
                .map_err(|_| ApiError::bad_request("invalid repo name"))?
                .to_string(),
        ),
        None => None,
    };
    let (stored, name) = {
        let root = root.clone();
        let url = url.clone();
        let credential = credential.clone();
        crate::routes::save_defs(&state, &req.workspace_id, "save repo", move |ws| {
            let name = match requested {
                Some(n) => {
                    if ws.repos.iter().any(|r| r.name == n) {
                        anyhow::bail!("a repo named \"{n}\" already exists");
                    }
                    if root.join(&n).exists() {
                        anyhow::bail!("directory \"{n}\" already exists in the workspace");
                    }
                    n
                }
                None => {
                    let stem = derive_name(&url);
                    let mut name = stem.clone();
                    let mut suffix = 2;
                    while ws.repos.iter().any(|r| r.name == name) || root.join(&name).exists() {
                        name = format!("{stem}-{suffix}");
                        suffix += 1;
                    }
                    name
                }
            };
            workspace_store::upsert_repo(
                ws,
                RepoDef {
                    name: name.clone(),
                    url,
                    credential,
                },
            )?;
            Ok(name)
        })
        .await?
    };
    // The snapshot republish is deliberately deferred to the end of the
    // handler: the block is written but the checkout does not exist yet, and a
    // failed clone below rolls the block back. Publishing a repo the sidebar
    // would offer and `workspace_git_env` would name, only to withdraw it a
    // second later, is worse than publishing once, when it is real.

    let dir = root.join(&name);
    let _repo = state.git_locks.repo(&dir);
    let _repo = _repo.lock().await;
    // The clone runs in the workspace root — the only operation whose handle
    // names a directory that is not yet a repo.
    let cloned = Git::at(&root)
        .cred(cred_of(cred.as_ref()))
        .timeout(slow(&state.cfg))
        .run(Op::Clone {
            url: &url,
            into: &name,
        })
        .await;
    if let Err(e) = cloned {
        // Roll back: drop the wcl block and any partial checkout. Nothing was
        // published, so there is nothing to un-publish.
        let _ = std::fs::remove_dir_all(&dir);
        let root = root.clone();
        let name = name.clone();
        let _ = tokio::task::spawn_blocking(move || {
            workspace_store::mutate(&root, |ws| workspace_store::delete_repo(ws, &name))
        })
        .await;
        return Err(GitError::from(e).into());
    }
    // Best-effort: make origin/HEAD exist (default-branch detection) and hide
    // .tree from status. Neither failing should fail the add — hence `probe`,
    // whose answer is a bool nobody reads, on the fast leash: the remote just
    // served a clone, so it is reachable or the add already failed.
    let _ = Git::at(&dir)
        .cred(cred_of(cred.as_ref()))
        .probe(Op::SetOriginHead)
        .await;
    if let Err(e) = ensure_tree_excluded(&dir).await {
        tracing::warn!(repo = %name, "failed to write .tree exclude: {e:?}");
    }
    state
        .sessions
        .publish_workspace_defs(&req.workspace_id, &stored, "repos_changed");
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
    // The one parse this handler makes that `save_defs` does not, and it is
    // kept deliberately: removing a repo that was never declared is a **404**,
    // and the store's own "no repo named …" reaches a caller as the seam's
    // uniform 400. It also has to be answered before the running-sessions
    // guard below, which is the check that must not be skipped.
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
    let name = req.name.clone();
    let (stored, ()) =
        crate::routes::save_defs(&state, &req.workspace_id, "remove repo", move |ws| {
            workspace_store::delete_repo(ws, &name)
        })
        .await?;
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
    state
        .sessions
        .publish_workspace_defs(&req.workspace_id, &stored, "repos_changed");
    let repositories: Vec<String> = stored.repos.iter().map(|r| r.name.clone()).collect();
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

    let listed = Git::at(&dir)
        .run(Op::Worktrees)
        .await
        .map_err(GitError::from)?
        .out;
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
    let git = Git::at(&entry.path);
    let dirty = !git.run(Op::Status).await?.out.is_empty();
    // Ahead/behind vs upstream when set, else vs origin/<default>, else null.
    let (mut ahead, mut behind, mut base) = (None, None, "default");
    let candidate = if git.probe(Op::UpstreamRef).await? {
        base = "upstream";
        Some("@{upstream}...HEAD".to_string())
    } else {
        let remote_default = format!("refs/remotes/origin/{default}");
        if git.probe(Op::RefExists(&remote_default)).await? {
            Some(format!("origin/{default}...HEAD"))
        } else {
            None
        }
    };
    if let Some(range) = candidate {
        if let Ok(counts) = git.run(Op::CountAheadBehind(&range)).await {
            let mut parts = counts.out.split_whitespace();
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
    // git writes a fetch's "From <url> / * branch …" summary to stderr, so
    // that stream is this handler's output rather than its error channel —
    // which is why this used to read the raw `Output` and build its own
    // `CliFailed`, and so was the one fetch in the bridge that could never
    // report a refused credential as anything but a 500.
    let done = Git::at(&dir)
        .cred(cred_of(cred.as_ref()))
        .timeout(slow(&state.cfg))
        .run(Op::Fetch { prune: true })
        .await
        .map_err(GitError::from)?;
    Ok(Json(json!({ "output": done.log })))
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
    Git::at(&dir)
        .cred(cred_of(cred.as_ref()))
        .timeout(slow(&state.cfg))
        .run(Op::Fetch { prune: false })
        .await
        .map_err(GitError::from)?;
    // Fast-forward only — the main checkout is the agents' shared base and
    // must never grow merge commits from the UI. The merge itself is local,
    // so it drops back to the fast leash and needs no credential.
    let git = Git::at(&dir);
    let target = if git.probe(Op::UpstreamRef).await.map_err(GitError::from)? {
        "@{upstream}".to_string()
    } else {
        format!("origin/{}", default_branch(&dir).await?)
    };
    let merged = git
        .run(Op::FastForward(&target))
        .await
        .map_err(GitError::from)?;
    Ok(Json(json!({ "output": merged.out })))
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

/// Where a named worktree lives inside a repo checkout. The single spelling
/// of `.tree/<name>`, so the resolvers, the creator and the spawn-directory
/// tests can never disagree about it.
pub(crate) fn worktree_path(repo_dir: &Path, name: &str) -> PathBuf {
    repo_dir.join(".tree").join(name)
}

/// Shared by the handler and agent spawn (`new_worktree`): create
/// `<repo>/.tree/<name>` on branch `<name>` (reusing the branch if it already
/// exists, else branching off the default branch). Caller holds the repo lock.
pub(crate) async fn create_worktree(dir: &Path, name: &str) -> Result<PathBuf, GitError> {
    validate_name(name)
        .map_err(|_| GitError::InvalidInput("worktree name must be a kebab-case slug".into()))?;
    let target = worktree_path(dir, name);
    if target.exists() {
        return Err(GitError::InvalidInput(format!(
            "worktree \"{name}\" already exists"
        )));
    }
    ensure_tree_excluded(dir).await?;
    let rel = format!(".tree/{name}");
    let branch_ref = format!("refs/heads/{name}");
    let git = Git::at(dir);
    // The start point only exists in the create case, and it has to outlive
    // the `Branch` that borrows it — hence the `Option` rather than an `if`.
    let start = if git.probe(Op::RefExists(&branch_ref)).await? {
        None
    } else {
        Some(default_branch(dir).await?)
    };
    let branch = match &start {
        Some(start) => Branch::New { name, start },
        None => Branch::Existing(name),
    };
    git.run(Op::AddWorktree { rel: &rel, branch }).await?;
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
    let target = worktree_path(&dir, &req.name);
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
    let git = Git::at(&dir);
    git.run(Op::RemoveWorktree {
        rel: &rel,
        force: req.force,
    })
    .await
    .map_err(GitError::from)?;
    // Merged-only branch cleanup (`DeleteBranch` is `-d`, never `-D`).
    // Refusing is an answer, not a fault — git declines an unmerged branch and
    // the caller is told, so this is a `probe` and its failure is reported
    // rather than raised.
    let mut branch_deleted = false;
    if req.delete_branch {
        branch_deleted = git
            .probe(Op::DeleteBranch(&req.name))
            .await
            .unwrap_or(false);
    }
    Ok(Json(
        json!({ "removed": req.name, "branch_deleted": branch_deleted }),
    ))
}

/* ----------------------- orphan ticket-worktree sweep --------------------- */

/// How often the background sweeper reconciles `.tree/*` against the board.
/// An orphan lives for hours before anyone notices one; nothing here is
/// urgent, and a slow tick keeps the blast radius of a bug small.
const SWEEP_INTERVAL: Duration = Duration::from_secs(600);

/// Ticket worktrees are named after the task id — `t-` plus 12 hex digits —
/// and **only** those may ever be reaped. Two things live in `.tree/` that
/// this rule spares: hand-made worktrees ([`create_worktree`] accepts any
/// kebab-case slug, so `feat-x` is legal), and `forge`, which is not a
/// worktree of this repo at all but a separate clone of another repository
/// that happens to sit inside `.tree/` and never appears in
/// `git worktree list`.
fn is_ticket_worktree(name: &str) -> bool {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^t-[0-9a-f]{12}$").unwrap())
        .is_match(name)
}

/// The deterministic title a report card for `name` carries. Built from the
/// worktree name and the repo alone — never a timestamp, never the refusal
/// reason — because this string *is* the dedupe key: the sweep runs every ten
/// minutes and a marker that varies between ticks files a fresh card each
/// time.
fn orphan_card_title(name: &str, repo: &str) -> String {
    format!("orphan worktree {name} needs manual cleanup ({repo})")
}

/// The board rows the sweep reads: which tickets are alive, and which cards
/// already cover an orphan.
#[derive(Debug, Clone)]
pub(crate) struct TaskRow {
    pub id: String,
    pub title: String,
    pub worktree: Option<String>,
}

/// The board side of the sweep. Behind a trait so every decision below —
/// including "have I already filed a card for this?" — is testable without a
/// running task daemon.
pub(crate) trait SweepBoard {
    /// Every task the daemon knows about. `Err` means the daemon could not be
    /// reached, which the sweep must read as "reap nothing" (see
    /// [`sweep_repo`]).
    ///
    /// Deliberately unscoped rather than filtered to one board: a workspace
    /// can carry extra boards beside its default one, task ids are globally
    /// unique, and a worktree belonging to a live card on a sibling board
    /// would look orphaned to a board-scoped list.
    fn list_tasks(&self) -> impl std::future::Future<Output = Result<Vec<TaskRow>, String>> + Send;

    /// File a report card for an orphan too dangerous to reap; returns its id.
    fn create_card(
        &self,
        title: &str,
        description: &str,
    ) -> impl std::future::Future<Output = Result<String, String>> + Send;
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Reaped {
    pub name: String,
    pub branch: Option<String>,
    pub head: String,
    pub branch_deleted: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct UnsafeOrphan {
    pub name: String,
    pub branch: Option<String>,
    pub head: String,
    /// Why reaping it would have destroyed work.
    pub reason: String,
    /// The board card covering it — one this sweep filed, or one that already
    /// existed. `None` when no card could be created.
    pub card: Option<String>,
    /// False when `card` names a card that was already there.
    pub card_created: bool,
}

#[derive(Debug, Clone, serde::Serialize)]
pub struct Skipped {
    pub name: String,
    pub reason: String,
}

/// Everything one sweep of one repo did and everything it refused to do.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SweepReport {
    pub repo: String,
    pub dry_run: bool,
    pub reaped: Vec<Reaped>,
    #[serde(rename = "unsafe")]
    pub unsafe_: Vec<UnsafeOrphan>,
    pub skipped: Vec<Skipped>,
}

impl SweepReport {
    fn new(repo: &str, dry_run: bool) -> Self {
        SweepReport {
            repo: repo.to_string(),
            dry_run,
            reaped: Vec::new(),
            unsafe_: Vec::new(),
            skipped: Vec::new(),
        }
    }

    /// Nothing was reaped and nothing needs a human. `skipped` is ignored: it
    /// lists every live ticket's worktree, so it is never empty in practice
    /// and a tick that only skipped is exactly the boring case the background
    /// loop must stay silent about.
    pub fn is_noop(&self) -> bool {
        self.reaped.is_empty() && self.unsafe_.is_empty()
    }

    pub fn summary(&self) -> String {
        format!(
            "reaped {}, unsafe {}, skipped {}",
            self.reaped.len(),
            self.unsafe_.len(),
            self.skipped.len()
        )
    }
}

/// One `.tree/*` entry the sweep has to make up its mind about.
struct Candidate {
    name: String,
    path: PathBuf,
    /// `None` for a stray directory git does not know about.
    entry: Option<WorktreeEntry>,
}

/// A ref naming the default branch that actually resolves: the local branch
/// when it exists, else the remote-tracking one. A repo cloned without ever
/// checking out `main` has only the latter, and `merge-base --is-ancestor`
/// against a name nothing resolves fails closed as "not merged" — which would
/// report every clean orphan as unsafe.
async fn default_ref(dir: &Path, default: &str) -> Result<String, GitError> {
    for candidate in [
        format!("refs/heads/{default}"),
        format!("refs/remotes/origin/{default}"),
    ] {
        if Git::at(dir).probe(Op::RefExists(&candidate)).await? {
            return Ok(candidate);
        }
    }
    Err(GitError::CliFailed(format!(
        "the default branch '{default}' resolves to no ref"
    )))
}

/// The `.tree/*` entries whose names are ticket ids, from both directions:
/// what `git worktree list` registers, and what is on disk. The second catches
/// a half-finished `worktree remove` — a directory with no branch and no
/// status, which therefore cannot satisfy the merged/clean conditions and is
/// reported rather than deleted.
async fn sweep_candidates(dir: &Path) -> Result<(Vec<Candidate>, Vec<Skipped>), GitError> {
    let listed = Git::at(dir).run(Op::Worktrees).await?.out;
    let tree_base = std::fs::canonicalize(dir.join(".tree")).ok();
    let mut candidates: Vec<Candidate> = Vec::new();
    let mut skipped: Vec<Skipped> = Vec::new();
    // Skip index 0: `git worktree list` always leads with the main checkout,
    // which is never under `.tree/` anyway.
    for entry in parse_worktree_list(&listed).into_iter().skip(1) {
        let path = std::fs::canonicalize(&entry.path).unwrap_or_else(|_| entry.path.clone());
        if path.parent() != tree_base.as_deref() {
            continue;
        }
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            continue;
        };
        if !is_ticket_worktree(&name) {
            skipped.push(Skipped {
                name,
                reason: "not a ticket worktree name".into(),
            });
            continue;
        }
        candidates.push(Candidate {
            name,
            path,
            entry: Some(entry),
        });
    }
    if let Some(tree_base) = &tree_base {
        let mut strays: Vec<Candidate> = Vec::new();
        for dirent in std::fs::read_dir(tree_base).into_iter().flatten().flatten() {
            let name = dirent.file_name().to_string_lossy().into_owned();
            // Non-ticket names are not merely left unreaped, they are not even
            // inspected: `.tree/forge` is another repository's clone.
            if !is_ticket_worktree(&name) || candidates.iter().any(|c| c.name == name) {
                continue;
            }
            if !dirent.path().is_dir() {
                continue;
            }
            strays.push(Candidate {
                name,
                path: dirent.path(),
                entry: None,
            });
        }
        strays.sort_by(|a, b| a.name.cmp(&b.name));
        candidates.extend(strays);
    }
    Ok((candidates, skipped))
}

/// Reconcile `<repo>/.tree/t-*` against the live task list and reap only what
/// is provably safe: the directory is ticket-named, no task claims it, its
/// branch is an ancestor of the default branch, and its working tree is
/// clean. Anything that fails one of the last two is an *unsafe orphan* —
/// left completely alone and reported to a human, because reaping it would
/// destroy unmerged or uncommitted work.
///
/// `busy` is the set of directories an agent session is running in (plus this
/// process's own cwd). A worktree containing one is skipped even when all
/// four conditions hold.
///
/// The caller holds the per-repo lock.
pub(crate) async fn sweep_repo<B: SweepBoard>(
    board: &B,
    repo: &str,
    dir: &Path,
    busy: &[PathBuf],
    dry_run: bool,
) -> Result<SweepReport, GitError> {
    // Daemon down means every ticket looks gone. "Cannot enumerate tasks" is
    // therefore "reap nothing", never "reap everything".
    let tasks = board.list_tasks().await.map_err(|e| {
        GitError::Conflict(format!(
            "cannot enumerate tasks ({e}); reaping nothing in '{repo}'"
        ))
    })?;
    let live: std::collections::HashSet<&str> = tasks
        .iter()
        .flat_map(|t| [Some(t.id.as_str()), t.worktree.as_deref()])
        .flatten()
        .collect();

    let default = default_branch(dir).await?;
    let default_ref = default_ref(dir, &default).await?;
    let (candidates, skipped) = sweep_candidates(dir).await?;
    let mut report = SweepReport::new(repo, dry_run);
    report.skipped = skipped;

    let mut reaped_any = false;
    for candidate in candidates {
        let Candidate { name, path, entry } = candidate;
        if live.contains(name.as_str()) {
            report.skipped.push(Skipped {
                name,
                reason: "a live ticket claims it".into(),
            });
            continue;
        }
        if busy.iter().any(|cwd| cwd.starts_with(&path)) {
            report.skipped.push(Skipped {
                name,
                reason: "an agent session is running in it".into(),
            });
            continue;
        }
        let (branch, head) = match &entry {
            Some(entry) => (entry.branch.clone(), entry.head.clone()),
            None => (None, String::new()),
        };
        let refusal = match &entry {
            None => Some("not a registered worktree — a previous removal left the directory behind, so there is no branch or status to prove it safe".to_string()),
            Some(_) => match &branch {
                None => Some("detached HEAD, so there is no branch to prove merged".to_string()),
                // Every branch here fails closed: a check that cannot be run
                // is a refusal, not a pass, and it refuses this one candidate
                // rather than aborting the sweep — a single corrupt checkout
                // must not stop the others from being reconciled.
                Some(branch) => match Git::at(&path).run(Op::Status).await {
                    Err(e) => Some(format!("its working tree status could not be read ({e:?})")),
                    Ok(status) if !status.out.is_empty() => {
                        Some("uncommitted changes in the working tree".to_string())
                    }
                    Ok(_) => match Git::at(dir).probe(Op::IsAncestor { branch, onto: &default_ref }).await {
                        Err(e) => Some(format!("whether it is merged could not be established ({e:?})")),
                        Ok(false) => Some(format!("commits on '{branch}' that are not in '{default}'")),
                        Ok(true) => None,
                    },
                },
            },
        };
        if let Some(reason) = refusal {
            tracing::warn!(
                repo,
                worktree = %name,
                branch = ?branch,
                head = %head,
                "orphan ticket worktree refused: {reason}"
            );
            report.unsafe_.push(
                report_unsafe_orphan(
                    board,
                    repo,
                    dir,
                    &name,
                    &path,
                    branch,
                    head,
                    reason,
                    &default_ref,
                    &tasks,
                    dry_run,
                )
                .await,
            );
            continue;
        }
        if dry_run {
            report.reaped.push(Reaped {
                name,
                branch,
                head,
                branch_deleted: false,
            });
            continue;
        }
        let rel = format!(".tree/{name}");
        if let Err(e) = Git::at(dir)
            .run(Op::RemoveWorktree {
                rel: &rel,
                force: false,
            })
            .await
        {
            // A concurrent create/delete, or the tree turning dirty between
            // the check and the removal. Never fatal for the whole sweep.
            tracing::warn!(repo, worktree = %name, "could not remove orphan worktree: {e:?}");
            report.skipped.push(Skipped {
                name,
                reason: format!("removal failed: {e:?}"),
            });
            continue;
        }
        let branch_deleted = match &branch {
            // Merged-only; never -D. The ancestor check above is what makes
            // this succeed, so a failure here means the state moved.
            Some(branch) => Git::at(dir)
                .probe(Op::DeleteBranch(branch))
                .await
                .unwrap_or(false),
            None => false,
        };
        reaped_any = true;
        tracing::info!(
            repo,
            worktree = %name,
            branch = ?branch,
            head = %head,
            branch_deleted,
            "reaped an orphan ticket worktree: its ticket is gone, its branch is merged and its tree was clean"
        );
        report.reaped.push(Reaped {
            name,
            branch,
            head,
            branch_deleted,
        });
    }
    if reaped_any {
        let _ = Git::at(dir).run(Op::PruneWorktrees).await;
    }
    Ok(report)
}

/// Warn about an unsafe orphan and make sure exactly one board card covers
/// it. Dedupe is re-derived from the board on every tick with no local state,
/// so it survives a bridge restart and a container swap — and a card a human
/// closed *without* fixing the worktree is never recreated, because the check
/// spans every column, Done included.
#[allow(clippy::too_many_arguments)]
async fn report_unsafe_orphan<B: SweepBoard>(
    board: &B,
    repo: &str,
    dir: &Path,
    name: &str,
    path: &Path,
    branch: Option<String>,
    head: String,
    reason: String,
    default_ref: &str,
    tasks: &[TaskRow],
    dry_run: bool,
) -> UnsafeOrphan {
    let title = orphan_card_title(name, repo);
    let mut orphan = UnsafeOrphan {
        name: name.to_string(),
        branch: branch.clone(),
        head: head.clone(),
        reason: reason.clone(),
        card: None,
        card_created: false,
    };
    if let Some(existing) = tasks.iter().find(|t| t.title.contains(&title)) {
        tracing::warn!(
            repo,
            worktree = %name,
            card = %existing.id,
            "orphan worktree already has a board card; not filing another"
        );
        orphan.card = Some(existing.id.clone());
        return orphan;
    }
    if dry_run {
        return orphan;
    }
    let description = orphan_card_description(
        repo,
        dir,
        name,
        path,
        branch.as_deref(),
        &head,
        &reason,
        default_ref,
    )
    .await;
    match board.create_card(&title, &description).await {
        Ok(id) => {
            tracing::info!(repo, worktree = %name, card = %id, "filed a board card for an unsafe orphan worktree");
            orphan.card = Some(id);
            orphan.card_created = true;
        }
        // Reporting must never gate reaping, and the next tick retries.
        Err(e) => {
            tracing::warn!(repo, worktree = %name, "could not file a card for the orphan worktree: {e}")
        }
    }
    orphan
}

/// The evidence a human needs to resolve an orphan without re-deriving any of
/// it, plus the commands for both outcomes.
#[allow(clippy::too_many_arguments)]
async fn orphan_card_description(
    repo: &str,
    dir: &Path,
    name: &str,
    path: &Path,
    branch: Option<&str>,
    head: &str,
    reason: &str,
    default_ref: &str,
) -> String {
    let or_empty = |s: String| {
        if s.is_empty() {
            "(empty)".to_string()
        } else {
            s
        }
    };
    let status = or_empty(
        Git::at(path)
            .run(Op::Status)
            .await
            .map(|done| done.out)
            .unwrap_or_else(|e| format!("(unavailable: {e:?})")),
    );
    // With no branch there is nothing to diff against the default, and
    // nothing to delete either — the two sections below say so rather than
    // printing a command a human would paste and watch fail.
    let (unmerged, keep, discard_branch) = match branch {
        Some(branch) => {
            let range = format!("{default_ref}..{branch}");
            let log = or_empty(
                Git::at(dir)
                    .run(Op::Log(&range))
                    .await
                    .map(|done| done.out)
                    .unwrap_or_else(|e| format!("(unavailable: {e:?})")),
            );
            (
                format!("`git log --oneline {range}`:\n\n```\n{log}\n```"),
                format!(
                    "# keep the work — read it, then merge or cherry-pick what matters\n\
                     git -C {} log -p {range}\n\n",
                    dir.display()
                ),
                format!("git -C {} branch -D {branch}\n", dir.display()),
            )
        }
        None => (
            "It has no branch, so there is nothing to compare against the default branch."
                .to_string(),
            String::new(),
            String::new(),
        ),
    };
    format!(
        "The bridge's orphan-worktree sweep found `{path}` on disk with no task \
         `{name}` on any board, and refused to reap it: {reason}.\n\n\
         Reaping it would have destroyed work, so nothing was touched — a human \
         has to decide which way it goes.\n\n\
         - repo: `{repo}`\n\
         - worktree: `{path}`\n\
         - branch: `{branch}`\n\
         - tip: `{head}`\n\n\
         `git status --porcelain` in the worktree:\n\n```\n{status}\n```\n\n\
         {unmerged}\n\n\
         Resolve it either way from the repo's main checkout:\n\n\
         ```bash\n\
         {keep}\
         # or discard it, once you are sure there is nothing to keep\n\
         git -C {repo_dir} worktree remove --force -- .tree/{name}\n\
         {discard_branch}\
         git -C {repo_dir} worktree prune\n\
         ```\n\n\
         Close this card once the checkout is gone. The sweep re-derives its \
         dedupe from the board on every run and will not file this again while \
         a card titled `{title}` exists in any column, Done included — so \
         closing it *without* removing the worktree means the orphan is never \
         reported again.",
        path = path.display(),
        branch = branch.unwrap_or("(none)"),
        head = if head.is_empty() { "(unknown)" } else { head },
        repo_dir = dir.display(),
        title = orphan_card_title(name, repo),
    )
}

/// The `task.list` params the sweep enumerates live tickets with. Its own
/// function so the flag is testable without a daemon — see
/// [`TaskdBoard::list_tasks`] for why losing it destroys work.
fn sweep_task_list_params() -> Value {
    json!({"include_archived": true})
}

/// [`SweepBoard`] over the real task daemon.
struct TaskdBoard<'a> {
    sock: &'a Path,
    /// Where a report card is filed. The board id *is* the workspace id — the
    /// same identity `repository.reconcile` already uses.
    board: &'a str,
    repo: &'a str,
}

impl SweepBoard for TaskdBoard<'_> {
    async fn list_tasks(&self) -> Result<Vec<TaskRow>, String> {
        // `include_archived` is load-bearing, not decoration: `task.list`
        // excludes archived cards by default, and every `.tree/t-*` this list
        // does not name is an orphan candidate — a merged branch and a clean
        // tree then get the worktree removed and the branch deleted. Drop the
        // flag and archiving a Done card silently makes its checkout reapable
        // on the next sweep tick. An archived card is filed away, not gone:
        // it keeps its worktree reservation.
        let value = crate::taskman::call(self.sock, "task.list", sweep_task_list_params())
            .await
            .map_err(|e| format!("{e:?}"))?;
        let tasks = value["tasks"]
            .as_array()
            .ok_or_else(|| "task.list returned no tasks array".to_string())?;
        Ok(tasks
            .iter()
            .map(|t| TaskRow {
                id: t["id"].as_str().unwrap_or_default().to_string(),
                title: t["title"].as_str().unwrap_or_default().to_string(),
                worktree: t["worktree"].as_str().map(str::to_string),
            })
            .collect())
    }

    async fn create_card(&self, title: &str, description: &str) -> Result<String, String> {
        let params = orphan_card_params(self.board, self.repo, title, description);
        let value = crate::taskman::call(self.sock, "task.create", params)
            .await
            .map_err(|e| format!("{e:?}"))?;
        Ok(value["task"]["id"].as_str().unwrap_or_default().to_string())
    }
}

/// The `task.create` params a report card is filed with.
///
/// `column` is passed explicitly rather than left to default to the board's
/// leftmost: this card exists *because* a human has to look at it, and a
/// column that binds an agent (Ready binds `aciddog-triage`) would dispatch
/// one the moment the card was born. `tags` is deliberately absent — the
/// daemon rejects a tag that does not already exist on the board, and dedupe
/// hangs off the title, never a tag. Setting `repository` makes the daemon
/// reserve the *new* card its own worktree; that is expected and is not the
/// orphan's.
fn orphan_card_params(board: &str, repo: &str, title: &str, description: &str) -> Value {
    json!({
        "board": board,
        "column": "Backlog",
        "title": title,
        "description": description,
        "repository": repo,
    })
}

/// Directories the sweep must not touch: every agent session's cwd in the
/// workspace, plus this process's own.
///
/// Fails closed, like every other check in the sweep: an enumeration that
/// cannot run is *not* an empty list. This guard is the only thing between a
/// running agent and its checkout, so refusing the sweep is the safe
/// reading — the same one `worktree_delete_handler` takes when
/// [`sessions_under`] fails.
async fn busy_dirs(state: &AppState, workspace_id: &str) -> Result<Vec<PathBuf>, ApiError> {
    let mut dirs: Vec<PathBuf> = crate::routes::runner_sessions(state, workspace_id)
        .await?
        .iter()
        .filter_map(|s| std::fs::canonicalize(&s.cwd).ok())
        .collect();
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd);
    }
    Ok(dirs)
}

/// Reconcile one repo's ticket worktrees against the live task list. The
/// single decision point behind the endpoint, the CLI and the background
/// loop, so all three can never disagree about what is safe to remove.
pub(crate) async fn sweep_orphan_worktrees(
    state: &AppState,
    workspace_id: &str,
    repo: &str,
    dry_run: bool,
) -> Result<SweepReport, ApiError> {
    let root = workspace_root(state, workspace_id)?;
    find_repo(&root, repo)?;
    let dir = repo_dir(state, &root, repo)?;
    // Enumerating sessions shells out, so do it before taking the lock.
    let busy = busy_dirs(state, workspace_id).await?;
    let board = TaskdBoard {
        sock: &state.cfg.taskd_sock,
        board: workspace_id,
        repo,
    };
    let _repo = state.git_locks.repo(&dir);
    let _repo = _repo.lock().await;
    Ok(sweep_repo(&board, repo, &dir, &busy, dry_run).await?)
}

#[derive(Deserialize)]
pub struct WorktreeSweepReq {
    workspace_id: String,
    repo: String,
    #[serde(default)]
    dry_run: bool,
}

pub async fn worktree_sweep_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<WorktreeSweepReq>,
) -> Result<Json<Value>, ApiError> {
    let report = sweep_orphan_worktrees(&state, &req.workspace_id, &req.repo, req.dry_run).await?;
    Ok(Json(serde_json::to_value(report).unwrap_or_default()))
}

/// The automatic converger: the reviewer removing its own worktree is still
/// the desired behaviour, and this is the floor under it. Sleeps *before* the
/// first run so a bridge restart never races the workspace load or a
/// self-update flip, and stays completely silent on a tick that did nothing —
/// it runs 144 times a day.
pub fn spawn_orphan_sweeper(state: AppState) {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(SWEEP_INTERVAL).await;
            sweep_tick(&state).await;
        }
    });
}

async fn sweep_tick(state: &AppState) {
    // A container swap is no time to be deleting checkouts, and a daemon we
    // cannot reach makes every ticket look gone.
    if state.updates.is_draining() || !*state.taskd_available.borrow() {
        return;
    }
    let workspaces: Vec<(String, PathBuf)> = state
        .sessions
        .snapshot()
        .workspaces
        .iter()
        .map(|w| (w.id.clone(), PathBuf::from(&w.root)))
        .collect();
    for (workspace_id, root) in workspaces {
        if !root.join("workspace.wcl").is_file() {
            continue;
        }
        let repos = {
            let root = root.clone();
            match tokio::task::spawn_blocking(move || workspace_store::read(&root)).await {
                Ok(Ok(stored)) => stored.repos,
                Ok(Err(error)) => {
                    tracing::warn!(workspace = %workspace_id, "worktree sweep: read workspace.wcl: {error:#}");
                    continue;
                }
                Err(error) => {
                    tracing::warn!(workspace = %workspace_id, "worktree sweep: {error}");
                    continue;
                }
            }
        };
        for repo in repos {
            match sweep_orphan_worktrees(state, &workspace_id, &repo.name, false).await {
                Ok(report) if report.is_noop() => {}
                Ok(report) => tracing::info!(
                    workspace = %workspace_id,
                    repo = %repo.name,
                    "orphan worktree sweep: {}",
                    report.summary()
                ),
                Err(error) => tracing::warn!(
                    workspace = %workspace_id,
                    repo = %repo.name,
                    "orphan worktree sweep failed: {error:?}"
                ),
            }
        }
    }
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
            let target = worktree_path(&dir, wt);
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
    let target = worktree_path(&dir, ticket);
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
    use std::os::unix::fs::PermissionsExt;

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
            "ws1",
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
        assert!(workspace_cred_env(
            tmp.path(),
            "ws1",
            &[repo("plain", "https://x.example/p", None)]
        )
        .is_empty());
    }

    #[test]
    fn ssh_urls_split_into_user_host_port() {
        let t = parse_ssh_url("ssh://git@host.example/p.git").unwrap();
        assert_eq!(t.user.as_deref(), Some("git"));
        assert_eq!(t.host, "host.example");
        assert_eq!(t.port, None);
        assert_eq!(t.with_host("alias"), "ssh://git@alias/p.git");

        let t = parse_ssh_url("ssh://git@host.example:2222/p.git").unwrap();
        assert_eq!(t.port, Some(2222));
        assert_eq!(t.with_host("alias"), "ssh://git@alias:2222/p.git");

        // No user, no path.
        let t = parse_ssh_url("ssh://host.example").unwrap();
        assert_eq!(t.user, None);
        assert_eq!(t.host, "host.example");
        assert_eq!(t.with_host("alias"), "ssh://alias");

        // scp-style keeps its shape when rewritten onto an alias.
        let t = parse_ssh_url("git@github.com:you/core.git").unwrap();
        assert_eq!(t.user.as_deref(), Some("git"));
        assert_eq!(t.host, "github.com");
        assert_eq!(t.port, None);
        assert_eq!(
            t.with_host("aciddog-ws1-core"),
            "git@aciddog-ws1-core:you/core.git"
        );

        // Not an ssh host.
        assert!(parse_ssh_url("https://github.com/you/core.git").is_none());
        assert!(parse_ssh_url("/local/path").is_none());
        assert!(parse_ssh_url("not a url").is_none());
        assert!(parse_ssh_url("").is_none());
    }

    #[test]
    fn workspace_cred_env_uses_ssh_command_for_key_credentials() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "key", "ssh_key", None, "PEMDATA\n");
        let env = workspace_cred_env(
            tmp.path(),
            "ws1",
            &[repo(
                "core",
                "ssh://git@github.com/you/core.git",
                Some("key"),
            )],
        );
        let cfg = tmp.path().join("ssh/ws1.config");
        assert_eq!(
            get(&env, "GIT_SSH_COMMAND").unwrap(),
            format!("ssh -F '{}'", cfg.display())
        );
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("Host github.com\n"));
        assert!(text.contains(&format!(
            "IdentityFile \"{}\"",
            tmp.path().join("key/secret").display()
        )));
        assert!(text.contains("IdentitiesOnly yes"));
        assert!(text.contains("BatchMode yes"));
        assert!(text.contains("StrictHostKeyChecking accept-new"));
        // One host, one key: a plain block, no alias and no URL rewriting, so
        // `git remote -v` and error messages stay literal.
        assert!(!text.contains("aciddog-ws1"));
        assert!(get(&env, "GIT_CONFIG_COUNT").is_none());
        // The key is used from its 0600 store path — never copied into env
        // or into the generated file.
        assert!(env.iter().all(|(_, v)| !v.contains("PEMDATA")));
        assert!(!text.contains("PEMDATA"));
    }

    /// Replaces `workspace_cred_env_keeps_the_first_of_two_ssh_keys`, which
    /// asserted the limitation this ticket removes: a second repo on a
    /// different ssh key used to be dropped with a warning.
    #[test]
    fn workspace_cred_env_gives_every_ssh_host_its_own_key() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "key-a", "ssh_key", None, "A\n");
        write_cred(tmp.path(), "key-b", "ssh_key", None, "B\n");
        let env = workspace_cred_env(
            tmp.path(),
            "ws1",
            &[
                repo("first", "ssh://git@github.com/a.git", Some("key-a")),
                repo("second", "ssh://git@gitlab.internal/b.git", Some("key-b")),
                // The same host and the same key again is not a conflict.
                repo("third", "ssh://git@github.com/c.git", Some("key-a")),
            ],
        );
        assert_eq!(
            env.iter().filter(|(k, _)| k == "GIT_SSH_COMMAND").count(),
            1
        );
        let text = std::fs::read_to_string(tmp.path().join("ssh/ws1.config")).unwrap();
        // Both keys are present, each scoped to its own host.
        let key_a = format!("{}", tmp.path().join("key-a/secret").display());
        let key_b = format!("{}", tmp.path().join("key-b/secret").display());
        assert!(text.contains(&format!(
            "Host github.com\n  HostName github.com\n  User git\n  IdentityFile \"{key_a}\""
        )));
        assert!(text.contains(&format!("Host gitlab.internal\n  HostName gitlab.internal\n  User git\n  IdentityFile \"{key_b}\"")));
        // Three repos, two endpoints -> two blocks, no aliases, no rewrites.
        assert_eq!(text.matches("\nHost ").count(), 3); // 2 hosts + `Host *`
        assert!(!text.contains("aciddog-ws1"));
        assert!(get(&env, "GIT_CONFIG_COUNT").is_none());
    }

    #[test]
    fn workspace_cred_env_aliases_a_second_key_on_the_same_host() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "key-a", "ssh_key", None, "A\n");
        write_cred(tmp.path(), "key-b", "ssh_key", None, "B\n");
        let env = workspace_cred_env(
            tmp.path(),
            "ws1",
            &[
                repo("first", "git@github.com:o/a.git", Some("key-a")),
                repo("second", "git@github.com:o/b.git", Some("key-b")),
                // A third repo on the alias' key reuses that block, and gets
                // its own rewrite so its URL resolves there too.
                repo("third", "git@github.com:o/c.git", Some("key-b")),
            ],
        );
        let text = std::fs::read_to_string(tmp.path().join("ssh/ws1.config")).unwrap();
        let key_a = format!("{}", tmp.path().join("key-a/secret").display());
        let key_b = format!("{}", tmp.path().join("key-b/secret").display());
        // github.com is contested, so NOTHING is named after it — the first
        // repo is aliased too. A block keeping the bare hostname would be
        // re-matched under a `Match final` system config and would append its
        // key to the other alias (see gitrepo::ssh_blocks).
        assert!(!text.contains("\nHost github.com\n"));
        assert!(text.contains(&format!(
            "\nHost aciddog-ws1-first\n  HostName github.com\n  User git\n  IdentityFile \"{key_a}\""
        )));
        assert!(text.contains(&format!(
            "\nHost aciddog-ws1-second\n  HostName github.com\n  User git\n  IdentityFile \"{key_b}\""
        )));
        assert_eq!(text.matches("\nHost ").count(), 3); // 2 blocks + `Host *`

        // The rewrites ride in the same GIT_CONFIG_* set the https helpers
        // would use — that counter is one global slot per process — and come
        // in workspace.wcl order, one per repo including the block's owner.
        assert_eq!(get(&env, "GIT_CONFIG_COUNT").unwrap(), "3");
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_0").unwrap(),
            "url.git@aciddog-ws1-first:o/a.git.insteadOf"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_VALUE_0").unwrap(),
            "git@github.com:o/a.git"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_1").unwrap(),
            "url.git@aciddog-ws1-second:o/b.git.insteadOf"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_VALUE_1").unwrap(),
            "git@github.com:o/b.git"
        );
        // The third repo shares the second's block, so it is rewritten onto
        // that same alias rather than getting a block of its own.
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_2").unwrap(),
            "url.git@aciddog-ws1-second:o/c.git.insteadOf"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_VALUE_2").unwrap(),
            "git@github.com:o/c.git"
        );
    }

    /// An ssh_config `Host` pattern matches on the HOSTNAME alone, and ssh
    /// *merges* two blocks that share a name — first value wins per keyword,
    /// except `IdentityFile`, which is a list and appends. So a repo that
    /// differs from an existing block only in its port or its user still
    /// needs its own alias: emitting a second `Host <same name>` block would
    /// leak that block's Port onto the first repo and offer both keys to
    /// both. And once a hostname is contested, *neither* repo may keep the
    /// bare name — a `Match final` system config re-matches it against the
    /// alias' resolved HostName. These assert both halves.
    #[test]
    fn workspace_cred_env_aliases_a_same_host_repo_differing_only_in_port() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "key-a", "ssh_key", None, "A\n");
        // One key, two URLs for the same hostname on different ports.
        let env = workspace_cred_env(
            tmp.path(),
            "ws1",
            &[
                repo("first", "git@h.example:o/a.git", Some("key-a")),
                repo("second", "ssh://git@h.example:2222/o/b.git", Some("key-a")),
            ],
        );
        let text = std::fs::read_to_string(tmp.path().join("ssh/ws1.config")).unwrap();
        // Two blocks, DISTINCT names, and nothing named after the real host.
        assert_eq!(text.matches("\nHost ").count(), 3); // 2 blocks + `Host *`
        assert!(!text.contains("\nHost h.example\n"));
        assert!(text.contains("\nHost aciddog-ws1-first\n  HostName h.example\n  User git\n"));
        assert!(text.contains(
            "\nHost aciddog-ws1-second\n  HostName h.example\n  User git\n  Port 2222\n"
        ));
        // The scp-style repo's block carries no Port, so it keeps ssh's
        // default 22 rather than being dragged to the other repo's server.
        let first_block = text
            .split("\nHost ")
            .find(|b| b.starts_with("aciddog-ws1-first\n"))
            .unwrap();
        assert!(!first_block.contains("Port"), "{first_block}");
        // Both repos are rewritten, in workspace.wcl order.
        assert_eq!(get(&env, "GIT_CONFIG_COUNT").unwrap(), "2");
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_0").unwrap(),
            "url.git@aciddog-ws1-first:o/a.git.insteadOf"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_VALUE_0").unwrap(),
            "git@h.example:o/a.git"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_1").unwrap(),
            "url.ssh://git@aciddog-ws1-second:2222/o/b.git.insteadOf"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_VALUE_1").unwrap(),
            "ssh://git@h.example:2222/o/b.git"
        );
    }

    #[test]
    fn workspace_cred_env_aliases_a_same_host_repo_differing_only_in_user() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "key-a", "ssh_key", None, "A\n");
        let env = workspace_cred_env(
            tmp.path(),
            "ws1",
            &[
                repo("first", "git@h.example:o/a.git", Some("key-a")),
                repo("second", "deploy@h.example:o/b.git", Some("key-a")),
            ],
        );
        let text = std::fs::read_to_string(tmp.path().join("ssh/ws1.config")).unwrap();
        assert_eq!(text.matches("\nHost ").count(), 3); // 2 blocks + `Host *`
        assert!(!text.contains("\nHost h.example\n"));
        assert!(text.contains("\nHost aciddog-ws1-first\n  HostName h.example\n  User git\n"));
        assert!(text.contains("\nHost aciddog-ws1-second\n  HostName h.example\n  User deploy\n"));
        assert_eq!(get(&env, "GIT_CONFIG_COUNT").unwrap(), "2");
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_0").unwrap(),
            "url.git@aciddog-ws1-first:o/a.git.insteadOf"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_1").unwrap(),
            "url.deploy@aciddog-ws1-second:o/b.git.insteadOf"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_VALUE_1").unwrap(),
            "deploy@h.example:o/b.git"
        );
    }

    /// The same server written two ways — an easy thing for a user to do —
    /// must not produce two blocks of the same name either.
    #[test]
    fn workspace_cred_env_aliases_the_same_host_spelled_two_ways() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "key-a", "ssh_key", None, "A\n");
        write_cred(tmp.path(), "key-b", "ssh_key", None, "B\n");
        let env = workspace_cred_env(
            tmp.path(),
            "ws1",
            &[
                repo("first", "git@github.com:o/a.git", Some("key-a")),
                repo("second", "ssh://git@github.com:22/o/b.git", Some("key-b")),
            ],
        );
        let text = std::fs::read_to_string(tmp.path().join("ssh/ws1.config")).unwrap();
        assert!(!text.contains("\nHost github.com\n"));
        assert_eq!(text.matches("\nHost ").count(), 3);
        assert!(text.contains("\nHost aciddog-ws1-first\n  HostName github.com\n"));
        assert!(text.contains("\nHost aciddog-ws1-second\n  HostName github.com\n"));
        assert_eq!(get(&env, "GIT_CONFIG_COUNT").unwrap(), "2");
    }

    /// End to end, on the file `workspace_cred_env` really writes: ask the
    /// real `ssh` what each repo resolves to. This is the guard that would
    /// have caught the `Match final` leak — on the Red Hat family (this
    /// project's own container is Fedora) `/etc/ssh/ssh_config.d/50-redhat.
    /// conf` opens with `Match final all`, which makes ssh re-parse the whole
    /// configuration with `HostName` resolved, so a block named after a real
    /// host matches connections that began at an alias and APPENDS its key.
    /// The leaked key lands second, so only counting `identityfile` sees it.
    /// Skips only when `ssh` is absent; a config ssh rejects fails the test.
    #[test]
    fn ssh_resolves_each_repo_to_exactly_its_own_key() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "key-a", "ssh_key", None, "A\n");
        write_cred(tmp.path(), "key-b", "ssh_key", None, "B\n");
        let env = workspace_cred_env(
            tmp.path(),
            "ws1",
            &[
                // Contested hostname: three blocks, all aliased.
                repo("first", "git@h.example:o/a.git", Some("key-a")),
                repo("second", "ssh://git@h.example:2222/o/b.git", Some("key-a")),
                repo("third", "deploy@h.example:o/c.git", Some("key-b")),
                // Uncontested: keeps its literal name and no rewrite.
                repo("solo", "git@solo.example:o/d.git", Some("key-b")),
            ],
        );
        let cfg = tmp.path().join("ssh/ws1.config");
        assert_eq!(
            get(&env, "GIT_SSH_COMMAND").unwrap(),
            format!("ssh -F '{}'", cfg.display())
        );
        let home = tmp.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        let resolve = |host: &str| -> Option<Vec<String>> {
            let out = match std::process::Command::new("ssh")
                .arg("-F")
                .arg(&cfg)
                .args(["-G", host])
                .env("HOME", &home)
                .stdin(std::process::Stdio::null())
                .output()
            {
                Ok(out) => out,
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
        let Some(first) = resolve("aciddog-ws1-first") else {
            return; // no ssh on PATH
        };
        let keys = |lines: &[String]| -> Vec<String> {
            lines
                .iter()
                .filter_map(|l| l.strip_prefix("identityfile ").map(str::to_string))
                .collect()
        };
        let field = |lines: &[String], k: &str| {
            lines
                .iter()
                .find_map(|l| l.strip_prefix(&format!("{k} ")).map(str::to_string))
        };
        let key_a = tmp.path().join("key-a/secret").display().to_string();
        let key_b = tmp.path().join("key-b/secret").display().to_string();

        // Every repo gets EXACTLY its own key — never a second one appended.
        assert_eq!(keys(&first), vec![key_a.clone()], "{first:?}");
        assert_eq!(field(&first, "hostname").as_deref(), Some("h.example"));
        assert_eq!(field(&first, "port").as_deref(), Some("22"));

        let second = resolve("aciddog-ws1-second").unwrap();
        assert_eq!(keys(&second), vec![key_a.clone()], "{second:?}");
        assert_eq!(field(&second, "port").as_deref(), Some("2222"));

        let third = resolve("aciddog-ws1-third").unwrap();
        assert_eq!(keys(&third), vec![key_b.clone()], "{third:?}");
        assert_eq!(field(&third, "user").as_deref(), Some("deploy"));

        // The uncontested host keeps its literal name and is equally isolated
        // (its block simply re-matches itself on the second pass; ssh dedupes).
        let solo = resolve("solo.example").unwrap();
        assert_eq!(keys(&solo), vec![key_b], "{solo:?}");

        // And nothing is named after the contested host at all, so the second
        // pass has nothing to re-match.
        let text = std::fs::read_to_string(&cfg).unwrap();
        assert!(!text.contains("\nHost h.example\n"));
    }

    #[test]
    fn workspace_cred_env_mixes_https_and_ssh_in_one_config_set() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "gh", "github_token", None, "tok-123\n");
        write_cred(tmp.path(), "key-a", "ssh_key", None, "A\n");
        write_cred(tmp.path(), "key-b", "ssh_key", None, "B\n");
        let env = workspace_cred_env(
            tmp.path(),
            "ws1",
            &[
                repo("web", "https://github.com/you/web.git", Some("gh")),
                repo("first", "git@github.com:o/a.git", Some("key-a")),
                repo("second", "git@github.com:o/b.git", Some("key-b")),
            ],
        );
        // One set: two helper entries for the https repo, then both rewrites
        // (github.com is contested, so both ssh repos are aliased).
        assert_eq!(
            env.iter().filter(|(k, _)| k == "GIT_CONFIG_COUNT").count(),
            1
        );
        assert_eq!(get(&env, "GIT_CONFIG_COUNT").unwrap(), "4");
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_0").unwrap(),
            "credential.https://github.com/you/web.git.helper"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_2").unwrap(),
            "url.git@aciddog-ws1-first:o/a.git.insteadOf"
        );
        assert_eq!(
            get(&env, "GIT_CONFIG_KEY_3").unwrap(),
            "url.git@aciddog-ws1-second:o/b.git.insteadOf"
        );
        assert_eq!(get(&env, "ACIDDOG_WS_GIT_PASS_0").unwrap(), "tok-123");
        assert!(get(&env, "GIT_SSH_COMMAND").is_some());
    }

    #[test]
    fn workspace_cred_env_writes_no_ssh_config_without_an_ssh_credential() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "gh", "github_token", None, "tok");
        let env = workspace_cred_env(
            tmp.path(),
            "ws1",
            &[
                repo("web", "https://github.com/you/web.git", Some("gh")),
                repo("plain", "git@github.com:o/plain.git", None),
            ],
        );
        assert!(get(&env, "GIT_SSH_COMMAND").is_none());
        assert!(!tmp.path().join("ssh/ws1.config").exists());
    }

    #[test]
    fn workspace_cred_env_skips_an_ssh_credential_it_cannot_use() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "key-a", "ssh_key", None, "A\n");
        let env = workspace_cred_env(
            tmp.path(),
            "ws1",
            &[
                // An ssh key on an https remote can't authenticate anything.
                repo("wrong", "https://github.com/you/wrong.git", Some("key-a")),
                repo("gone", "git@github.com:o/gone.git", Some("missing")),
                repo("core", "git@github.com:o/core.git", Some("key-a")),
            ],
        );
        // The two unusable repos are skipped; the good one still gets its key.
        let text = std::fs::read_to_string(tmp.path().join("ssh/ws1.config")).unwrap();
        assert_eq!(text.matches("\nHost ").count(), 2); // github.com + `Host *`
        assert!(text.contains(&format!(
            "IdentityFile \"{}\"",
            tmp.path().join("key-a/secret").display()
        )));
        assert!(get(&env, "GIT_SSH_COMMAND").is_some());
        assert!(get(&env, "GIT_CONFIG_COUNT").is_none());
    }

    #[test]
    fn workspace_cred_env_survives_a_missing_credential() {
        let tmp = tempfile::tempdir().unwrap();
        write_cred(tmp.path(), "gh", "github_token", None, "tok");
        // A repo naming a credential that isn't in the store must not stop
        // the others — an agent with partial credentials still starts.
        let env = workspace_cred_env(
            tmp.path(),
            "ws1",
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
            "ws1",
            &[repo("core", "https://github.com/you/core.git", Some("gh"))]
        )
        .is_empty());
    }

    /// Classification itself lives in [`crate::git`] and is asserted there
    /// against the marker list. What is *this* file's to prove is the last
    /// hop: a refused clone reaches the API as a 400 carrying the hint rather
    /// than a 5xx that reads like an outage — end to end, through a real git
    /// whose transport denies it, because that path had no test at all while
    /// the pure function did.
    #[tokio::test]
    async fn access_failures_classify_as_invalid_input_with_hint() {
        let temp = tempfile::tempdir().unwrap();
        // A stand-in for `ssh` that refuses the way a wrong key does. No
        // network: git never resolves the host, it only runs this.
        let ssh = temp.path().join("deny.sh");
        std::fs::write(
            &ssh,
            "#!/bin/sh\necho 'git@github.com: Permission denied (publickey).' >&2\nexit 255\n",
        )
        .unwrap();
        std::fs::set_permissions(&ssh, std::fs::Permissions::from_mode(0o700)).unwrap();
        let vars = vec![("GIT_SSH_COMMAND".to_string(), ssh.display().to_string())];

        let denied: GitError = Git::at(temp.path())
            .cred(
                CredEnv {
                    vars,
                    disable_helpers: true,
                }
                .as_cred(),
            )
            .run(Op::Clone {
                url: "ssh://git@nowhere.invalid/x.git",
                into: "c",
            })
            .await
            .unwrap_err()
            .into();
        match denied {
            GitError::InvalidInput(m) => {
                assert!(m.contains("refused access"), "{m}");
                assert!(m.contains("credential"), "{m}");
            }
            other => panic!("expected InvalidInput, got {other:?}"),
        }
        // And the other three readings of a git failure keep their status
        // codes: a refusal and a spawn error are the server's, a timeout is
        // its own.
        use crate::git::Failure;
        assert!(matches!(
            GitError::from(Failure::Refused("git clone failed: corrupt".into())),
            GitError::CliFailed(_)
        ));
        assert!(matches!(
            GitError::from(Failure::Timeout("git fetch timed out".into())),
            GitError::Timeout(_)
        ));
        assert!(matches!(
            GitError::from(Failure::Spawn("no such file".into())),
            GitError::Io(_)
        ));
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

    /// Fixture git, through the same guard production git goes through. Not
    /// belt and braces: these helpers are why a truncated `GIT_CONFIG_*` set
    /// in the *test runner's own* environment reddened 18 suites and read as a
    /// code regression, which is half of what sent t-51e53d5a3f64's triage the
    /// wrong way. A test that fails because of the shell it was started from
    /// is a test that lies.
    async fn sh_git_out(dir: &Path, args: &[&str]) -> std::process::Output {
        let mut cmd = tokio::process::Command::new("git");
        cmd.arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t");
        crate::gitcred::seal(cmd, "fixture git")
            .spawn_with(|mut cmd| async move { cmd.output().await })
            .await
            .unwrap()
    }

    async fn sh_git(dir: &Path, args: &[&str]) {
        let out = sh_git_out(dir, args).await;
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

    /// The bridge's *own* git — every clone, fetch, pull, push, status and
    /// worktree op goes through [`crate::git`] — must survive a malformed
    /// `GIT_CONFIG_*` set as surely as an agent's does. This is the one
    /// surface the triage could never rule out, because the bridge's own
    /// environ is root-only and was never readable (t-51e53d5a3f64), and
    /// nothing on this path clears the set: `CredEnv::vars` carries no
    /// `GIT_CONFIG_*` of its own, so whatever the process inherited is what
    /// git would parse.
    #[tokio::test]
    async fn git_repo_repairs_a_truncated_git_config_set() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("r");
        fixture_repo(&repo).await;

        // Over-declared count with no pairs behind it: fatal to git as it
        // stands, whatever else the environment holds.
        let cred = CredEnv {
            vars: vec![(gitconfig::COUNT.to_string(), "20".to_string())],
            disable_helpers: false,
        };
        let done = Git::at(&repo)
            .cred(cred.as_cred())
            .run(Op::CommonDir)
            .await
            .expect("git refused the repaired set");
        assert!(done.out.contains(".git"), "{done:?}");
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
        let head = Git::at(&wt).run(Op::HeadBranch).await.unwrap();
        assert_eq!(head.out, "feat-x");
        // .tree is excluded from status in the main checkout.
        let status = Git::at(&repo).run(Op::Status).await.unwrap();
        assert!(status.out.is_empty(), "status not clean: {}", status.out);
        // Exclude write is idempotent.
        ensure_tree_excluded(&repo).await.unwrap();
        let exclude = std::fs::read_to_string(repo.join(".git/info/exclude")).unwrap_or_default();
        assert_eq!(exclude.matches("/.tree/").count(), 1);

        // Duplicate name refused; listing sees both checkouts.
        assert!(create_worktree(&repo, "feat-x").await.is_err());
        let listed = Git::at(&repo).run(Op::Worktrees).await.unwrap();
        assert_eq!(parse_worktree_list(&listed.out).len(), 2);

        // Remove, then the branch survives (delete_branch is a separate step).
        Git::at(&repo)
            .run(Op::RemoveWorktree {
                rel: ".tree/feat-x",
                force: false,
            })
            .await
            .unwrap();
        assert!(!wt.exists());
        assert!(Git::at(&repo)
            .probe(Op::RefExists("refs/heads/feat-x"))
            .await
            .unwrap());
    }

    /* ----- orphan ticket-worktree sweep ----- */

    /// Ticket-shaped worktree names for the fixtures. Real ids are 12 hex
    /// digits; these are too, so `is_ticket_worktree` treats them exactly as
    /// it treats a live one.
    const ORPHAN: &str = "t-0123456789ab";
    const ORPHAN_2: &str = "t-ba9876543210";

    /// A board that behaves like the daemon in the one way that matters for
    /// dedupe: a card it creates is visible to the *next* `list_tasks`.
    #[derive(Default)]
    struct FakeBoard {
        /// (row, column) — the column is never read by the sweep, which is
        /// the point of the "moved to Done" leg of the flood test.
        rows: std::sync::Mutex<Vec<(TaskRow, String)>>,
        fail_list: bool,
        fail_create: bool,
        creates: std::sync::Mutex<u32>,
        descriptions: std::sync::Mutex<Vec<String>>,
    }

    impl FakeBoard {
        fn with_tasks(names: &[&str]) -> Self {
            let board = FakeBoard::default();
            for name in names {
                board.rows.lock().unwrap().push((
                    TaskRow {
                        id: (*name).to_string(),
                        title: format!("some work on {name}"),
                        worktree: Some((*name).to_string()),
                    },
                    "Ready".to_string(),
                ));
            }
            board
        }

        /// The rows `task.list {include_archived: true}` returns for cards that
        /// have been archived: still present, still claiming their worktree.
        /// The sweep reads the same three fields either way — being handed the
        /// row at all is the guarantee.
        fn with_archived_tasks(names: &[&str]) -> Self {
            let board = FakeBoard::with_tasks(names);
            board.move_all_to("Done");
            board
        }

        fn cards(&self) -> Vec<String> {
            self.rows
                .lock()
                .unwrap()
                .iter()
                .filter(|(t, _)| t.title.starts_with("orphan worktree "))
                .map(|(t, _)| t.title.clone())
                .collect()
        }

        fn move_all_to(&self, column: &str) {
            for (_, col) in self.rows.lock().unwrap().iter_mut() {
                *col = column.to_string();
            }
        }
    }

    impl SweepBoard for FakeBoard {
        async fn list_tasks(&self) -> Result<Vec<TaskRow>, String> {
            if self.fail_list {
                return Err("connection refused".into());
            }
            Ok(self
                .rows
                .lock()
                .unwrap()
                .iter()
                .map(|(t, _)| t.clone())
                .collect())
        }

        async fn create_card(&self, title: &str, description: &str) -> Result<String, String> {
            if self.fail_create {
                return Err("no column 'Backlog'".into());
            }
            self.descriptions
                .lock()
                .unwrap()
                .push(description.to_string());
            let mut rows = self.rows.lock().unwrap();
            let id = format!("t-cccccccccc{:02x}", rows.len());
            rows.push((
                TaskRow {
                    id: id.clone(),
                    title: title.to_string(),
                    worktree: None,
                },
                "Backlog".to_string(),
            ));
            *self.creates.lock().unwrap() += 1;
            Ok(id)
        }
    }

    /// A repo with `.tree/<name>` present, branched off main and clean.
    async fn fixture_with_worktree(temp: &Path, name: &str) -> PathBuf {
        let repo = temp.join("r");
        if !repo.exists() {
            fixture_repo(&repo).await;
        }
        create_worktree(&repo, name).await.unwrap();
        repo
    }

    fn worktree_exists(repo: &Path, name: &str) -> bool {
        worktree_path(repo, name).is_dir()
    }

    async fn branch_exists(repo: &Path, name: &str) -> bool {
        let branch = format!("refs/heads/{name}");
        Git::at(repo).probe(Op::RefExists(&branch)).await.unwrap()
    }

    #[tokio::test]
    async fn sweep_reaps_a_clean_merged_orphan() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        let board = FakeBoard::default();

        let report = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();

        assert_eq!(report.reaped.len(), 1, "{report:?}");
        assert_eq!(report.reaped[0].name, ORPHAN);
        assert!(report.reaped[0].branch_deleted);
        assert!(report.unsafe_.is_empty());
        assert!(!worktree_exists(&repo, ORPHAN));
        assert!(!branch_exists(&repo, ORPHAN).await);
        let listed = Git::at(&repo).run(Op::Worktrees).await.unwrap().out;
        assert!(!listed.contains(ORPHAN), "still listed: {listed}");
        assert_eq!(board.cards(), Vec::<String>::new());
        // Idempotent: a second sweep finds nothing left to do.
        let again = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();
        assert!(again.is_noop(), "{again:?}");
    }

    /// An archived card is filed off the board, not gone: it keeps its
    /// worktree reservation, so the sweep must leave its checkout alone. The
    /// two halves of that guarantee: the sweep treats every row it is handed
    /// as a live claim (here an archived one), and the real board asks for the
    /// archived rows in the first place. Without the flag `task.list` hides
    /// them and a merged, clean archived worktree is reaped within a tick.
    #[tokio::test]
    async fn sweep_leaves_an_archived_cards_worktree_alone() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        let board = FakeBoard::with_archived_tasks(&[ORPHAN]);

        let report = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();

        assert!(report.reaped.is_empty(), "{report:?}");
        assert!(report.unsafe_.is_empty(), "{report:?}");
        assert!(
            report
                .skipped
                .iter()
                .any(|s| s.name == ORPHAN && s.reason.contains("live ticket")),
            "{report:?}"
        );
        assert!(worktree_exists(&repo, ORPHAN));
        assert!(branch_exists(&repo, ORPHAN).await);
        assert_eq!(board.cards(), Vec::<String>::new(), "nothing to report");

        assert_eq!(
            sweep_task_list_params()["include_archived"],
            serde_json::json!(true),
            "the sweep must ask the daemon for archived cards too"
        );
    }

    #[tokio::test]
    async fn sweep_refuses_a_dirty_orphan() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        std::fs::write(worktree_path(&repo, ORPHAN).join("scratch.txt"), "wip\n").unwrap();
        let board = FakeBoard::default();

        let report = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();

        assert!(report.reaped.is_empty(), "{report:?}");
        assert_eq!(report.unsafe_.len(), 1);
        assert!(report.unsafe_[0].reason.contains("uncommitted"));
        assert!(worktree_exists(&repo, ORPHAN));
        assert!(branch_exists(&repo, ORPHAN).await);
        assert_eq!(board.cards().len(), 1);
    }

    #[tokio::test]
    async fn a_report_card_carries_the_evidence_a_human_needs() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        std::fs::write(worktree_path(&repo, ORPHAN).join("scratch.txt"), "wip\n").unwrap();
        let board = FakeBoard::default();

        sweep_repo(&board, "r", &repo, &[], false).await.unwrap();

        let descriptions = board.descriptions.lock().unwrap();
        assert_eq!(descriptions.len(), 1);
        let card = &descriptions[0];
        for expected in [
            "uncommitted changes",
            "?? scratch.txt",
            &format!("branch: `{ORPHAN}`"),
            &format!("worktree remove --force -- .tree/{ORPHAN}"),
            &format!("branch -D {ORPHAN}"),
            "worktree prune",
            &orphan_card_title(ORPHAN, "r"),
        ] {
            assert!(card.contains(expected), "missing {expected:?} in:\n{card}");
        }
    }

    #[tokio::test]
    async fn sweep_refuses_an_unmerged_orphan() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        let wt = worktree_path(&repo, ORPHAN);
        std::fs::write(wt.join("feature.txt"), "shipped\n").unwrap();
        sh_git(&wt, &["add", "."]).await;
        sh_git(&wt, &["commit", "-m", "unmerged work"]).await;
        // Fixture git, not a bridge operation: reading a tip and asking
        // whether an object still exists are how this suite proves work
        // survived a refusal, and neither is something the bridge does — so
        // neither is an `Op`.
        let tip = String::from_utf8_lossy(&sh_git_out(&wt, &["rev-parse", "HEAD"]).await.stdout)
            .trim()
            .to_string();
        let board = FakeBoard::default();

        let report = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();

        assert!(report.reaped.is_empty(), "{report:?}");
        assert_eq!(report.unsafe_.len(), 1);
        assert!(report.unsafe_[0].reason.contains("not in 'main'"));
        assert!(worktree_exists(&repo, ORPHAN));
        // The commit is still reachable.
        assert!(sh_git_out(&repo, &["cat-file", "-e", &tip])
            .await
            .status
            .success());
        assert_eq!(board.cards().len(), 1);
    }

    #[tokio::test]
    async fn sweep_reports_a_stray_directory_instead_of_deleting_it() {
        let temp = tempfile::tempdir().unwrap();
        let repo = temp.path().join("r");
        fixture_repo(&repo).await;
        // A half-finished `worktree remove`: the directory outlived the
        // registration, so it has no branch and no status to prove it safe.
        let stray = worktree_path(&repo, ORPHAN);
        std::fs::create_dir_all(&stray).unwrap();
        std::fs::write(stray.join("leftover.txt"), "?\n").unwrap();
        let board = FakeBoard::default();

        let report = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();

        assert!(report.reaped.is_empty(), "{report:?}");
        assert_eq!(report.unsafe_.len(), 1);
        assert!(report.unsafe_[0]
            .reason
            .contains("not a registered worktree"));
        assert!(stray.join("leftover.txt").is_file());
    }

    #[tokio::test]
    async fn sweep_spares_live_tickets_including_done_ones() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        create_worktree(&repo, ORPHAN_2).await.unwrap();
        let board = FakeBoard::with_tasks(&[ORPHAN, ORPHAN_2]);
        // A card in the done column still owns its worktree.
        board.move_all_to("Done");

        let report = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();

        assert!(report.reaped.is_empty(), "{report:?}");
        assert!(report.unsafe_.is_empty());
        assert!(worktree_exists(&repo, ORPHAN));
        assert!(worktree_exists(&repo, ORPHAN_2));
        assert_eq!(
            report
                .skipped
                .iter()
                .filter(|s| s.reason.contains("live ticket"))
                .count(),
            2
        );
    }

    #[tokio::test]
    async fn sweep_spares_non_ticket_names_and_a_nested_clone() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        create_worktree(&repo, "feat-x").await.unwrap();
        // `.tree/forge`: a separate clone of another repository living inside
        // `.tree/`, invisible to `git worktree list`. Walking the directory
        // finds it; only the `t-<12 hex>` name rule spares it.
        let forge = repo.join(".tree").join("forge");
        fixture_repo(&forge).await;
        let board = FakeBoard::default();

        let report = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();

        assert_eq!(report.reaped.len(), 1, "only the orphan: {report:?}");
        assert_eq!(report.reaped[0].name, ORPHAN);
        assert!(worktree_exists(&repo, "feat-x"));
        assert!(branch_exists(&repo, "feat-x").await);
        assert!(forge.join("readme.md").is_file());
        assert!(forge.join(".git").is_dir(), "forge is still a clone");
        assert!(!report.unsafe_.iter().any(|u| u.name == "forge"));
        assert!(report
            .skipped
            .iter()
            .any(|s| s.name == "feat-x" && s.reason.contains("not a ticket worktree name")));
    }

    #[tokio::test]
    async fn sweep_reaps_nothing_when_the_task_daemon_is_unreachable() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        let board = FakeBoard {
            fail_list: true,
            ..Default::default()
        };

        let error = sweep_repo(&board, "r", &repo, &[], false)
            .await
            .unwrap_err();

        match error {
            GitError::Conflict(m) => assert!(m.contains("cannot enumerate tasks"), "{m}"),
            other => panic!("expected Conflict, got {other:?}"),
        }
        assert!(worktree_exists(&repo, ORPHAN));
        assert!(branch_exists(&repo, ORPHAN).await);
        assert_eq!(*board.creates.lock().unwrap(), 0);
    }

    #[tokio::test]
    async fn sweep_spares_a_worktree_an_agent_is_working_in() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        let busy = vec![std::fs::canonicalize(worktree_path(&repo, ORPHAN)).unwrap()];
        let board = FakeBoard::default();

        let report = sweep_repo(&board, "r", &repo, &busy, false).await.unwrap();

        assert!(report.reaped.is_empty(), "{report:?}");
        assert!(report.unsafe_.is_empty());
        assert!(worktree_exists(&repo, ORPHAN));
        assert!(report
            .skipped
            .iter()
            .any(|s| s.name == ORPHAN && s.reason.contains("agent session")));
    }

    /// The single most important property of the whole feature: a fully
    /// automatic ten-minute loop that creates cards must create exactly one.
    #[tokio::test]
    async fn sweep_never_files_a_second_card_for_the_same_orphan() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        std::fs::write(worktree_path(&repo, ORPHAN).join("scratch.txt"), "wip\n").unwrap();
        let board = FakeBoard::default();

        let first = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();
        assert!(first.unsafe_[0].card_created);
        let card = first.unsafe_[0].card.clone().unwrap();

        let second = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();
        assert_eq!(board.cards().len(), 1, "a second card was filed");
        assert!(!second.unsafe_[0].card_created);
        assert_eq!(second.unsafe_[0].card.as_deref(), Some(card.as_str()));

        // A human closed the card without fixing the worktree: still no new
        // card, because dedupe spans every column.
        board.move_all_to("Done");
        let third = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();
        assert_eq!(board.cards().len(), 1, "a card was refiled after Done");
        assert!(!third.unsafe_[0].card_created);
        assert_eq!(third.unsafe_[0].card.as_deref(), Some(card.as_str()));
        assert_eq!(*board.creates.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn a_failing_card_creation_does_not_block_reaping() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        // ORPHAN is clean+merged; ORPHAN_2 is dirty, so it wants a card.
        create_worktree(&repo, ORPHAN_2).await.unwrap();
        std::fs::write(worktree_path(&repo, ORPHAN_2).join("scratch.txt"), "wip\n").unwrap();
        let board = FakeBoard {
            fail_create: true,
            ..Default::default()
        };

        let report = sweep_repo(&board, "r", &repo, &[], false).await.unwrap();

        assert_eq!(report.reaped.len(), 1, "{report:?}");
        assert_eq!(report.reaped[0].name, ORPHAN);
        assert!(!worktree_exists(&repo, ORPHAN));
        assert_eq!(report.unsafe_.len(), 1);
        assert_eq!(report.unsafe_[0].name, ORPHAN_2);
        assert!(report.unsafe_[0].card.is_none());
        assert!(worktree_exists(&repo, ORPHAN_2));
    }

    #[tokio::test]
    async fn a_dry_run_changes_nothing() {
        let temp = tempfile::tempdir().unwrap();
        let repo = fixture_with_worktree(temp.path(), ORPHAN).await;
        create_worktree(&repo, ORPHAN_2).await.unwrap();
        std::fs::write(worktree_path(&repo, ORPHAN_2).join("scratch.txt"), "wip\n").unwrap();
        let board = FakeBoard::default();

        let report = sweep_repo(&board, "r", &repo, &[], true).await.unwrap();

        assert_eq!(report.reaped.len(), 1, "{report:?}");
        assert_eq!(report.reaped[0].name, ORPHAN);
        assert_eq!(report.unsafe_.len(), 1);
        // …and afterwards every worktree, branch and card is as it was.
        assert!(worktree_exists(&repo, ORPHAN));
        assert!(branch_exists(&repo, ORPHAN).await);
        assert!(worktree_exists(&repo, ORPHAN_2));
        assert_eq!(board.cards(), Vec::<String>::new());
        assert_eq!(*board.creates.lock().unwrap(), 0);
    }

    /// A real `AppState` around one workspace holding one repo with one
    /// clean, merged, unclaimed orphan — the worktree a working tick reaps.
    /// Everything about it is reapable, so the only reason it can survive a
    /// tick is a guard. `run_bin` overrides `cfg.aciddog_run_bin`, which is
    /// how a test makes session enumeration fail.
    async fn tick_harness(
        run_bin: Option<&str>,
    ) -> (
        AppState,
        PathBuf,
        tokio::sync::watch::Sender<bool>,
        tempfile::TempDir,
    ) {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut cfg = crate::config::Config::for_tests(&root, None);
        if let Some(bin) = run_bin {
            cfg.aciddog_run_bin = bin.to_string();
        }
        let cfg = Arc::new(cfg);
        std::fs::create_dir_all(&cfg.workspaces_dir).unwrap();
        let bus = forge_server::EventBus::new();
        let (sessions, _exit) = crate::sessions::Sessions::new_with_workspace_base(
            cfg.shell.clone(),
            cfg.scrollback_bytes,
            cfg.home.clone(),
            cfg.fs_root.clone(),
            cfg.aciddog_run_bin.clone(),
            // Never a bare name — PATH resolves it to the real binary.
            "/nonexistent/aciddog-subman".into(),
            cfg.gitcred_dir.clone(),
            bus.clone(),
            cfg.workspaces_dir.clone(),
            false,
        );
        let workspace_id = sessions
            .create_workspace(Some("alpha".into()), None)
            .unwrap();
        let ws_root = sessions.workspace_root(&workspace_id).unwrap();
        let repo = ws_root.join("r");
        fixture_repo(&repo).await;
        create_worktree(&repo, ORPHAN).await.unwrap();
        workspace_store::mutate(&ws_root, |ws| {
            workspace_store::upsert_repo(
                ws,
                RepoDef {
                    name: "r".into(),
                    url: "https://example.com/r.git".into(),
                    credential: None,
                },
            )
        })
        .unwrap();
        sessions.publish_workspace_defs(
            &workspace_id,
            &workspace_store::read(&ws_root).unwrap(),
            "repos_changed",
        );
        let (taskd_tx, taskd_available) = tokio::sync::watch::channel(false);
        let state = AppState {
            cfg: cfg.clone(),
            desktops: crate::desktop::new_tracker(),
            sessions,
            pkg_lock: Arc::new(tokio::sync::Mutex::new(())),
            subman_lock: Arc::new(tokio::sync::Mutex::new(())),
            git_locks: GitLocks::default(),
            taskd_available,
            agent_supervisor: Arc::new(tokio::sync::Mutex::new(Default::default())),
            agent_supervisor_notify: Arc::new(tokio::sync::Notify::new()),
            script_runs: Arc::new(tokio::sync::Mutex::new(Default::default())),
            runner_config_lock: Arc::new(tokio::sync::Mutex::new(())),
            tests: crate::testrunner::TestRuns::new(cfg.clone(), bus.clone()),
            crons: crate::cron::CronRuntime::default(),
            api_tokens: crate::apigrant::ApiTokens::ephemeral(),
            updates: crate::selfupdate::UpdateRuns::new(cfg.clone(), bus.clone()),
            cpu_sampler: crate::overview::CpuTracker::default(),
        };
        (state, repo, taskd_tx, temp)
    }

    #[tokio::test]
    async fn the_background_tick_reaps_nothing_while_draining_or_daemon_down() {
        let (state, repo, taskd_tx, _temp) = tick_harness(None).await;

        // Daemon down: every ticket would look gone.
        sweep_tick(&state).await;
        assert!(worktree_exists(&repo, ORPHAN));

        // Daemon up but a container swap is draining: no time to be deleting
        // checkouts.
        taskd_tx.send(true).unwrap();
        state.updates.set_draining(true);
        sweep_tick(&state).await;
        assert!(worktree_exists(&repo, ORPHAN));

        // Both guards open, but `cfg.taskd_sock` points at nothing, so task
        // enumeration fails — which is still "reap nothing", not
        // "reap everything".
        state.updates.set_draining(false);
        sweep_tick(&state).await;
        assert!(worktree_exists(&repo, ORPHAN));
        assert!(branch_exists(&repo, ORPHAN).await);
    }

    /// The liveness guard is the only thing between a running agent and its
    /// checkout, so an enumeration that cannot run must refuse the sweep — an
    /// empty busy list would read as "nobody is working anywhere".
    #[tokio::test]
    async fn a_session_enumeration_failure_reaps_nothing() {
        let (state, repo, taskd_tx, _temp) = tick_harness(Some("/nonexistent/aciddog-run")).await;
        taskd_tx.send(true).unwrap();
        let workspace_id = state.sessions.snapshot().workspaces[0].id.clone();

        let error = sweep_orphan_worktrees(&state, &workspace_id, "r", false)
            .await
            .unwrap_err();

        assert!(format!("{error:?}").contains("aciddog-run"), "{error:?}");
        assert!(worktree_exists(&repo, ORPHAN));
        assert!(branch_exists(&repo, ORPHAN).await);
        // And the background loop swallows it as a warning rather than
        // reaping blind.
        sweep_tick(&state).await;
        assert!(worktree_exists(&repo, ORPHAN));
        assert!(branch_exists(&repo, ORPHAN).await);
    }

    #[test]
    fn ticket_worktree_names_are_the_only_reapable_shape() {
        assert!(is_ticket_worktree("t-0123456789ab"));
        for bad in [
            "forge",
            "feat-x",
            "t-0123456789AB",
            "t-0123456789a",
            "t-0123456789abc",
            "T-0123456789ab",
            "xt-0123456789ab",
            "t-0123456789ag",
            "",
        ] {
            assert!(!is_ticket_worktree(bad), "{bad}");
        }
    }

    #[test]
    fn a_report_card_lands_in_backlog_with_no_tags() {
        let title = orphan_card_title(ORPHAN, "r");
        let params = orphan_card_params("ws1", "r", &title, "evidence");
        assert_eq!(params["column"], "Backlog");
        // Ready binds the triage agent: a card born there dispatches an agent
        // for work that exists precisely because a human has to look at it.
        assert_ne!(params["column"], "Ready");
        assert!(params.get("tags").is_none(), "tags must stay empty");
        assert_eq!(params["board"], "ws1");
        assert_eq!(params["repository"], "r");
        assert_eq!(params["title"], title);
    }

    #[test]
    fn the_card_title_marker_is_stable_across_ticks() {
        assert_eq!(
            orphan_card_title(ORPHAN, "aciddog"),
            "orphan worktree t-0123456789ab needs manual cleanup (aciddog)"
        );
        // No timestamp, no reason: two ticks must produce the same string or
        // dedupe silently stops working.
        assert_eq!(
            orphan_card_title(ORPHAN, "aciddog"),
            orphan_card_title(ORPHAN, "aciddog")
        );
    }

    #[tokio::test]
    async fn clone_from_local_origin_and_detect_default() {
        let temp = tempfile::tempdir().unwrap();
        let origin = temp.path().join("origin");
        fixture_repo(&origin).await;
        let work = temp.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        let origin_str = origin.display().to_string();
        Git::at(&work)
            .run(Op::Clone {
                url: &origin_str,
                into: "r",
            })
            .await
            .unwrap();
        let clone = work.join("r");
        assert_eq!(default_branch(&clone).await.unwrap(), "main");
        ensure_tree_excluded(&clone).await.unwrap();
        let wt = create_worktree(&clone, "agent-1").await.unwrap();
        // Worktree branches off the default branch and is clean.
        let status = Git::at(&wt).run(Op::Status).await.unwrap();
        assert!(status.out.is_empty());
    }
}
