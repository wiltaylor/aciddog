//! Settings: package/harness manager backed by the `aciddog-pkg` CLI (found
//! via `HERDR_WEB_PKG_BIN`, PATH, or `~/.local/bin`). Read commands use the
//! CLI's `--json` mode and pass its output through verbatim; mutations return
//! a sanitized text tail.
//!
//! Safety model (inherited from the old plugins module): every user-supplied
//! value is validated by a pure function before it reaches a `Command` arg
//! (never a shell). Name/spec formats structurally exclude leading `-`
//! (option injection); workspace roots go through the same canonicalise+
//! confine primitive as the file browser, and the CWD the CLI runs in *is*
//! the write confinement for project-scope deploys. Mutating ops serialize
//! behind one global mutex (aciddog-pkg's lockfiles/repos.wcl/deploy state
//! have no cross-process locking).
//!
//! Slow ops (harness installs, git clones) get `HERDR_WEB_PKG_TIMEOUT_SECS`
//! (default 300s). Note the Cloudflare tunnel edge (~100s) may cut very slow
//! installs when driven through the tunnel; direct/LAN access is unaffected.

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
use crate::routes::AppState;
use crate::sessions::HARNESSES;

const FAST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_SOURCE_LEN: usize = 2048;

/// One global mutex: aciddog-pkg owns all its state files, so web-triggered
/// mutations queue rather than race.
pub type PkgLock = Arc<tokio::sync::Mutex<()>>;

#[derive(Debug)]
pub enum PkgError {
    InvalidInput(String),
    NotInstalled(String),
    CliFailed { status: Option<i32>, stderr: String },
    Timeout(String),
    Fs(FsError),
}

impl From<FsError> for PkgError {
    fn from(e: FsError) -> Self {
        PkgError::Fs(e)
    }
}

/* ------------------------------ validators ------------------------------- */

/// Harness names become argv elements of the CLI — allowlist, never sanitize.
fn validate_harness(s: &str) -> Result<&str, PkgError> {
    if HARNESSES.contains(&s) {
        Ok(s)
    } else {
        Err(PkgError::InvalidInput(format!(
            "unknown harness '{s}' (expected one of: {})",
            HARNESSES.join(", ")
        )))
    }
}

/// Repo names: strict kebab-case. The first-character class structurally
/// precludes a leading `-` reaching the CLI as an option. (Also reused by
/// subman.rs for account names — same grammar.)
pub(crate) fn validate_name(s: &str) -> Result<&str, PkgError> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"^[a-z0-9]+(-[a-z0-9]+)*$").unwrap());
    if s.len() <= 64 && re.is_match(s) {
        Ok(s)
    } else {
        Err(PkgError::InvalidInput(format!(
            "invalid name '{s}': expected kebab-case (a-z, 0-9, dashes), max 64 chars"
        )))
    }
}

/// Package specs: `[repo/]name[@tag]`, kebab-case segments; the tag may carry
/// dots/underscores but must start alphanumeric (no leading `-`).
fn validate_pkg_spec(s: &str) -> Result<&str, PkgError> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(
            r"^([a-z0-9]+(-[a-z0-9]+)*/)?[a-z0-9]+(-[a-z0-9]+)*(@[A-Za-z0-9][A-Za-z0-9._-]{0,63})?$",
        )
        .unwrap()
    });
    if s.len() <= 160 && re.is_match(s) {
        Ok(s)
    } else {
        Err(PkgError::InvalidInput(format!(
            "invalid package spec '{s}': expected [repo/]name[@tag]"
        )))
    }
}

/// Search terms are positional CLI args: keep them short, printable, and
/// structurally unable to start with `-`.
fn validate_search_term(s: &str) -> Result<&str, PkgError> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._/@-]{0,63}$").unwrap());
    if re.is_match(s) {
        Ok(s)
    } else {
        Err(PkgError::InvalidInput(format!("invalid search term '{s}'")))
    }
}

