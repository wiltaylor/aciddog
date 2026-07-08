//! Settings: plugin/marketplace manager. Authenticated routes that shell out
//! to the agent CLIs (`claude`, `pi`, `omp`, found on PATH or `~/.local/bin`)
//! as this process's user. Not `/api/rpc` — that allowlist deliberately denies
//! herdr's own plugin methods; these routes are the only plugin path.
//!
//! Safety model: every user-supplied value is validated by a pure function
//! before it reaches a `Command` arg (never a shell). Name/source formats
//! structurally exclude leading `-` (option injection); project dirs go
//! through the same canonicalise+confine primitive as the file browser, and
//! the CWD a CLI runs in *is* the write confinement for project-scope
//! installs. Mutating ops serialize per agent (the CLIs rewrite their state
//! files with no cross-process locking).
//!
//! Ops that clone git repos (marketplace add/update, install) get a slow
//! timeout (`HERDR_WEB_PLUGIN_TIMEOUT_SECS`, default 120s). nginx's /api read
//! timeout is 1h; note the Cloudflare edge (~100s) may cut very slow installs
//! when driven through the tunnel.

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

const FAST_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CATALOG_BYTES: usize = 2 * 1024 * 1024;
const MAX_SOURCE_LEN: usize = 2048;

/* --------------------------------- types --------------------------------- */

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Pi,
    Omp,
}

impl Agent {
    fn binary_name(&self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Pi => "pi",
            Agent::Omp => "omp",
        }
    }
}

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    User,
    Project,
    Local,
}

impl Scope {
    fn as_str(&self) -> &'static str {
        match self {
            Scope::User => "user",
            Scope::Project => "project",
            Scope::Local => "local",
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum MarketplaceSource {
    GithubRepo(String),
    Url(String),
    LocalPath(PathBuf),
}

impl MarketplaceSource {
    fn as_arg(&self) -> String {
        match self {
            MarketplaceSource::GithubRepo(s) | MarketplaceSource::Url(s) => s.clone(),
            MarketplaceSource::LocalPath(p) => p.display().to_string(),
        }
    }
}

#[derive(Debug)]
pub enum PluginError {
    InvalidInput(String),
    AgentNotInstalled(String),
    Unsupported(String),
    CliFailed { status: Option<i32>, stderr: String },
    Timeout(String),
    Fs(FsError),
}

impl From<FsError> for PluginError {
    fn from(e: FsError) -> Self {
        PluginError::Fs(e)
    }
}

/// One mutex per agent: their CLIs rewrite settings/state files with no
/// locking of their own, so concurrent web-triggered ops must queue.
#[derive(Default)]
pub struct PluginLocks {
    claude: tokio::sync::Mutex<()>,
    pi: tokio::sync::Mutex<()>,
    omp: tokio::sync::Mutex<()>,
}

impl PluginLocks {
    fn get(&self, agent: Agent) -> &tokio::sync::Mutex<()> {
        match agent {
            Agent::Claude => &self.claude,
            Agent::Pi => &self.pi,
            Agent::Omp => &self.omp,
        }
    }
}

pub type Locks = Arc<PluginLocks>;

/* ------------------------------ validators ------------------------------- */

/// Plugin and marketplace names: strict kebab-case. The first-character class
/// structurally precludes a leading `-` reaching the CLI as an option.
fn validate_name(s: &str) -> Result<&str, PluginError> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| regex::Regex::new(r"^[a-z0-9]+(-[a-z0-9]+)*$").unwrap());
    if s.len() <= 64 && re.is_match(s) {
        Ok(s)
    } else {
        Err(PluginError::InvalidInput(format!(
            "invalid name '{s}': expected kebab-case (a-z, 0-9, dashes), max 64 chars"
        )))
    }
}

