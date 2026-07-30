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
//! (default 300s). Harness install/update run as background jobs (POST
//! returns a job id, clients poll `/api/pkg/harness/job`) so no HTTP request
//! outlives a proxy in front of the bridge (the Cloudflare tunnel edge cuts
//! held responses at ~100s); other slow ops still answer inline.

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
    /// A child process ran and did not succeed — or could not be started at
    /// all, in which case `status` is None.
    ///
    /// `bin` is that child's own name. This type carries failures from
    /// aciddog-pkg, aciddog-subman, playwright, npm *and* the package-draft
    /// `git`, and until #18 it named none of them: the identity was known
    /// only inside `run_bin_env` and died at its return, so the HTTP mapping
    /// could either claim the wrong tool or name nothing (1e8a5ed). With one
    /// runner, the name travels with the output — see [`CliRun`].
    CliFailed {
        bin: String,
        status: Option<i32>,
        stderr: String,
    },
    /// A failure of the bridge itself, with no child involved: the
    /// `read`/`write`/`rename` of a draft manifest, a `spawn_blocking` that
    /// did not join.
    ///
    /// These are roughly forty of this module's error sites and they used to
    /// share `CliFailed`, which is what made that variant unable to name
    /// anything honestly — "aciddog-pkg was killed: read /w/package.wcl: No
    /// such file or directory" describes an event that never happened. They
    /// have no binary and no exit status, so they get neither: the message is
    /// the whole truth about them.
    Internal(String),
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
pub(crate) fn parse_repo_url(s: &str, fs_root: &Path) -> Result<String, PkgError> {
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

/// Harnesses that support per-subscription package overlays: exactly the
/// ones aciddog-subman can isolate via a config-dir env var (mirrors
/// subman's provider isolation and aciddog-pkg's sub_capable — keep in
/// sync). Copilot has a provider but no config-dir isolation; pi/omp have
/// no subscription concept.
pub const SUB_HARNESSES: &[&str] = &["claude", "codex"];

#[derive(Debug, Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    User,
    Project,
    Sub,
}

impl Scope {
    fn as_str(&self) -> &'static str {
        match self {
            Scope::User => "user",
            Scope::Project => "project",
            Scope::Sub => "sub",
        }
    }
}

/// Where a pkg invocation runs and the extra target argv it carries.
struct ResolvedTarget {
    cwd: Option<PathBuf>,
    /// `["--harness", h, "--account", a]` for sub scope, empty otherwise
    /// (callers add `--scope` themselves).
    args: Vec<String>,
}

/// The scope↔field cross-checks, pure and unit-testable (never silently
/// ignore a field): user scope carries nothing extra; project scope requires
/// a workspace root, canonicalised + confined + a directory — it becomes the
/// CLI's CWD, which *is* the write confinement for project deploys; sub
/// scope requires a sub-capable harness plus an account name and no root.
fn resolve_target_pure(
    fs_root: &Path,
    scope: Scope,
    workspace_root: &Option<String>,
    harness: &Option<String>,
    account: &Option<String>,
) -> Result<ResolvedTarget, PkgError> {
    if scope != Scope::Sub && (harness.is_some() || account.is_some()) {
        return Err(PkgError::InvalidInput(
            "harness/account are only valid with subscription (sub) scope".into(),
        ));
    }
    let root = workspace_root
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    match scope {
        Scope::User => match root {
            None => Ok(ResolvedTarget {
                cwd: None,
                args: Vec::new(),
            }),
            Some(_) => Err(PkgError::InvalidInput(
                "workspace_root is only valid with workspace (project) scope".into(),
            )),
        },
        Scope::Project => {
            let Some(d) = root else {
                return Err(PkgError::InvalidInput(
                    "workspace (project) scope requires workspace_root".into(),
                ));
            };
            let p = files::resolve(fs_root, d)?;
            if !p.is_dir() {
                return Err(PkgError::InvalidInput(format!(
                    "workspace root is not a directory: {}",
                    p.display()
                )));
            }
            Ok(ResolvedTarget {
                cwd: Some(p),
                args: Vec::new(),
            })
        }
        Scope::Sub => {
            if root.is_some() {
                return Err(PkgError::InvalidInput(
                    "workspace_root is only valid with workspace (project) scope".into(),
                ));
            }
            let Some(h) = harness.as_deref() else {
                return Err(PkgError::InvalidInput(
                    "subscription scope requires a harness".into(),
                ));
            };
            validate_harness(h)?;
            if !SUB_HARNESSES.contains(&h) {
                return Err(PkgError::InvalidInput(format!(
                    "harness '{h}' cannot host per-subscription packages (no isolated \
                     config dir); only {} can",
                    SUB_HARNESSES.join(", ")
                )));
            }
            let Some(a) = account.as_deref() else {
                return Err(PkgError::InvalidInput(
                    "subscription scope requires an account".into(),
                ));
            };
            validate_name(a)?;
            Ok(ResolvedTarget {
                cwd: None,
                args: vec![
                    "--harness".into(),
                    h.to_string(),
                    "--account".into(),
                    a.to_string(),
                ],
            })
        }
    }
}