/// Repo sources: an https URL (no userinfo — keeps credentials out of args
/// and error output) or a local path confined to fs_root. ssh/scp-style
/// sources are rejected (ambiguous grammar, git argument smuggling surface).
fn parse_repo_url(s: &str, fs_root: &Path) -> Result<String, PkgError> {
    let s = s.trim();
    if s.is_empty() || s.len() > MAX_SOURCE_LEN {
        return Err(PkgError::InvalidInput("empty or oversized repo url".into()));
    }
    if s.starts_with('/') || s.starts_with('~') {
        let p = files::resolve(fs_root, s)?;
        return Ok(p.display().to_string());
    }
    if let Some(rest) = s.strip_prefix("https://") {
        let bad = s.chars().any(|c| c.is_whitespace() || c.is_control());
        let authority = rest.split('/').next().unwrap_or("");
        if bad || authority.contains('@') || authority.is_empty() {
            return Err(PkgError::InvalidInput("invalid https repo url".into()));
        }
        return Ok(s.to_string());
    }
    Err(PkgError::InvalidInput(format!(
        "invalid repo url '{s}': expected an https:// URL or a local path"
    )))
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    User,
    Project,
}

impl Scope {
    fn as_str(&self) -> &'static str {
        match self {
            Scope::User => "user",
            Scope::Project => "project",
        }
    }
}

/// The scope↔root cross-check: user scope must not carry a workspace root
/// (silently ignoring a confinement-relevant field is how bugs hide); project
/// scope requires one, canonicalised + confined + a directory — it becomes
/// the CLI's CWD, which *is* the write confinement for project deploys.
fn resolve_scope_dir(
    fs_root: &Path,
    scope: Scope,
    workspace_root: &Option<String>,
) -> Result<Option<PathBuf>, PkgError> {
    match (scope, workspace_root.as_deref().map(str::trim)) {
        (Scope::User, None) | (Scope::User, Some("")) => Ok(None),
        (Scope::User, Some(_)) => Err(PkgError::InvalidInput(
            "workspace_root is only valid with workspace (project) scope".into(),
        )),
        (Scope::Project, Some(d)) if !d.is_empty() => {
            let p = files::resolve(fs_root, d)?;
            if !p.is_dir() {
                return Err(PkgError::InvalidInput(format!(
                    "workspace root is not a directory: {}",
                    p.display()
                )));
            }
            Ok(Some(p))
        }
        (Scope::Project, _) => Err(PkgError::InvalidInput(
            "workspace (project) scope requires workspace_root".into(),
        )),
    }
}

/// Failure output back to the UI: ANSI-stripped, credentials redacted, tail
/// only (git and npm put the useful line last).
pub(crate) fn sanitize_cli_output(raw: &[u8]) -> String {
    static ANSI: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    static CRED: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let ansi = ANSI.get_or_init(|| regex::Regex::new(r"\x1b\[[0-9;?]*[A-Za-z]").unwrap());
    let cred = CRED.get_or_init(|| regex::Regex::new(r"://[^/@\s]+@").unwrap());
    let text = String::from_utf8_lossy(raw);
    let text = ansi.replace_all(&text, "");
    let text = cred.replace_all(&text, "://***@");
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    let tail = lines[lines.len().saturating_sub(20)..].join("\n");
    if tail.len() > 2048 {
        tail[tail.len() - 2048..].to_string()
    } else {
        tail
    }
}

/// Locate a binary: $PATH entries, then ~/.local/bin (where boot-time harness
/// installs put things; the bridge's own PATH may not include it).
pub fn find_binary(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .collect();
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(PathBuf::from(home).join(".local/bin"));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| {
        std::fs::metadata(p)
            .map(|m| {
                use std::os::unix::fs::PermissionsExt;
                m.is_file() && m.permissions().mode() & 0o111 != 0
            })
            .unwrap_or(false)
    })
}

/* ------------------------------ CLI runner ------------------------------- */

fn pkg_bin(cfg: &crate::config::Config) -> Result<PathBuf, PkgError> {
    if let Some(p) = &cfg.pkg_bin {
        return Ok(p.clone());
    }
    find_binary("aciddog-pkg").ok_or_else(|| PkgError::NotInstalled("aciddog-pkg".into()))
}

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