/// Marketplace sources: `owner/repo`, an https URL (no userinfo — keeps
/// credentials out of args and error output), or a path confined to fs_root.
/// ssh/scp-style sources are rejected (ambiguous grammar, known git argument
/// smuggling surface).
fn parse_marketplace_source(s: &str, fs_root: &Path) -> Result<MarketplaceSource, PluginError> {
    let s = s.trim();
    if s.is_empty() || s.len() > MAX_SOURCE_LEN {
        return Err(PluginError::InvalidInput(
            "empty or oversized source".into(),
        ));
    }
    if s.starts_with('/') || s.starts_with('~') {
        let p = files::resolve(fs_root, s)?;
        return Ok(MarketplaceSource::LocalPath(p));
    }
    if let Some(rest) = s.strip_prefix("https://") {
        let bad = s.chars().any(|c| c.is_whitespace() || c.is_control());
        // userinfo: an '@' before the first path separator
        let authority = rest.split('/').next().unwrap_or("");
        if bad || authority.contains('@') || authority.is_empty() {
            return Err(PluginError::InvalidInput("invalid https source".into()));
        }
        return Ok(MarketplaceSource::Url(s.to_string()));
    }
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"^[A-Za-z0-9_][A-Za-z0-9_.-]*/[A-Za-z0-9_][A-Za-z0-9_.-]*$").unwrap()
    });
    if re.is_match(s) {
        return Ok(MarketplaceSource::GithubRepo(s.to_string()));
    }
    Err(PluginError::InvalidInput(format!(
        "invalid marketplace source '{s}': expected owner/repo, an https:// URL, or a local path"
    )))
}

/// pi package sources: `npm:...`, `git:...`, an https URL, or a confined local
/// path. The prefix requirement precludes a leading `-`.
fn parse_pi_source(s: &str, fs_root: &Path) -> Result<String, PluginError> {
    let s = s.trim();
    if s.is_empty() || s.len() > MAX_SOURCE_LEN {
        return Err(PluginError::InvalidInput(
            "empty or oversized source".into(),
        ));
    }
    if s.starts_with('/') || s.starts_with('~') {
        let p = files::resolve(fs_root, s)?;
        return Ok(p.display().to_string());
    }
    let ok_prefix = s.starts_with("npm:") || s.starts_with("git:") || s.starts_with("https://");
    let clean = !s.chars().any(|c| c.is_whitespace() || c.is_control());
    if ok_prefix && clean {
        Ok(s.to_string())
    } else {
        Err(PluginError::InvalidInput(format!(
            "invalid package source '{s}': expected npm:…, git:…, https://…, or a local path"
        )))
    }
}

/// Project dirs become the CLI's CWD — canonicalise, confine, must be a dir.
fn validate_project_dir(fs_root: &Path, dir: &str) -> Result<PathBuf, PluginError> {
    let p = files::resolve(fs_root, dir)?;
    if !p.is_dir() {
        return Err(PluginError::InvalidInput(format!(
            "project dir is not a directory: {}",
            p.display()
        )));
    }
    Ok(p)
}

/// project/local scope requires a project dir; user scope must not carry one
/// (silently ignoring a confinement-relevant field is how bugs hide).
fn check_scope_dir(scope: Scope, project_dir: &Option<String>) -> Result<(), PluginError> {
    match (scope, project_dir.as_deref().map(str::trim)) {
        (Scope::User, None) | (Scope::User, Some("")) => Ok(()),
        (Scope::User, Some(_)) => Err(PluginError::InvalidInput(
            "project_dir is only valid with project/local scope".into(),
        )),
        (_, Some(d)) if !d.is_empty() => Ok(()),
        _ => Err(PluginError::InvalidInput(
            "project/local scope requires project_dir".into(),
        )),
    }
}