/// The full target resolution: pure cross-checks plus, for sub scope, the
/// subman account-existence check (a helpful 400 instead of a CLI error).
async fn resolve_target(
    state: &AppState,
    scope: Scope,
    workspace_root: &Option<String>,
    harness: &Option<String>,
    account: &Option<String>,
) -> Result<ResolvedTarget, PkgError> {
    let target = resolve_target_pure(&state.cfg.fs_root, scope, workspace_root, harness, account)?;
    if scope == Scope::Sub {
        let h = harness
            .as_deref()
            .expect("validated by resolve_target_pure");
        let a = account
            .as_deref()
            .expect("validated by resolve_target_pure");
        let provider =
            crate::subman::sub_provider(h).expect("sub harnesses always map to a provider");
        if !crate::subman::account_exists(state, provider, a).await? {
            return Err(PkgError::InvalidInput(format!(
                "no {provider} account named '{a}' — add one in Settings → Accounts"
            )));
        }
    }
    Ok(target)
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

pub(crate) fn home_dir() -> PathBuf {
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
) -> Result<CliRun, PkgError> {
    run_pkg_env(cfg, args, cwd, timeout, &[]).await
}

/// `run_pkg` plus extra env pairs — how git credentials reach the CLI's own
/// git children (promote) without ever touching argv.
pub(crate) async fn run_pkg_env(
    cfg: &crate::config::Config,
    args: &[&str],
    cwd: Option<&Path>,
    timeout: Duration,
    extra_env: &[(String, String)],
) -> Result<CliRun, PkgError> {
    run_bin_env(&pkg_bin(cfg)?, args, cwd, timeout, extra_env, None).await
}

/// A finished child, carrying the name of the binary that was run.
///
/// The runner is the only place that knows whether it just ran aciddog-pkg,
/// aciddog-subman, playwright, npm or git, and a bare `Output` drops that on
/// the floor — which is why `PkgError::CliFailed` could not name the child
/// and had to describe it as "command" (1e8a5ed). Bundling the two means no
/// call site has to restate the name, and none can pair the wrong name with
/// an output either: `json_result`/`text_result`/`cli_failure` read it off
/// the value they are already given (#18).
///
/// Every value of this type now comes from `run_bin_env`. The hand-rolled
/// constructor that stood here existed for exactly one caller — `pkgdraft`'s
/// own `draft_git`, which spawned git itself — and #27 moved that path onto
/// `crate::git`, which classifies its own failures and never produces a
/// `CliRun`. A constructor with no caller is an invitation to build one
/// beside the runner again.
pub(crate) struct CliRun {
    pub(crate) bin: String,
    pub(crate) output: std::process::Output,
}

/// Run an arbitrary pre-resolved binary with the same hermetic setup as the
/// aciddog-pkg runner (argv-only, ~/.local/bin prepended to PATH,
/// kill_on_drop, timeout, the git-config guard). Every sibling binary the
/// bridge runs goes through here — aciddog-pkg, aciddog-subman, playwright
/// and npm.
///
/// `stdin_data`, when present, is piped to the child so a secret never
/// appears in argv or `/proc/PID/cmdline` (the zai API key handed to
/// `aciddog-subman login`). It is written to completion *before* the child's
/// output is drained, which would deadlock against a child that fills a pipe
/// buffer before reading its own stdin — fine for the one caller, which
/// writes at most 512 bytes and gets a handful of lines back.
///
/// This used to have a near-verbatim fork in subman.rs whose only real
/// difference was that stdin pipe, and which silently omitted the git-config
/// guard below (#18).
pub(crate) async fn run_bin_env(
    bin: &Path,
    args: &[&str],
    cwd: Option<&Path>,
    timeout: Duration,
    extra_env: &[(String, String)],
    stdin_data: Option<&[u8]>,
) -> Result<CliRun, PkgError> {
    let dir = cwd.map(Path::to_path_buf).unwrap_or_else(home_dir);
    // Harness detection/version probing and npm-installed harnesses live in
    // ~/.local/bin; make sure the child sees it even if the bridge doesn't.
    let path = std::env::var("PATH").unwrap_or_default();
    let path = format!("{}:{}", home_dir().join(".local/bin").display(), path);
    let mut cmd = tokio::process::Command::new(bin);
    cmd.args(args)
        .current_dir(&dir)
        .env("PATH", path)
        // Spelled out rather than left to `Command::output`, which we no
        // longer call: the piped-stdin path has to spawn the child itself.
        // `null` (not `inherit`) is what `output` would have given us, and is
        // what keeps a child that decides to prompt from reading the bridge's
        // own stdin.
        .stdin(match stdin_data {
            Some(_) => std::process::Stdio::piped(),
            None => std::process::Stdio::null(),
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    // The child's own name, which is also what every failure downstream is
    // reported as: this is the only place that knows it.
    let name = bin
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    // Labelled by binary + subcommand, skipping flags and anything that is
    // plainly not a subcommand: the first argument is `-c` for the
    // `/bin/sh -c <script>` shape, and naming every such child "-c" — or
    // pasting a whole script into the log line — would defeat the point of
    // naming the child at all.
    let subcommand = args
        .iter()
        .find(|a| !a.starts_with('-') && !a.contains(char::is_whitespace))
        .copied()
        .unwrap_or_default();
    let label = format!("{name} {subcommand}");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    // Here, where the pairs go on, rather than as an argument to the guard: a
    // promote's `pkgcred::git_env` really does inject a `GIT_CONFIG_*` set, and
    // the debug line naming it — plus the warning when it lands on a longer
    // inherited one — belongs to the injection. The guard decides over the
    // effective set and never over this vector (#40).
    aciddog_common::gitconfig::log_injection(label.trim(), extra_env);
    // Every pkg/subman/pkgdraft/playwright child funnels through here, and
    // the CLIs run git themselves — so this is the one place that has to hold
    // for all of them: a GIT_CONFIG_COUNT naming a pair that is not there
    // (from an inherited set, or from a credential's own) makes git refuse
    // every command the CLI would run (t-51e53d5a3f64).
    let sealed = crate::gitcred::seal(cmd, label.trim());
    // The builder comes back only inside the spawn closure, which is also
    // where the piped stdin has to be written — the child is not reachable any
    // other way, and nothing in here can put another `env` pair on.
    let run = sealed.spawn_with(|mut cmd| async move {
        let mut child = cmd.spawn()?;
        if let Some(data) = stdin_data {
            use tokio::io::AsyncWriteExt;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(data).await?;
                // Dropping closes the pipe; the child reads the value to EOF.
            }
        }
        child.wait_with_output().await
    });
    match tokio::time::timeout(timeout, run).await {
        // A spawn or wait that errored: the child never produced a status, so
        // there is none to report — but there is still a binary that was
        // supposed to run, and naming it is the whole point of the failure.
        Ok(out) => out
            .map(|output| CliRun {
                bin: name.clone(),
                output,
            })
            .map_err(|e| PkgError::CliFailed {
                bin: name,
                status: None,
                stderr: e.to_string(),
            }),
        Err(_) => Err(PkgError::Timeout(format!(
            "{name} {} timed out after {}s",
            args.first().unwrap_or(&""),
            timeout.as_secs()
        ))),
    }
}

/// Read command: success ⇒ stdout parsed as JSON (the `--json` contract),
/// failure ⇒ CliFailed with sanitized output.
pub(crate) fn json_result(run: CliRun) -> Result<Value, PkgError> {
    if !run.output.status.success() {
        return Err(cli_failure(run));
    }
    serde_json::from_slice(&run.output.stdout).map_err(|e| PkgError::CliFailed {
        bin: run.bin,
        status: run.output.status.code(),
        stderr: format!("bad --json output: {e}"),
    })
}

/// Mutation: success ⇒ sanitized stdout tail (progress lines for the UI).
pub(crate) fn text_result(run: CliRun) -> Result<String, PkgError> {
    if !run.output.status.success() {
        return Err(cli_failure(run));
    }
    Ok(sanitize_cli_output(&run.output.stdout))
}

pub(crate) fn cli_failure(run: CliRun) -> PkgError {
    let text = if run.output.stderr.is_empty() {
        &run.output.stdout
    } else {
        &run.output.stderr
    };
    PkgError::CliFailed {
        status: run.output.status.code(),
        stderr: sanitize_cli_output(text),
        bin: run.bin,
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

/* ----------------------------- async pkg jobs ----------------------------- */

// Slow package-ish work (harness installs/updates, playwright CLI + browser
// installs) runs npm/vendor installers for minutes — far longer than any
// proxy in front of the bridge will hold a response open (the Cloudflare
// tunnel edge cuts at ~100s, which used to surface as 502s in the Settings
// UI). The POST starts a background job and returns `{job}` at once; clients
// poll GET /api/pkg/harness/job?id= (alias /api/playwright/job). In-memory
// only: a bridge restart forgets jobs (pollers surface that as an error).

#[derive(Clone, serde::Serialize)]
pub struct PkgJob {
    id: String,
    /// harness | playwright — who started it (UI display only).
    kind: String,
    action: String,
    /// What the action targets (harness names, browser names, npm package).
    /// Serialized as `harnesses` for wire-compat with the original client.
    #[serde(rename = "harnesses")]
    subjects: Vec<String>,
    status: String, // running | done | error
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

static PKG_JOBS: std::sync::Mutex<Vec<PkgJob>> = std::sync::Mutex::new(Vec::new());
const FINISHED_JOBS_KEPT: usize = 16;

/// The one rendering of a failed [`PkgError::CliFailed`], shared by the job
/// view and the HTTP mapping in `error.rs` so the two cannot drift.
///
/// It names the child, which is the whole point of #18: the same variant
/// reports aciddog-pkg, aciddog-subman, playwright, npm and the
/// package-draft `git`, and a refused `git push` rendered as "aciddog-pkg
/// exited with status 128" sends the reader to the wrong tool entirely
/// (1e8a5ed). The filesystem failures that used to share this variant are
/// `PkgError::Internal` now and never reach here, so `bin` is always a
/// process that really was run.
///
/// The no-status arm still avoids the word "killed": it covers a signal
/// *and* a spawn that failed, and "aciddog-subman was killed: No such file or
/// directory" would be a claim about the second that is not true.
pub(crate) fn cli_failed_text(bin: &str, status: Option<i32>, stderr: &str) -> String {
    match status {
        Some(s) => format!("{bin} exited with status {s}: {stderr}"),
        None => format!("{bin} failed: {stderr}"),
    }
}

/// The job-facing rendering of a PkgError (mirrors the ApiError mapping).
pub(crate) fn pkg_error_text(e: &PkgError) -> String {
    match e {
        PkgError::InvalidInput(m) | PkgError::Timeout(m) | PkgError::Internal(m) => m.clone(),
        PkgError::NotInstalled(b) => format!("'{b}' is not installed"),
        PkgError::CliFailed {
            bin,
            status,
            stderr,
        } => cli_failed_text(bin, *status, stderr),
        PkgError::Fs(_) => "filesystem error".into(),
    }
}

/// Register + spawn one background job. One at a time across kinds: every
/// caller's work writes the same ~/.local prefix (and takes pkg_lock inside
/// its future anyway), and the UI disables its buttons while busy.
pub(crate) fn start_job<F>(
    kind: &str,
    action: &str,
    subjects: Vec<String>,
    work: F,
) -> Result<String, PkgError>
where
    F: std::future::Future<Output = Result<String, PkgError>> + Send + 'static,
{
    let id = crate::testrunner::new_run_id("hj");
    {
        let mut jobs = PKG_JOBS.lock().unwrap();
        if jobs.iter().any(|j| j.status == "running") {
            return Err(PkgError::InvalidInput(
                "another install/update job is already running — wait for it to finish".into(),
            ));
        }
        let finished = jobs.len().saturating_sub(FINISHED_JOBS_KEPT);
        jobs.drain(..finished);
        jobs.push(PkgJob {
            id: id.clone(),
            kind: kind.to_string(),
            action: action.to_string(),
            subjects,
            status: "running".into(),
            output: None,
            error: None,
        });
    }
    let job_id = id.clone();
    tokio::spawn(async move {
        let result = work.await;
        let mut jobs = PKG_JOBS.lock().unwrap();
        if let Some(job) = jobs.iter_mut().find(|j| j.id == job_id) {
            match result {
                Ok(output) => {
                    job.status = "done".into();
                    job.output = Some(output);
                }
                Err(e) => {
                    job.status = "error".into();
                    job.error = Some(pkg_error_text(&e));
                }
            }
        }
    });
    Ok(id)
}

/// Harness install/update work: run aciddog-pkg under pkg_lock, then bust
/// the caches (install/update auto-discover tools).
fn start_harness_job(
    state: &AppState,
    action: &str,
    harnesses: Vec<String>,
    args: Vec<String>,
) -> Result<String, PkgError> {
    let state = state.clone();
    start_job("harness", action, harnesses, async move {
        let result = async {
            let _lock = state.pkg_lock.lock().await;
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let out = run_pkg(&state.cfg, &args, None, slow(&state.cfg)).await?;
            text_result(out)
        }
        .await;
        invalidate_harness_tools();
        invalidate_harness_list();
        result
    })
}

#[derive(Deserialize)]
pub struct JobQ {
    id: String,
}

/// GET /api/pkg/harness/job?id= (alias /api/playwright/job) — poll a job.
pub async fn job_handler(_auth: AuthUser, Query(q): Query<JobQ>) -> Result<Json<Value>, ApiError> {
    let jobs = PKG_JOBS.lock().unwrap();
    let job = jobs
        .iter()
        .find(|j| j.id == q.id)
        .ok_or_else(|| ApiError::not_found("unknown job (bridge restarted?)"))?;
    serde_json::to_value(job)
        .map(Json)
        .map_err(|e| ApiError::internal(format!("serialize job: {e}")))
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
    let id = start_harness_job(
        &state,
        "install",
        vec![body.harness.clone()],
        vec!["harness".into(), "install".into(), body.harness.clone()],
    )?;
    Ok(Json(json!({ "job": id })))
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
    let mut args: Vec<String> = vec!["harness".into(), "update".into()];
    args.extend(body.harnesses.iter().cloned());
    let id = start_harness_job(&state, "update", body.harnesses.clone(), args)?;
    Ok(Json(json!({ "job": id })))
}

/// The per-repo credential env for a pkg invocation that may touch the
/// network (clones/fetches of package repos).
pub(crate) fn repo_cred_env(cfg: &crate::config::Config) -> Vec<(String, String)> {
    crate::pkgcred::env_for_all(&cfg.gitcred_dir)
}

pub async fn repos_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let out = run_pkg(&state.cfg, &["repo", "list", "--json"], None, FAST_TIMEOUT).await?;
    let mut v = json_result(out)?;
    // Join the bridge-side credential assignments onto the CLI's rows.
    let assigned = crate::pkgcred::assignments(&state.cfg.gitcred_dir);
    if let Some(rows) = v["repos"].as_array_mut() {
        for row in rows {
            let name = row["name"].as_str().unwrap_or_default();
            if let Some(a) = assigned.iter().find(|a| a.name == name) {
                row["credential"] = json!(a.credential);
            }
        }
    }
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct RepoAddBody {
    url: String,
    #[serde(default)]
    name: Option<String>,
    /// Optional gitcred store entry for cloning/fetching this repo
    /// (https sources only) — remembered for every later operation.
    #[serde(default)]
    credential: Option<String>,
}

pub async fn repo_add_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<RepoAddBody>,
) -> Result<Json<Value>, ApiError> {
    let url = parse_repo_url(&body.url, &state.cfg.fs_root)?;
    let credential = match body
        .credential
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => {
            validate_name(name)?;
            if !url.starts_with("https://") {
                return Err(PkgError::InvalidInput(
                    "credentials only apply to https repo sources".into(),
                )
                .into());
            }
            // Fail now, not at clone time, when the credential is unusable.
            crate::gitcred::load(&state.cfg.gitcred_dir, name)
                .map_err(|e| PkgError::InvalidInput(format!("credential: {e:?}")))?;
            Some(name.to_string())
        }
        None => None,
    };
    let mut args = vec!["repo", "add", url.as_str()];
    if let Some(name) = &body.name {
        validate_name(name)?;
        args.extend(["--name", name]);
    }
    // Existing assignments plus the candidate (not yet persisted).
    let mut env = repo_cred_env(&state.cfg);
    if let Some(cred) = &credential {
        env = crate::pkgcred::git_env(&state.cfg.gitcred_dir, &{
            let mut pairs: Vec<(String, String)> =
                crate::pkgcred::assignments(&state.cfg.gitcred_dir)
                    .into_iter()
                    .map(|a| (a.url, a.credential))
                    .collect();
            pairs.push((url.clone(), cred.clone()));
            pairs
        });
    }
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg_env(&state.cfg, &args, None, slow(&state.cfg), &env).await?;
    let output = text_result(out)?;
    // Persist the assignment under the repo's real name (the CLI may derive
    // it from the manifest when --name wasn't given).
    if let Some(cred) = &credential {
        let list = run_pkg(&state.cfg, &["repo", "list", "--json"], None, FAST_TIMEOUT).await?;
        let v = json_result(list)?;
        let name = v["repos"]
            .as_array()
            .and_then(|rows| {
                rows.iter()
                    .find(|r| r["url"].as_str() == Some(url.as_str()))
                    .and_then(|r| r["name"].as_str().map(str::to_owned))
            })
            .or(body.name.clone());
        match name {
            Some(name) => crate::pkgcred::assign(&state.cfg.gitcred_dir, &name, &url, cred)?,
            None => {
                tracing::warn!(url = %url, "added repo not found in list; credential not remembered")
            }
        }
    }
    Ok(Json(json!({ "output": output })))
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
    // Keep the authoring checkout lifecycle aligned with the configured
    // repository. Lock ordering matches pkgdraft: draft before pkg.
    let draft = state.cfg.pkg_drafts_dir.join(&body.name);
    let draft_lock = state.git_locks.repo(&draft);
    let _draft_lock = draft_lock.lock().await;
    let _pkg_lock = state.pkg_lock.lock().await;
    let out = run_pkg(
        &state.cfg,
        &["repo", "remove", &body.name],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    let output = text_result(out)?;
    crate::pkgcred::unassign(&state.cfg.gitcred_dir, &body.name)?;
    if draft.exists() {
        std::fs::remove_dir_all(&draft).map_err(|e| {
            PkgError::Internal(format!(
                "removed repository, but could not remove draft {}: {e}",
                draft.display()
            ))
        })?;
    }
    Ok(Json(json!({ "output": output })))
}

pub async fn repo_refresh_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let env = repo_cred_env(&state.cfg);
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg_env(
        &state.cfg,
        &["repo", "refresh"],
        None,
        slow(&state.cfg),
        &env,
    )
    .await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

#[derive(Deserialize)]
pub struct ScopeQ {
    scope: Scope,
    #[serde(default)]
    workspace_root: Option<String>,
    /// Sub scope: the pair's harness.
    #[serde(default)]
    harness: Option<String>,
    /// Sub scope: the pair's subscription account.
    #[serde(default)]
    account: Option<String>,
}

/// GET /api/pkg/packages?scope=user|project|sub[&workspace_root=…][&harness=…&account=…]
pub async fn packages_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ScopeQ>,
) -> Result<Json<Value>, ApiError> {
    let target = resolve_target(&state, q.scope, &q.workspace_root, &q.harness, &q.account).await?;
    let mut args = vec!["list", "--json", "--scope", q.scope.as_str()];
    args.extend(target.args.iter().map(String::as_str));
    let out = run_pkg(&state.cfg, &args, target.cwd.as_deref(), FAST_TIMEOUT).await?;
    Ok(Json(json_result(out)?))
}

/// GET /api/pkg/subs — every (harness, account) pair with per-subscription
/// packages installed.
pub async fn subs_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let out = run_pkg(&state.cfg, &["sub", "list", "--json"], None, FAST_TIMEOUT).await?;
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
    // info resolves the package (may clone a missing repo or external).
    let env = repo_cred_env(&state.cfg);
    let out = run_pkg_env(
        &state.cfg,
        &["info", &q.package, "--json"],
        None,
        FAST_TIMEOUT,
        &env,
    )
    .await?;
    Ok(Json(json_result(out)?))
}

/// Sub scope carries the singular pair fields (`harness`/`account`); the
/// plural `harnesses` deploy restriction is redundant there and rejected to
/// keep the two from being confused.
fn reject_harness_restriction_for_sub(scope: Scope, harnesses: &[String]) -> Result<(), PkgError> {
    if scope == Scope::Sub && !harnesses.is_empty() {
        return Err(PkgError::InvalidInput(
            "sub scope targets exactly its pair's harness — use the singular 'harness' field, \
             not 'harnesses'"
                .into(),
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
pub struct InstallBody {
    package: String,
    scope: Scope,
    #[serde(default)]
    workspace_root: Option<String>,
    /// Deploy restriction (user/project scope).
    #[serde(default)]
    harnesses: Vec<String>,
    /// Sub scope: the pair's harness.
    #[serde(default)]
    harness: Option<String>,
    /// Sub scope: the pair's subscription account.
    #[serde(default)]
    account: Option<String>,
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
    reject_harness_restriction_for_sub(body.scope, &body.harnesses)?;
    let target = resolve_target(
        &state,
        body.scope,
        &body.workspace_root,
        &body.harness,
        &body.account,
    )
    .await?;
    let mut args = vec![
        "install",
        body.package.as_str(),
        "--scope",
        body.scope.as_str(),
    ];
    for h in &body.harnesses {
        args.extend(["--harness", h]);
    }
    args.extend(target.args.iter().map(String::as_str));
    if body.no_deploy {
        args.push("--no-deploy");
    }
    let env = repo_cred_env(&state.cfg);
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg_env(
        &state.cfg,
        &args,
        target.cwd.as_deref(),
        slow(&state.cfg),
        &env,
    )
    .await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

#[derive(Deserialize)]
pub struct RemoveBody {
    package: String,
    scope: Scope,
    #[serde(default)]
    workspace_root: Option<String>,
    /// Sub scope: the pair's harness.
    #[serde(default)]
    harness: Option<String>,
    /// Sub scope: the pair's subscription account.
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    keep_files: bool,
}

pub async fn remove_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<RemoveBody>,
) -> Result<Json<Value>, ApiError> {
    validate_pkg_spec(&body.package)?;
    let target = resolve_target(
        &state,
        body.scope,
        &body.workspace_root,
        &body.harness,
        &body.account,
    )
    .await?;
    let mut args = vec![
        "remove",
        body.package.as_str(),
        "--scope",
        body.scope.as_str(),
    ];
    args.extend(target.args.iter().map(String::as_str));
    if body.keep_files {
        args.push("--keep-files");
    }
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(&state.cfg, &args, target.cwd.as_deref(), slow(&state.cfg)).await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

#[derive(Deserialize)]
pub struct UpdateBody {
    #[serde(default)]
    packages: Vec<String>,
    scope: Scope,
    #[serde(default)]
    workspace_root: Option<String>,
    /// Sub scope: the pair's harness.
    #[serde(default)]
    harness: Option<String>,
    /// Sub scope: the pair's subscription account.
    #[serde(default)]
    account: Option<String>,
}

pub async fn update_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<UpdateBody>,
) -> Result<Json<Value>, ApiError> {
    for p in &body.packages {
        validate_pkg_spec(p)?;
    }
    let target = resolve_target(
        &state,
        body.scope,
        &body.workspace_root,
        &body.harness,
        &body.account,
    )
    .await?;
    let mut args = vec!["update"];
    args.extend(body.packages.iter().map(String::as_str));
    args.extend(["--scope", body.scope.as_str()]);
    args.extend(target.args.iter().map(String::as_str));
    let env = repo_cred_env(&state.cfg);
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg_env(
        &state.cfg,
        &args,
        target.cwd.as_deref(),
        slow(&state.cfg),
        &env,
    )
    .await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

#[derive(Deserialize)]
pub struct DeployBody {
    #[serde(default)]
    packages: Vec<String>,
    /// Deploy restriction (user/project scope).
    #[serde(default)]
    harnesses: Vec<String>,
    scope: Scope,
    #[serde(default)]
    workspace_root: Option<String>,
    /// Sub scope: the pair's harness.
    #[serde(default)]
    harness: Option<String>,
    /// Sub scope: the pair's subscription account.
    #[serde(default)]
    account: Option<String>,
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
    reject_harness_restriction_for_sub(body.scope, &body.harnesses)?;
    let target = resolve_target(
        &state,
        body.scope,
        &body.workspace_root,
        &body.harness,
        &body.account,
    )
    .await?;
    let mut args = vec![op];
    args.extend(body.packages.iter().map(String::as_str));
    for h in &body.harnesses {
        args.extend(["--harness", h]);
    }
    args.extend(["--scope", body.scope.as_str()]);
    args.extend(target.args.iter().map(String::as_str));
    if body.force {
        args.push("--force");
    }
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg(&state.cfg, &args, target.cwd.as_deref(), slow(&state.cfg)).await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

/// GET /api/pkg/status — drift report per target: which deployed packages
/// have locally modified/added/deleted files. No network I/O in the CLI, no
/// pkg_lock (read-only), so the panel can call it on every load.
pub async fn status_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ScopeQ>,
) -> Result<Json<Value>, ApiError> {
    let target = resolve_target(&state, q.scope, &q.workspace_root, &q.harness, &q.account).await?;
    let mut args = vec!["status", "--json", "--scope", q.scope.as_str()];
    args.extend(target.args.iter().map(String::as_str));
    let out = run_pkg(&state.cfg, &args, target.cwd.as_deref(), FAST_TIMEOUT).await?;
    Ok(Json(json_result(out)?))
}

#[derive(Deserialize)]
pub struct PromoteBody {
    package: String,
    scope: Scope,
    #[serde(default)]
    workspace_root: Option<String>,
    /// Sub scope: the pair's harness.
    #[serde(default)]
    harness: Option<String>,
    /// Sub scope: the pair's subscription account.
    #[serde(default)]
    account: Option<String>,
    #[serde(default)]
    bump: Option<String>,
    #[serde(default)]
    message: Option<String>,
    /// Optional gitcred credential name for the push (empty = ambient).
    #[serde(default)]
    credential: Option<String>,
}

/// POST /api/pkg/promote — push a package's local edits back to its source
/// repo. Credentials travel as env only (never argv), same as workspace repo
/// git operations.
pub async fn promote_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<PromoteBody>,
) -> Result<Json<Value>, ApiError> {
    validate_pkg_spec(&body.package)?;
    let bump = body.bump.as_deref().unwrap_or("patch");
    if !["patch", "minor", "major", "none"].contains(&bump) {
        return Err(PkgError::InvalidInput(format!("invalid bump '{bump}'")).into());
    }
    let message = match body.message.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(m) => {
            if m.len() > 500 || m.chars().any(|c| c.is_control() && c != '\n') {
                return Err(PkgError::InvalidInput(
                    "commit message: max 500 chars, no control characters".into(),
                )
                .into());
            }
            Some(m.to_string())
        }
    };
    let extra_env = match body
        .credential
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(name) => {
            validate_name(name)?;
            crate::gitrepo::cred_env(&state.cfg, Some(name))
                .map_err(|e| PkgError::InvalidInput(format!("credential: {e:?}")))?
                .map(|c| c.as_env_pairs())
                .unwrap_or_default()
        }
        // No explicit credential: fall back to the per-repo assignments (the
        // package's source repo is one of them), same as install/update.
        None => repo_cred_env(&state.cfg),
    };
    let target = resolve_target(
        &state,
        body.scope,
        &body.workspace_root,
        &body.harness,
        &body.account,
    )
    .await?;
    let mut args = vec![
        "promote",
        body.package.as_str(),
        "--scope",
        body.scope.as_str(),
        "--bump",
        bump,
    ];
    args.extend(target.args.iter().map(String::as_str));
    if let Some(m) = &message {
        args.extend(["--message", m]);
    }
    let _lock = state.pkg_lock.lock().await;
    let out = run_pkg_env(
        &state.cfg,
        &args,
        target.cwd.as_deref(),
        slow(&state.cfg),
        &extra_env,
    )
    .await?;
    Ok(Json(json!({ "output": text_result(out)? })))
}

/* --------------------------------- tests --------------------------------- */

/// `pub(crate)` for the two `git_config_probe`/`assert_the_child_set_was_repaired`
/// helpers alone: subman.rs proves the same guard over the same runner
/// through its own entry point, and a second copy of the assertion is exactly
/// the duplication #18 exists to remove.
#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    fn test_root(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("aciddog-pkg-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::canonicalize(&root).unwrap()
    }

    /// The script the guard tests run: dump the child's own `GIT_CONFIG_*`
    /// view, then make git actually do something with it. It `cd`s rather
    /// than relying on the runner's CWD, because the subman entry point does
    /// not take one — and a `git init` landing in the real `$HOME` is not a
    /// test.
    pub(crate) fn git_config_probe(root: &Path) -> String {
        format!(
            "cd '{0}' && env | grep '^GIT_CONFIG_' > '{0}/env.txt'; git init -q repo && git -C repo rev-parse --git-dir",
            root.display()
        )
    }

    /// The invariant, asserted rather than a number: what the contiguous
    /// prefix comes to depends on the env the test itself runs under.
    pub(crate) fn assert_the_child_set_was_repaired(root: &Path) {
        let dumped = std::fs::read_to_string(root.join("env.txt")).unwrap_or_default();
        let effective = aciddog_common::gitconfig::protocol_vars(
            dumped
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string())),
        );
        assert_ne!(
            effective
                .get(aciddog_common::gitconfig::COUNT)
                .map(String::as_str),
            Some("20"),
            "the declared count survived: {effective:?}"
        );
        assert_eq!(
            aciddog_common::gitconfig::inspect(&effective),
            None,
            "the child's set still needs repairing: {effective:?}"
        );
    }

    /// Every pkg, subman, pkgdraft and playwright child funnels through
    /// `run_bin_env`, and the CLIs run git themselves — a `GIT_CONFIG_COUNT`
    /// naming pairs that are not there would cost them every one of those
    /// commands (t-51e53d5a3f64).
    #[tokio::test]
    async fn run_bin_env_repairs_a_truncated_git_config_set() {
        let root = test_root("gitconfig");
        // Over-count with no pairs of its own: fatal to git as it stands.
        let out = run_bin_env(
            Path::new("/bin/sh"),
            &["-c", &git_config_probe(&root)],
            Some(&root),
            Duration::from_secs(30),
            &[("GIT_CONFIG_COUNT".to_string(), "20".to_string())],
            None,
        )
        .await
        .expect("run sh");
        assert!(
            out.output.status.success(),
            "git failed in the child: {}",
            String::from_utf8_lossy(&out.output.stderr)
        );
        assert_the_child_set_was_repaired(&root);
    }

    /// The stdin pipe is the one capability the deleted subman fork had that
    /// the shared runner did not, and it exists so a secret never reaches
    /// argv (`aciddog-subman login zai --api-key -`). Nothing else in the
    /// bridge reads a child's stdin, so it is worth proving the bytes arrive
    /// and the pipe is closed — a child blocked reading to EOF would hang
    /// until the timeout instead of failing (#18).
    #[tokio::test]
    async fn run_bin_env_pipes_stdin_and_closes_it() {
        let root = test_root("stdin");
        let out = run_bin_env(
            Path::new("/bin/sh"),
            &["-c", "cat"],
            Some(&root),
            Duration::from_secs(30),
            &[],
            Some(b"sk-not-a-real-key"),
        )
        .await
        .expect("run sh");
        assert!(out.output.status.success());
        assert_eq!(
            String::from_utf8_lossy(&out.output.stdout),
            "sk-not-a-real-key"
        );

        // Without a value the child gets /dev/null, not the bridge's own
        // stdin — a CLI that decides to prompt must reach EOF immediately.
        let out = run_bin_env(
            Path::new("/bin/sh"),
            &["-c", "cat"],
            Some(&root),
            Duration::from_secs(30),
            &[],
            None,
        )
        .await
        .expect("run sh");
        assert!(out.output.status.success());
        assert!(out.output.stdout.is_empty());
    }

    /// The end of the thread #18 pulled: the runner is the only place that
    /// knows which binary it just ran, and this proves the name survives its
    /// return, `text_result`'s failure path and the rendering — rather than
    /// being reconstructed from a constant somewhere, which is what made
    /// every failure read as aciddog-pkg.
    #[tokio::test]
    async fn a_failed_child_is_reported_under_its_own_name() {
        let root = test_root("identity");
        let run = run_bin_env(
            Path::new("/bin/sh"),
            &["-c", "echo 'it went wrong' >&2; exit 3"],
            Some(&root),
            Duration::from_secs(30),
            &[],
            None,
        )
        .await
        .expect("run sh");
        assert_eq!(run.bin, "sh");

        let Err(e) = text_result(run) else {
            panic!("a status of 3 is not a success");
        };
        let text = pkg_error_text(&e);
        assert_eq!(text, "sh exited with status 3: it went wrong");
        assert!(
            !text.contains("aciddog-pkg"),
            "named the module's own CLI for another binary's failure: {text}"
        );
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
    fn scope_target_cross_check() {
        let root = test_root("scope-dir");
        std::fs::create_dir(root.join("ws")).unwrap();
        let ws = root.join("ws").display().to_string();
        let none: Option<String> = None;
        let resolve = |scope, wsr: &Option<String>, h: &Option<String>, a: &Option<String>| {
            resolve_target_pure(&root, scope, wsr, h, a)
        };

        // user/project: the original scope↔root rules.
        assert!(resolve(Scope::User, &None, &none, &none)
            .unwrap()
            .cwd
            .is_none());
        assert!(resolve(Scope::User, &Some("".into()), &none, &none).is_ok());
        assert!(resolve(Scope::User, &Some(ws.clone()), &none, &none).is_err());
        assert!(resolve(Scope::Project, &Some(ws.clone()), &none, &none)
            .unwrap()
            .cwd
            .is_some());
        assert!(resolve(Scope::Project, &None, &none, &none).is_err());
        assert!(resolve(Scope::Project, &Some("/etc".into()), &none, &none).is_err());
        std::fs::write(root.join("file"), "x").unwrap();
        let file = root.join("file").display().to_string();
        assert!(resolve(Scope::Project, &Some(file), &none, &none).is_err());

        // harness/account are sub-only fields.
        assert!(resolve(Scope::User, &None, &Some("claude".into()), &none).is_err());
        assert!(resolve(
            Scope::Project,
            &Some(ws.clone()),
            &none,
            &Some("work".into())
        )
        .is_err());

        // sub: harness must be sub-capable, account required + validated.
        let t = resolve(
            Scope::Sub,
            &None,
            &Some("claude".into()),
            &Some("work".into()),
        )
        .unwrap();
        assert!(t.cwd.is_none());
        assert_eq!(t.args, vec!["--harness", "claude", "--account", "work"]);
        assert!(resolve(Scope::Sub, &None, &Some("claude".into()), &none).is_err());
        assert!(resolve(Scope::Sub, &None, &none, &Some("work".into())).is_err());
        assert!(resolve(
            Scope::Sub,
            &None,
            &Some("copilot".into()),
            &Some("work".into())
        )
        .is_err());
        assert!(resolve(
            Scope::Sub,
            &None,
            &Some("claude".into()),
            &Some("-x".into())
        )
        .is_err());
        assert!(resolve(
            Scope::Sub,
            &Some(ws),
            &Some("claude".into()),
            &Some("work".into())
        )
        .is_err());

        // The plural deploy restriction is rejected for sub scope.
        assert!(reject_harness_restriction_for_sub(Scope::Sub, &["claude".into()]).is_err());
        assert!(reject_harness_restriction_for_sub(Scope::Sub, &[]).is_ok());
        assert!(reject_harness_restriction_for_sub(Scope::User, &["claude".into()]).is_ok());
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

    /// Deliberately **not** on `config::testing::write_executable`: nothing
    /// execs this file — `find_binary` only stats it — so it has no `ETXTBSY`
    /// exposure (#22), and the mode flip 0o644 → 0o755 *is* the subject here,
    /// which a writer that always chmods 755 could not express.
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