/// Run aciddog-pkg to completion. Args are pre-validated; CWD defaults to
/// $HOME (project-scope ops pass the workspace root — aciddog-pkg resolves
/// project paths from its CWD).
pub(crate) async fn run_pkg(
    cfg: &crate::config::Config,
    args: &[&str],
    cwd: Option<&Path>,
    timeout: Duration,
) -> Result<std::process::Output, PkgError> {
    let bin = pkg_bin(cfg)?;
    let dir = cwd.map(Path::to_path_buf).unwrap_or_else(home_dir);
    // Harness detection/version probing and npm-installed harnesses live in
    // ~/.local/bin; make sure the child sees it even if the bridge doesn't.
    let path = std::env::var("PATH").unwrap_or_default();
    let path = format!("{}:{}", home_dir().join(".local/bin").display(), path);
    let run = tokio::process::Command::new(&bin)
        .args(args)
        .current_dir(&dir)
        .env("PATH", path)
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(timeout, run).await {
        Ok(out) => out.map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: e.to_string(),
        }),
        Err(_) => Err(PkgError::Timeout(format!(
            "aciddog-pkg {} timed out after {}s",
            args.first().unwrap_or(&""),
            timeout.as_secs()
        ))),
    }
}

/// Read command: success ⇒ stdout parsed as JSON (the `--json` contract),
/// failure ⇒ CliFailed with sanitized output.
pub(crate) fn json_result(out: std::process::Output) -> Result<Value, PkgError> {
    if !out.status.success() {
        return Err(cli_failure(out));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| PkgError::CliFailed {
        status: out.status.code(),
        stderr: format!("bad --json output: {e}"),
    })
}

/// Mutation: success ⇒ sanitized stdout tail (progress lines for the UI).
pub(crate) fn text_result(out: std::process::Output) -> Result<String, PkgError> {
    if !out.status.success() {
        return Err(cli_failure(out));
    }
    Ok(sanitize_cli_output(&out.stdout))
}

pub(crate) fn cli_failure(out: std::process::Output) -> PkgError {
    let text = if out.stderr.is_empty() {
        &out.stdout
    } else {
        &out.stderr
    };
    PkgError::CliFailed {
        status: out.status.code(),
        stderr: sanitize_cli_output(text),
    }
}

pub(crate) fn slow(cfg: &crate::config::Config) -> Duration {
    Duration::from_secs(cfg.pkg_timeout_secs)
}

type ToolsMap = std::collections::HashMap<String, Vec<String>>;
static TOOLS_CACHE: std::sync::RwLock<Option<std::sync::Arc<ToolsMap>>> =
    std::sync::RwLock::new(None);

/// The per-harness tool catalog (`aciddog-pkg harness tools --json` —
/// runtime-discovered lists when available, static fallback), keyed by
/// harness name → tool ids. Cached until discovery/install/update
/// invalidates it. Errors are the caller's to degrade on (agent-def saves
/// skip validation rather than block).
pub(crate) async fn harness_tools(
    cfg: &crate::config::Config,
) -> Result<std::sync::Arc<ToolsMap>, PkgError> {
    if let Some(map) = TOOLS_CACHE.read().unwrap().clone() {
        return Ok(map);
    }
    // Fetch outside the lock; concurrent misses race harmlessly (same data,
    // last write wins).
    let out = run_pkg(cfg, &["harness", "tools", "--json"], None, FAST_TIMEOUT).await?;
    let v = json_result(out)?;
    let mut map = std::collections::HashMap::new();
    if let Some(obj) = v["tools"].as_object() {
        for (harness, tools) in obj {
            let ids = tools
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(|t| t["id"].as_str().map(str::to_owned))
                        .collect()
                })
                .unwrap_or_default();
            map.insert(harness.clone(), ids);
        }
    }
    let map = std::sync::Arc::new(map);
    *TOOLS_CACHE.write().unwrap() = Some(std::sync::Arc::clone(&map));
    Ok(map)
}