/// Failure output back to the UI: ANSI-stripped, credentials redacted, tail
/// only (git puts the useful line last).
fn sanitize_cli_output(raw: &[u8]) -> String {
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

/// Locate an agent binary: $PATH entries, then ~/.local/bin (where the
/// harness installer puts them; the bridge's own PATH may not include it).
fn find_binary(name: &str) -> Option<PathBuf> {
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

/// Run an agent CLI to completion. `bin` is an absolute path from
/// find_binary(); args are pre-validated. CWD defaults to $HOME (claude reads
/// project settings from the CWD, so it must never inherit the bridge's).
async fn run_cli(
    bin: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    timeout: Duration,
) -> Result<std::process::Output, PluginError> {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let dir = cwd
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from(&home));
    let run = tokio::process::Command::new(bin)
        .args(args)
        .current_dir(&dir)
        // Don't let an op trigger a self-update mid-flight.
        .env("DISABLE_AUTOUPDATER", "1")
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(timeout, run).await {
        Ok(out) => out.map_err(|e| PluginError::CliFailed {
            status: None,
            stderr: e.to_string(),
        }),
        Err(_) => Err(PluginError::Timeout(format!(
            "{} {} timed out after {}s",
            bin.display(),
            args.first().unwrap_or(&""),
            timeout.as_secs()
        ))),
    }
}

/// Success ⇒ stdout (parsed as JSON when possible, else `{"raw": …}`);
/// failure ⇒ CliFailed with sanitized output (stderr, else stdout).
fn cli_result(out: std::process::Output) -> Result<Value, PluginError> {
    if !out.status.success() {
        let text = if out.stderr.is_empty() {
            &out.stdout
        } else {
            &out.stderr
        };
        return Err(PluginError::CliFailed {
            status: out.status.code(),
            stderr: sanitize_cli_output(text),
        });
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(serde_json::from_str(stdout.trim())
        .unwrap_or_else(|_| json!({ "raw": stdout.trim().to_string() })))
}

fn require_binary(agent: Agent) -> Result<PathBuf, PluginError> {
    find_binary(agent.binary_name())
        .ok_or_else(|| PluginError::AgentNotInstalled(agent.binary_name().into()))
}

fn slow(cfg: &crate::config::Config) -> Duration {
    Duration::from_secs(cfg.plugin_timeout_secs)
}

fn home_dir() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/tmp".into()))
}

/* ------------------------------ agent ops -------------------------------- */

impl Agent {
    async fn marketplace_list(&self, _cfg: &crate::config::Config) -> Result<Value, PluginError> {
        match self {
            Agent::Claude => {
                let bin = require_binary(*self)?;
                let out = run_cli(
                    &bin,
                    &["plugin", "marketplace", "list", "--json"],
                    None,
                    FAST_TIMEOUT,
                )
                .await?;
                cli_result(out)
            }
            Agent::Omp => {
                // omp stores Claude-compatible marketplace state in a plain
                // JSON file; reading it is more dependable than scraping CLI
                // output. Missing file = none added yet.
                require_binary(*self)?;
                let path = home_dir().join(".omp/marketplaces.json");
                match std::fs::read_to_string(&path) {
                    Ok(s) => Ok(serde_json::from_str(&s).unwrap_or_else(|_| json!({ "raw": s }))),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
                    Err(e) => Err(PluginError::Fs(FsError::Io(e.to_string()))),
                }
            }
            Agent::Pi => Err(PluginError::Unsupported(
                "pi has no marketplaces; install packages by source".into(),
            )),
        }
    }

    async fn marketplace_add(
        &self,
        cfg: &crate::config::Config,
        source: &MarketplaceSource,
    ) -> Result<Value, PluginError> {
        let bin = require_binary(*self)?;
        let arg = source.as_arg();
        match self {
            Agent::Claude | Agent::Omp => {
                let out = run_cli(
                    &bin,
                    &["plugin", "marketplace", "add", &arg],
                    None,
                    slow(cfg),
                )
                .await?;
                cli_result(out)
            }
            Agent::Pi => Err(PluginError::Unsupported("pi has no marketplaces".into())),
        }
    }

    async fn marketplace_remove(
        &self,
        _cfg: &crate::config::Config,
        name: &str,
    ) -> Result<Value, PluginError> {
        let bin = require_binary(*self)?;
        match self {
            Agent::Claude | Agent::Omp => {
                let out = run_cli(
                    &bin,
                    &["plugin", "marketplace", "remove", name],
                    None,
                    FAST_TIMEOUT,
                )
                .await?;
                cli_result(out)
            }
            Agent::Pi => Err(PluginError::Unsupported("pi has no marketplaces".into())),
        }
    }

    async fn marketplace_update(
        &self,
        cfg: &crate::config::Config,
        name: Option<&str>,
    ) -> Result<Value, PluginError> {
        let bin = require_binary(*self)?;
        match self {
            Agent::Claude | Agent::Omp => {
                let mut args = vec!["plugin", "marketplace", "update"];
                if let Some(n) = name {
                    args.push(n);
                }
                let out = run_cli(&bin, &args, None, slow(cfg)).await?;
                cli_result(out)
            }
            Agent::Pi => Err(PluginError::Unsupported("pi has no marketplaces".into())),
        }
    }

    async fn catalog(
        &self,
        cfg: &crate::config::Config,
        marketplace: Option<&str>,
    ) -> Result<Value, PluginError> {
        match self {
            Agent::Claude => {
                let name = marketplace.ok_or_else(|| {
                    PluginError::InvalidInput("marketplace is required for claude".into())
                })?;
                claude_catalog(name)
            }
            Agent::Omp => {
                let bin = require_binary(*self)?;
                let mut args = vec!["plugin", "discover"];
                if let Some(n) = marketplace {
                    args.push(n);
                }
                let out = run_cli(&bin, &args, None, slow(cfg)).await?;
                cli_result(out)
            }
            Agent::Pi => {
                // pi's "catalog" is the npm registry: packages tagged
                // pi-package. npm ships with the container's nodejs.
                let npm = find_binary("npm")
                    .ok_or_else(|| PluginError::AgentNotInstalled("npm".into()))?;
                let out = run_cli(
                    &npm,
                    &["search", "--json", "keywords:pi-package"],
                    None,
                    slow(cfg),
                )
                .await?;
                cli_result(out)
            }
        }
    }

    async fn plugin_list(
        &self,
        _cfg: &crate::config::Config,
        project_dir: Option<&Path>,
    ) -> Result<Value, PluginError> {
        let bin = require_binary(*self)?;
        let args: &[&str] = match self {
            Agent::Claude => &["plugin", "list", "--json"],
            Agent::Omp => &["plugin", "list"],
            Agent::Pi => &["list"],
        };
        let out = run_cli(&bin, args, project_dir, FAST_TIMEOUT).await?;
        cli_result(out)
    }

    /// install / uninstall / enable / disable.
    #[allow(clippy::too_many_arguments)]
    async fn plugin_op(
        &self,
        cfg: &crate::config::Config,
        op: &str,
        plugin: Option<&str>,
        marketplace: Option<&str>,
        source: Option<&str>,
        scope: Scope,
        project_dir: Option<&Path>,
    ) -> Result<Value, PluginError> {
        let bin = require_binary(*self)?;
        match self {
            Agent::Claude | Agent::Omp => {
                // `plugin@marketplace` is assembled server-side from two
                // separately validated fields — never accepted pre-joined.
                let plugin = plugin
                    .ok_or_else(|| PluginError::InvalidInput("plugin name is required".into()))?;
                let marketplace = marketplace.ok_or_else(|| {
                    PluginError::InvalidInput("marketplace name is required".into())
                })?;
                let spec = format!("{plugin}@{marketplace}");
                let scope_s = scope.as_str();
                let mut args = vec!["plugin", op, spec.as_str(), "--scope", scope_s];
                // claude: only `uninstall` takes -y (skip prompts in non-TTY);
                // `install` rejects it (verified against claude 2.x).
                if matches!(self, Agent::Claude) && op == "uninstall" {
                    args.push("-y");
                }
                let timeout = if op == "install" {
                    slow(cfg)
                } else {
                    FAST_TIMEOUT
                };
                let out = run_cli(&bin, &args, project_dir, timeout).await?;
                cli_result(out)
            }
            Agent::Pi => {
                let source = source
                    .ok_or_else(|| PluginError::InvalidInput("source is required for pi".into()))?;
                let cmd = match op {
                    "install" => "install",
                    "uninstall" => "remove",
                    other => {
                        return Err(PluginError::Unsupported(format!(
                            "pi does not support '{other}' (enable/disable is interactive)"
                        )))
                    }
                };
                let mut args = vec![cmd];
                if scope == Scope::Project {
                    args.push("-l"); // pi: project-local install, recorded in .pi/ in CWD
                }
                args.push(source);
                let timeout = if op == "install" {
                    slow(cfg)
                } else {
                    FAST_TIMEOUT
                };
                let out = run_cli(&bin, &args, project_dir, timeout).await?;
                cli_result(out)
            }
        }
    }
}

/// Claude has no catalog CLI: read the cached marketplace.json from disk.
/// The cache path candidates are canonicalised and must stay under
/// ~/.claude/plugins — a hostile known_marketplaces.json (written by a
/// malicious marketplace) must not turn this into arbitrary-file-read.
fn claude_catalog(name: &str) -> Result<Value, PluginError> {
    let plugins_dir = home_dir().join(".claude/plugins");
    let candidates = [
        plugins_dir.join(format!(
            "marketplaces/{name}/.claude-plugin/marketplace.json"
        )),
        plugins_dir.join(format!("marketplaces/{name}/marketplace.json")),
        plugins_dir.join(format!("cache/{name}/.claude-plugin/marketplace.json")),
        plugins_dir.join(format!("cache/{name}/marketplace.json")),
    ];
    let plugins_root = std::fs::canonicalize(&plugins_dir)
        .map_err(|_| PluginError::Fs(FsError::NotFound(plugins_dir.display().to_string())))?;
    for cand in &candidates {
        let Ok(canon) = std::fs::canonicalize(cand) else {
            continue;
        };
        if !canon.starts_with(&plugins_root) {
            return Err(PluginError::Fs(FsError::Forbidden(
                cand.display().to_string(),
            )));
        }
        let meta =
            std::fs::metadata(&canon).map_err(|e| PluginError::Fs(FsError::Io(e.to_string())))?;
        if meta.len() > MAX_CATALOG_BYTES as u64 {
            return Err(PluginError::InvalidInput("catalog file too large".into()));
        }
        let text = std::fs::read_to_string(&canon)
            .map_err(|e| PluginError::Fs(FsError::Io(e.to_string())))?;
        let v: Value = serde_json::from_str(&text)
            .map_err(|e| PluginError::Fs(FsError::Io(format!("bad marketplace.json: {e}"))))?;
        return Ok(v);
    }
    Err(PluginError::Fs(FsError::NotFound(format!(
        "no cached catalog for marketplace '{name}' — try updating it"
    ))))
}

/* ------------------------------- handlers -------------------------------- */

#[derive(Deserialize)]
pub struct AgentQ {
    agent: Agent,
}

#[derive(Deserialize)]
pub struct CatalogQ {
    agent: Agent,
    marketplace: Option<String>,
}

#[derive(Deserialize)]
pub struct InstalledQ {
    agent: Agent,
    project_dir: Option<String>,
}

#[derive(Deserialize)]
pub struct MarketplaceAddBody {
    agent: Agent,
    source: String,
}

#[derive(Deserialize)]
pub struct MarketplaceNameBody {
    agent: Agent,
    name: Option<String>,
}

#[derive(Deserialize)]
pub struct PluginOpBody {
    agent: Agent,
    plugin: Option<String>,
    marketplace: Option<String>,
    source: Option<String>,
    scope: Scope,
    project_dir: Option<String>,
}

/// Static description of every harness the container may carry; `installed`
/// is a live binary check. The UI keys everything off `capabilities`.
pub async fn agents_handler(
    _auth: AuthUser,
    State(_state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let caps_claude = json!({
        "marketplaces": true, "installBySource": false, "enableDisable": true,
        "scopes": ["user", "project", "local"],
    });
    let caps_omp = json!({
        "marketplaces": true, "installBySource": false, "enableDisable": false,
        "scopes": ["user", "project"],
    });
    let caps_pi = json!({
        "marketplaces": false, "installBySource": true, "enableDisable": false,
        "scopes": ["user", "project"],
    });
    let list = [
        ("claude", "Claude Code", "~/.claude", Some(caps_claude)),
        ("codex", "Codex CLI", "~/.codex", None),
        ("copilot", "Copilot CLI", "~/.copilot", None),
        ("pi", "Pi", "~/.pi", Some(caps_pi)),
        ("omp", "Oh My Pi", "~/.omp", Some(caps_omp)),
    ];
    let agents: Vec<Value> = list
        .into_iter()
        .map(|(id, label, dir, caps)| {
            json!({
                "id": id,
                "label": label,
                "installed": find_binary(id).is_some(),
                "configDir": dir,
                "capabilities": caps,
            })
        })
        .collect();
    Ok(Json(json!({ "agents": agents })))
}

pub async fn marketplaces_list_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<AgentQ>,
) -> Result<Json<Value>, ApiError> {
    let v = q.agent.marketplace_list(&state.cfg).await?;
    Ok(Json(json!({ "marketplaces": v })))
}

pub async fn marketplace_add_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<MarketplaceAddBody>,
) -> Result<Json<Value>, ApiError> {
    let source = parse_marketplace_source(&body.source, &state.cfg.fs_root)?;
    let _lock = state.plugin_locks.get(body.agent).lock().await;
    body.agent.marketplace_add(&state.cfg, &source).await?;
    // Re-list so the UI gets the resolved marketplace name atomically.
    let v = body.agent.marketplace_list(&state.cfg).await?;
    Ok(Json(json!({ "ok": true, "marketplaces": v })))
}

pub async fn marketplace_remove_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<MarketplaceNameBody>,
) -> Result<Json<Value>, ApiError> {
    let name = body
        .name
        .as_deref()
        .ok_or_else(|| PluginError::InvalidInput("name is required".into()))?;
    validate_name(name)?;
    let _lock = state.plugin_locks.get(body.agent).lock().await;
    body.agent.marketplace_remove(&state.cfg, name).await?;
    Ok(Json(json!({ "ok": true })))
}

pub async fn marketplace_update_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<MarketplaceNameBody>,
) -> Result<Json<Value>, ApiError> {
    if let Some(n) = body.name.as_deref() {
        validate_name(n)?;
    }
    let _lock = state.plugin_locks.get(body.agent).lock().await;
    let v = body
        .agent
        .marketplace_update(&state.cfg, body.name.as_deref())
        .await?;
    Ok(Json(json!({ "ok": true, "output": v })))
}

pub async fn catalog_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<CatalogQ>,
) -> Result<Json<Value>, ApiError> {
    if let Some(m) = q.marketplace.as_deref() {
        validate_name(m)?;
    }
    let v = q
        .agent
        .catalog(&state.cfg, q.marketplace.as_deref())
        .await?;
    Ok(Json(json!({ "catalog": v })))
}

pub async fn installed_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<InstalledQ>,
) -> Result<Json<Value>, ApiError> {
    let dir = match q.project_dir.as_deref() {
        Some(d) if !d.trim().is_empty() => Some(validate_project_dir(&state.cfg.fs_root, d)?),
        _ => None,
    };
    let v = q.agent.plugin_list(&state.cfg, dir.as_deref()).await?;
    Ok(Json(json!({ "plugins": v })))
}