/// Drop the cached catalog — tool discovery and harness install/update
/// change the answer at runtime.
pub(crate) fn invalidate_harness_tools() {
    *TOOLS_CACHE.write().unwrap() = None;
}

/// `harness list --json`, cached: the CLI probes every harness binary with
/// `--version` (node startups — seconds), far too slow for every Settings
/// mount. Busted by install/update/discovery and the UI's refresh button
/// (`?refresh=true`), which also covers harnesses installed outside the
/// bridge (a terminal npm install).
static HARNESSES_CACHE: std::sync::RwLock<Option<std::sync::Arc<Value>>> =
    std::sync::RwLock::new(None);

pub(crate) fn invalidate_harness_list() {
    *HARNESSES_CACHE.write().unwrap() = None;
}

/* ------------------------------- handlers -------------------------------- */

#[derive(Deserialize)]
pub struct HarnessesQ {
    /// Bypass the cache and re-probe the binaries.
    #[serde(default)]
    refresh: bool,
}

/// GET /api/pkg/harnesses[?refresh=true] — also feeds the agent-launch
/// dropdown. Served from the cache unless refreshed/invalidated (probing
/// the binaries takes seconds).
pub async fn harnesses_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<HarnessesQ>,
) -> Result<Json<Value>, ApiError> {
    if !q.refresh {
        if let Some(v) = HARNESSES_CACHE.read().unwrap().clone() {
            return Ok(Json((*v).clone()));
        }
    }
    let out = run_pkg(
        &state.cfg,
        &["harness", "list", "--json"],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    let v = json_result(out)?;
    *HARNESSES_CACHE.write().unwrap() = Some(std::sync::Arc::new(v.clone()));
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct HarnessBody {
    harness: String,
}

pub async fn harness_install_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<HarnessBody>,
) -> Result<Json<Value>, ApiError> {
    validate_harness(&body.harness)?;
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(
        &state.cfg,
        &["harness", "install", &body.harness],
        None,
        slow(&state.cfg),
    )
    .await?;
    let output = text_result(out)?;
    invalidate_harness_tools(); // install auto-discovers tools
    invalidate_harness_list();
    Ok(Json(json!({ "output": output })))
}

/// POST /api/pkg/harness/discover_tools — probe one live harness for its
/// real tool list (`harness tools --discover <h> --json`; needs the harness
/// to be logged in). One 120s subprocess per request, safely under the slow
/// timeout; the Cloudflare tunnel edge (~100s) may cut the response for
/// slow discoveries — same caveat as installs.
pub async fn discover_tools_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<HarnessBody>,
) -> Result<Json<Value>, ApiError> {
    validate_harness(&body.harness)?;
    // Discovery writes the pkg data dir — serialize with other mutations.
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(
        &state.cfg,
        &["harness", "tools", "--discover", &body.harness, "--json"],
        None,
        slow(&state.cfg),
    )
    .await?;
    let v = json_result(out)?;
    invalidate_harness_tools();
    invalidate_harness_list(); // tools_discovered_at rides on the list rows
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct HarnessesBody {
    #[serde(default)]
    harnesses: Vec<String>,
}

pub async fn harness_update_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<HarnessesBody>,
) -> Result<Json<Value>, ApiError> {
    for h in &body.harnesses {
        validate_harness(h)?;
    }
    let mut args = vec!["harness", "update"];
    args.extend(body.harnesses.iter().map(String::as_str));
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(&state.cfg, &args, None, slow(&state.cfg)).await?;
    let output = text_result(out)?;
    invalidate_harness_tools(); // update auto-discovers tools
    invalidate_harness_list();
    Ok(Json(json!({ "output": output })))
}

pub async fn repos_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let out = run_pkg(&state.cfg, &["repo", "list", "--json"], None, FAST_TIMEOUT).await?;
    Ok(Json(json_result(out)?))
}

#[derive(Deserialize)]
pub struct RepoAddBody {
    url: String,
    #[serde(default)]
    name: Option<String>,
}

pub async fn repo_add_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<RepoAddBody>,
) -> Result<Json<Value>, ApiError> {
    let url = parse_repo_url(&body.url, &state.cfg.fs_root)?;
    let mut args = vec!["repo", "add", url.as_str()];
    if let Some(name) = &body.name {
        validate_name(name)?;
        args.extend(["--name", name]);
    }
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(&state.cfg, &args, None, slow(&state.cfg)).await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

#[derive(Deserialize)]
pub struct RepoNameBody {
    name: String,
}

pub async fn repo_remove_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<RepoNameBody>,
) -> Result<Json<Value>, ApiError> {
    validate_name(&body.name)?;
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(
        &state.cfg,
        &["repo", "remove", &body.name],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

pub async fn repo_refresh_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(&state.cfg, &["repo", "refresh"], None, slow(&state.cfg)).await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

#[derive(Deserialize)]
pub struct ScopeQ {
    scope: Scope,
    #[serde(default)]
    workspace_root: Option<String>,
}

/// GET /api/pkg/packages?scope=user|project[&workspace_root=…]
pub async fn packages_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ScopeQ>,
) -> Result<Json<Value>, ApiError> {
    let dir = resolve_scope_dir(&state.cfg.fs_root, q.scope, &q.workspace_root)?;
    let out = run_pkg(
        &state.cfg,
        &["list", "--json", "--scope", q.scope.as_str()],
        dir.as_deref(),
        FAST_TIMEOUT,
    )
    .await?;
    Ok(Json(json_result(out)?))
}

#[derive(Deserialize)]
pub struct AvailableQ {
    #[serde(default)]
    search: Option<String>,
}

/// GET /api/pkg/available[?search=…] — search results or the full catalog.
pub async fn available_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<AvailableQ>,
) -> Result<Json<Value>, ApiError> {
    let out = match q.search.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(term) => {
            validate_search_term(term)?;
            run_pkg(&state.cfg, &["search", term, "--json"], None, FAST_TIMEOUT).await?
        }
        None => {
            run_pkg(
                &state.cfg,
                &["list", "--available", "--json"],
                None,
                FAST_TIMEOUT,
            )
            .await?
        }
    };
    Ok(Json(json_result(out)?))
}

#[derive(Deserialize)]
pub struct InfoQ {
    package: String,
}

pub async fn info_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<InfoQ>,
) -> Result<Json<Value>, ApiError> {
    validate_pkg_spec(&q.package)?;
    let out = run_pkg(
        &state.cfg,
        &["info", &q.package, "--json"],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    Ok(Json(json_result(out)?))
}

#[derive(Deserialize)]
pub struct InstallBody {
    package: String,
    scope: Scope,
    #[serde(default)]
    workspace_root: Option<String>,
    #[serde(default)]
    harnesses: Vec<String>,
    #[serde(default)]
    no_deploy: bool,
}

pub async fn install_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<InstallBody>,
) -> Result<Json<Value>, ApiError> {
    validate_pkg_spec(&body.package)?;
    for h in &body.harnesses {
        validate_harness(h)?;
    }
    let dir = resolve_scope_dir(&state.cfg.fs_root, body.scope, &body.workspace_root)?;
    let mut args = vec![
        "install",
        body.package.as_str(),
        "--scope",
        body.scope.as_str(),
    ];
    for h in &body.harnesses {
        args.extend(["--harness", h]);
    }
    if body.no_deploy {
        args.push("--no-deploy");
    }
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(&state.cfg, &args, dir.as_deref(), slow(&state.cfg)).await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

#[derive(Deserialize)]
pub struct RemoveBody {
    package: String,
    scope: Scope,
    #[serde(default)]
    workspace_root: Option<String>,
    #[serde(default)]
    keep_files: bool,
}

pub async fn remove_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<RemoveBody>,
) -> Result<Json<Value>, ApiError> {
    validate_pkg_spec(&body.package)?;
    let dir = resolve_scope_dir(&state.cfg.fs_root, body.scope, &body.workspace_root)?;
    let mut args = vec![
        "remove",
        body.package.as_str(),
        "--scope",
        body.scope.as_str(),
    ];
    if body.keep_files {
        args.push("--keep-files");
    }
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(&state.cfg, &args, dir.as_deref(), slow(&state.cfg)).await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

#[derive(Deserialize)]
pub struct UpdateBody {
    #[serde(default)]
    packages: Vec<String>,
    scope: Scope,
    #[serde(default)]
    workspace_root: Option<String>,
}

pub async fn update_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<UpdateBody>,
) -> Result<Json<Value>, ApiError> {
    for p in &body.packages {
        validate_pkg_spec(p)?;
    }
    let dir = resolve_scope_dir(&state.cfg.fs_root, body.scope, &body.workspace_root)?;
    let mut args = vec!["update"];
    args.extend(body.packages.iter().map(String::as_str));
    args.extend(["--scope", body.scope.as_str()]);
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(&state.cfg, &args, dir.as_deref(), slow(&state.cfg)).await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

#[derive(Deserialize)]
pub struct DeployBody {
    #[serde(default)]
    packages: Vec<String>,
    #[serde(default)]
    harnesses: Vec<String>,
    scope: Scope,
    #[serde(default)]
    workspace_root: Option<String>,
    #[serde(default)]
    force: bool,
}

pub async fn deploy_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<DeployBody>,
) -> Result<Json<Value>, ApiError> {
    deploy_or_undeploy("deploy", state, body).await
}