async fn plugin_op_handler(
    op: &str,
    state: AppState,
    body: PluginOpBody,
) -> Result<Json<Value>, ApiError> {
    if let Some(p) = body.plugin.as_deref() {
        validate_name(p)?;
    }
    if let Some(m) = body.marketplace.as_deref() {
        validate_name(m)?;
    }
    let source = match body.source.as_deref() {
        Some(s) => Some(parse_pi_source(s, &state.cfg.fs_root)?),
        None => None,
    };
    check_scope_dir(body.scope, &body.project_dir)?;
    let dir = match body.project_dir.as_deref() {
        Some(d) if !d.trim().is_empty() => Some(validate_project_dir(&state.cfg.fs_root, d)?),
        _ => None,
    };
    let _lock = state.plugin_locks.get(body.agent).lock().await;
    let v = body
        .agent
        .plugin_op(
            &state.cfg,
            op,
            body.plugin.as_deref(),
            body.marketplace.as_deref(),
            source.as_deref(),
            body.scope,
            dir.as_deref(),
        )
        .await?;
    Ok(Json(json!({ "ok": true, "output": v })))
}

pub async fn install_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<PluginOpBody>,
) -> Result<Json<Value>, ApiError> {
    plugin_op_handler("install", state, body).await
}

pub async fn uninstall_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<PluginOpBody>,
) -> Result<Json<Value>, ApiError> {
    plugin_op_handler("uninstall", state, body).await
}

pub async fn enable_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<PluginOpBody>,
) -> Result<Json<Value>, ApiError> {
    plugin_op_handler("enable", state, body).await
}

pub async fn disable_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<PluginOpBody>,
) -> Result<Json<Value>, ApiError> {
    plugin_op_handler("disable", state, body).await
}

/* --------------------------------- tests --------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    fn test_root(tag: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "terrarium-plugin-test-{tag}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::canonicalize(&root).unwrap()
    }

    #[test]
    fn names_accept_kebab_case_only() {
        assert!(validate_name("my-plugin").is_ok());
        assert!(validate_name("a").is_ok());
        assert!(validate_name("p2-tools-3").is_ok());

        assert!(validate_name("-x").is_err()); // leading dash = option injection
        assert!(validate_name("a--b").is_err());
        assert!(validate_name("Upper").is_err());
        assert!(validate_name("has space").is_err());
        assert!(validate_name("dot.name").is_err());
        assert!(validate_name("").is_err());
        assert!(validate_name(&"a".repeat(65)).is_err());
    }

    #[test]
    fn marketplace_sources_parse_and_reject() {
        let root = test_root("mkt-src");
        assert_eq!(
            parse_marketplace_source("anthropics/claude-code", &root).unwrap(),
            MarketplaceSource::GithubRepo("anthropics/claude-code".into())
        );
        assert!(matches!(
            parse_marketplace_source("https://example.com/marketplace.json", &root).unwrap(),
            MarketplaceSource::Url(_)
        ));

        // local path: confined
        std::fs::create_dir(root.join("mkt")).unwrap();
        assert!(matches!(
            parse_marketplace_source(root.join("mkt").to_str().unwrap(), &root).unwrap(),
            MarketplaceSource::LocalPath(_)
        ));
        assert!(parse_marketplace_source("/etc", &root).is_err());

        assert!(parse_marketplace_source("-flag/repo", &root).is_err());
        assert!(parse_marketplace_source("https://user:pw@host/x", &root).is_err()); // userinfo
        assert!(parse_marketplace_source("http://insecure.example", &root).is_err());
        assert!(parse_marketplace_source("git@github.com:a/b.git", &root).is_err()); // scp syntax
        assert!(parse_marketplace_source("", &root).is_err());
        assert!(parse_marketplace_source("owner/repo/extra", &root).is_err());
    }

    #[test]
    fn pi_sources_parse_and_reject() {
        let root = test_root("pi-src");
        assert!(parse_pi_source("npm:@scope/pkg@1.0.0", &root).is_ok());
        assert!(parse_pi_source("git:github.com/user/repo@v1", &root).is_ok());
        assert!(parse_pi_source("https://github.com/user/repo", &root).is_ok());
        assert!(parse_pi_source("-rf", &root).is_err());
        assert!(parse_pi_source("plainname", &root).is_err());
        assert!(parse_pi_source("npm:has space", &root).is_err());
        assert!(parse_pi_source("/etc", &root).is_err()); // outside fs_root
    }

    #[test]
    fn scope_dir_cross_check() {
        assert!(check_scope_dir(Scope::User, &None).is_ok());
        assert!(check_scope_dir(Scope::User, &Some("".into())).is_ok());
        assert!(check_scope_dir(Scope::User, &Some("/p".into())).is_err());
        assert!(check_scope_dir(Scope::Project, &Some("/p".into())).is_ok());
        assert!(check_scope_dir(Scope::Project, &None).is_err());
        assert!(check_scope_dir(Scope::Local, &None).is_err());
    }

    #[test]
    fn project_dir_must_exist_and_be_confined() {
        let root = test_root("proj-dir");
        std::fs::create_dir(root.join("proj")).unwrap();
        assert!(validate_project_dir(&root, root.join("proj").to_str().unwrap()).is_ok());
        assert!(validate_project_dir(&root, "/etc").is_err());
        std::fs::write(root.join("file"), "x").unwrap();
        assert!(validate_project_dir(&root, root.join("file").to_str().unwrap()).is_err());
    }

    #[test]
    fn cli_output_is_sanitized() {
        let raw = b"\x1b[31mfatal:\x1b[0m clone of 'https://user:secret@host/repo' failed\n";
        let s = sanitize_cli_output(raw);
        assert!(!s.contains('\x1b'));
        assert!(!s.contains("secret"));
        assert!(s.contains("://***@"));

        // tail-only: keep the last lines of a long output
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