pub async fn undeploy_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<DeployBody>,
) -> Result<Json<Value>, ApiError> {
    deploy_or_undeploy("undeploy", state, body).await
}

async fn deploy_or_undeploy(
    op: &str,
    state: AppState,
    body: DeployBody,
) -> Result<Json<Value>, ApiError> {
    for p in &body.packages {
        validate_pkg_spec(p)?;
    }
    for h in &body.harnesses {
        validate_harness(h)?;
    }
    let dir = resolve_scope_dir(&state.cfg.fs_root, body.scope, &body.workspace_root)?;
    let mut args = vec![op];
    args.extend(body.packages.iter().map(String::as_str));
    for h in &body.harnesses {
        args.extend(["--harness", h]);
    }
    args.extend(["--scope", body.scope.as_str()]);
    if body.force {
        args.push("--force");
    }
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(&state.cfg, &args, dir.as_deref(), slow(&state.cfg)).await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

/* --------------------------------- tests --------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("aciddog-pkg-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::canonicalize(&root).unwrap()
    }

    #[test]
    fn tools_cache_invalidation_clears_the_map() {
        *TOOLS_CACHE.write().unwrap() = Some(std::sync::Arc::new(std::collections::HashMap::from(
            [("claude".to_string(), vec!["Bash".to_string()])],
        )));
        assert!(TOOLS_CACHE.read().unwrap().is_some());
        invalidate_harness_tools();
        assert!(
            TOOLS_CACHE.read().unwrap().is_none(),
            "next harness_tools call must refetch"
        );
    }

    #[test]
    fn harnesses_are_allowlisted() {
        for h in HARNESSES {
            assert!(validate_harness(h).is_ok());
        }
        assert!(validate_harness("vim").is_err());
        assert!(validate_harness("-rf").is_err());
        assert!(validate_harness("").is_err());
    }

    #[test]
    fn names_accept_kebab_case_only() {
        assert!(validate_name("core-packages").is_ok());
        assert!(validate_name("a").is_ok());
        assert!(validate_name("-x").is_err()); // leading dash = option injection
        assert!(validate_name("a--b").is_err());
        assert!(validate_name("Upper").is_err());
        assert!(validate_name("").is_err());
        assert!(validate_name(&"a".repeat(65)).is_err());
    }

    #[test]
    fn pkg_specs_parse_and_reject() {
        assert!(validate_pkg_spec("rust-dev").is_ok());
        assert!(validate_pkg_spec("core/rust-dev").is_ok());
        assert!(validate_pkg_spec("rust-dev@1.2.3").is_ok());
        assert!(validate_pkg_spec("core/rust-dev@v1.2.3").is_ok());

        assert!(validate_pkg_spec("-rf").is_err());
        assert!(validate_pkg_spec("rust-dev@-tag").is_err());
        assert!(validate_pkg_spec("a/b/c").is_err());
        assert!(validate_pkg_spec("Upper").is_err());
        assert!(validate_pkg_spec("has space").is_err());
        assert!(validate_pkg_spec("").is_err());
    }

    #[test]
    fn search_terms_reject_option_injection() {
        assert!(validate_search_term("rust").is_ok());
        assert!(validate_search_term("core/rust-dev").is_ok());
        assert!(validate_search_term("-rf").is_err());
        assert!(validate_search_term("has space").is_err());
        assert!(validate_search_term("").is_err());
    }

    #[test]
    fn repo_urls_parse_and_reject() {
        let root = test_root("repo-url");
        assert!(parse_repo_url("https://github.com/you/core-packages", &root).is_ok());

        std::fs::create_dir(root.join("repo")).unwrap();
        assert!(parse_repo_url(root.join("repo").to_str().unwrap(), &root).is_ok());
        assert!(parse_repo_url("/etc", &root).is_err()); // outside fs_root

        assert!(parse_repo_url("https://user:pw@host/x", &root).is_err()); // userinfo
        assert!(parse_repo_url("http://insecure.example", &root).is_err());
        assert!(parse_repo_url("git@github.com:a/b.git", &root).is_err()); // scp syntax
        assert!(parse_repo_url("owner/repo", &root).is_err()); // ambiguous
        assert!(parse_repo_url("", &root).is_err());
    }

    #[test]
    fn scope_dir_cross_check() {
        let root = test_root("scope-dir");
        std::fs::create_dir(root.join("ws")).unwrap();
        let ws = root.join("ws").display().to_string();

        assert_eq!(resolve_scope_dir(&root, Scope::User, &None).unwrap(), None);
        assert!(resolve_scope_dir(&root, Scope::User, &Some("".into())).is_ok());
        assert!(resolve_scope_dir(&root, Scope::User, &Some(ws.clone())).is_err());
        assert!(resolve_scope_dir(&root, Scope::Project, &Some(ws)).is_ok());
        assert!(resolve_scope_dir(&root, Scope::Project, &None).is_err());
        assert!(resolve_scope_dir(&root, Scope::Project, &Some("/etc".into())).is_err());

        std::fs::write(root.join("file"), "x").unwrap();
        let file = root.join("file").display().to_string();
        assert!(resolve_scope_dir(&root, Scope::Project, &Some(file)).is_err());
    }

    #[test]
    fn cli_output_is_sanitized() {
        let raw = b"\x1b[31mfatal:\x1b[0m clone of 'https://user:secret@host/repo' failed\n";
        let s = sanitize_cli_output(raw);
        assert!(!s.contains('\x1b'));
        assert!(!s.contains("secret"));
        assert!(s.contains("://***@"));

        let long = (0..100)
            .map(|i| format!("line{i}"))
            .collect::<Vec<_>>()
            .join("\n");
        let s = sanitize_cli_output(long.as_bytes());
        assert!(s.contains("line99"));
        assert!(!s.contains("line10\n"));
    }

    #[test]
    fn find_binary_checks_executable_bit() {
        use std::os::unix::fs::PermissionsExt;
        let root = test_root("bin");
        std::fs::write(root.join("tool"), "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(root.join("tool"), std::fs::Permissions::from_mode(0o644))
            .unwrap();

        let old_path = std::env::var("PATH").unwrap_or_default();
        std::env::set_var("PATH", format!("{}:{}", root.display(), old_path));
        assert!(find_binary("tool").is_none()); // not executable
        std::fs::set_permissions(root.join("tool"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
        assert!(find_binary("tool").is_some());
        std::env::set_var("PATH", old_path);
    }
}
