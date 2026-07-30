use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use wcl_lang::{Document, Value};

use crate::sessions::HARNESSES;

/// An agent definition declared in `workspace.wcl`:
///
/// ```wcl
/// agent "testbot" {
///   harness = "claude"
///   model = "claude-sonnet-5"
///   prompt = "You are testbot."
///   task_worktree = false
///   pinned = true
/// }
/// ```
///
/// Instances are spawned from a definition via
/// `aciddog-run run --detach --agent-name <name> …`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentDef {
    pub name: String,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system_prompt_mode: Option<crate::runner_defaults::SystemPromptMode>,
    /// aciddog-subman account instances run under (provider implied by the
    /// harness); None = the globally active account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<String>,
    /// Vault capabilities injected into instances of this definition.
    #[serde(default)]
    pub vaults: Vec<VaultGrant>,
    /// Harness tool ids disabled for instances of this definition (ids from
    /// `aciddog-pkg harness tools`; unknown ids are kept — dropping them
    /// would silently widen permissions).
    #[serde(default)]
    pub disabled_tools: Vec<String>,
    /// Stable registered remote-machine grants for this definition.
    #[serde(default)]
    pub remotes: Vec<RemoteGrant>,
    /// aciddog bridge-API capability ("meta agent"): instances are spawned
    /// with `$ACIDDOG_TOKEN`/`$ACIDDOG_URL` and the bridge enforces the
    /// scope. Absent = no API access at all.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api: Option<ApiGrant>,
    /// Keep one workspace-scoped instance running continuously.
    #[serde(default)]
    pub pinned: bool,
    /// Launch task-owned instances inside the task's assigned worktree.
    /// False is intended for merge/review agents that operate from main.
    #[serde(default = "default_true")]
    pub task_worktree: bool,
    /// Give this definition a persistent task-daemon mailbox (mail can be
    /// addressed to it; unread mail spawns a mail-worker instance). False =
    /// the definition is unaddressable and never mail-woken.
    #[serde(default = "default_true")]
    pub mailbox: bool,
    /// Surface this definition as a workspace sidebar entry (above Boards)
    /// that opens/focuses its running instance.
    #[serde(default)]
    pub leader: bool,
}

/// How far an agent definition's aciddog-API capability reaches.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApiScope {
    /// Only the workspace the definition lives in. Every installation-wide
    /// route is refused.
    Workspace,
    /// The whole installation — equivalent to a logged-in user.
    Global,
}

impl ApiScope {
    pub fn as_str(self) -> &'static str {
        match self {
            ApiScope::Workspace => "workspace",
            ApiScope::Global => "global",
        }
    }

    pub fn parse(value: &str) -> Option<ApiScope> {
        match value {
            "workspace" => Some(ApiScope::Workspace),
            "global" => Some(ApiScope::Global),
            _ => None,
        }
    }
}

/// `api { scope = "workspace" }` inside an `agent` block. One grant per
/// definition, full read+write inside the scope (there is no read/write axis).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ApiGrant {
    pub scope: ApiScope,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RemoteGrant {
    pub machine: String,
    #[serde(default)]
    pub elevation: bool,
    #[serde(default)]
    pub interactive: bool,
    #[serde(default)]
    pub blocked_commands: Vec<String>,
}

pub const DEFAULT_SCRIPT_TIMEOUT_SECS: u64 = 600;

fn default_script_timeout() -> u64 {
    DEFAULT_SCRIPT_TIMEOUT_SECS
}

/// A deterministic shell command bound to a task-board column, and — when
/// `mailbox` is set — to a task-daemon mailbox: each incoming message runs
/// the command once (message in `ACIDDOG_MAIL_*` env), acked on exit 0.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScriptDef {
    pub name: String,
    pub command: String,
    #[serde(default = "default_script_timeout")]
    pub timeout_secs: u64,
    #[serde(default)]
    pub mailbox: bool,
}

pub const DEFAULT_TEST_TIMEOUT_SECS: u64 = 3600;

fn default_test_timeout() -> u64 {
    DEFAULT_TEST_TIMEOUT_SECS
}

/// A long-running test suite declared in `workspace.wcl` (e2e/UI tests not
/// tied to a task — usually a justfile recipe):
///
/// ```wcl
/// test "e2e-ui" {
///   command = "just e2e"
///   repo = "myapp"
///   dir = "web"
///   timeout = 5400
///   env = ["HEADLESS=1"]
/// }
/// ```
///
/// The command runs on the host in the repo's main checkout (`repo`/`dir`
/// pick the cwd; absent = workspace root).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TestDef {
    pub name: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(default = "default_test_timeout")]
    pub timeout_secs: u64,
    /// `KEY=VALUE` pairs exported before the command runs.
    #[serde(default)]
    pub env: Vec<String>,
}

/// An `env` entry: `KEY=VALUE` with a POSIX identifier key (structurally
/// excludes option injection and whitespace keys).
pub(crate) fn valid_env_pair(s: &str) -> bool {
    s.split_once('=').is_some_and(|(key, _)| {
        !key.is_empty()
            && key
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
            && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// An inbound webhook declared in `workspace.wcl`:
///
/// ```wcl
/// webhook "gh-actions" {
///   to = "user"
///   secret_file = "~/.config/aciddog-web/webhooks/gh-actions.secret"
///   event = "workflow_run"
///   filters = ["action=completed", "workflow_run.conclusion=failure"]
/// }
/// ```
///
/// Served at `POST /api/webhook/<workspace>/<name>`; a verified, filtered
/// delivery lands as task-daemon mail in the `to` mailbox (`user` or a
/// mailbox-enabled agent/script definition name — resolved at delivery time,
/// not parse time, so a block whose target doesn't exist yet still survives
/// wcl rewrites). `secret_file` is a path (never inline secret material —
/// this file lives where agents run).
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct WebhookDef {
    pub name: String,
    pub to: String,
    pub secret_file: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
    /// `dotted.path=value` payload-equality filters; all must match.
    #[serde(default)]
    pub filters: Vec<String>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// A scheduled job declared in `workspace.wcl`:
///
/// ```wcl
/// cron "morning-report" {
///   schedule = "0 9 * * 1-5"   // or: every = "15m" (exactly one trigger)
///   script = "gen-report"      // exactly one action: script | mail | ticket
/// }
/// cron "interval-ping" {
///   every = "15m"
///   mail {
///     to = "user"
///     body = "Check the dashboards."
///   }
/// }
/// ```
///
/// The bridge's scheduler ([`crate::cron`]) re-reads definitions every minute,
/// so hand edits take effect without a restart. `script` names a workspace
/// [`ScriptDef`] and `mail.to` a mailbox (`user` or a definition name) — both
/// resolved at fire time, like webhook targets, so a job whose target doesn't
/// exist yet still survives wcl rewrites.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CronDef {
    pub name: String,
    /// 5-field cron expression (minute hour dom month dow), local time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schedule: Option<String>,
    /// Simple interval: `<n>m` | `<n>h` | `<n>d`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub every: Option<String>,
    /// Run a workspace script definition (by name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
    /// Send task-daemon mail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail: Option<CronMail>,
    /// Create a kanban ticket.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ticket: Option<CronTicket>,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CronMail {
    /// `user` or a mailbox-enabled agent/script definition name.
    pub to: String,
    pub body: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CronTicket {
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// Target column id; absent = the board's first column.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    /// Target board id; absent = the workspace's default board.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub board: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VaultGrant {
    /// `global/<name>` or `workspace/<name>`.
    pub vault: String,
    /// `read` or `write`.
    pub access: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VaultDef {
    pub name: String,
}

/// A git repository declared in `workspace.wcl`:
///
/// ```wcl
/// repo "aciddog" {
///   url = "https://github.com/you/aciddog.git"
///   credential = "gh-work"
/// }
/// ```
///
/// The checkout lives at `<workspace root>/<name>`; worktrees under
/// `<workspace root>/<name>/.tree/<wt-name>`. `credential` names an entry in
/// the bridge's git-credential store — never secret material.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RepoDef {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// A package declared in `workspace.wcl` (desired state — the bridge's
/// package sync converges the workspace to this list via `aciddog-pkg sync`):
///
/// ```wcl
/// package "rust-dev" {
///   repo = "core"        // optional source repo qualifier
///   version = "1.2.3"    // optional pin ([repo/]name[@version] spec parts)
///   into = "myrepo"      // deploy into this workspace repo (default: workspace root)
///   worktrees = false    // with `into`: also deploy into each worktree (default true)
///   git_exclude = false  // hide deployed files from git status (default true)
/// }
/// ```
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct PackageDecl {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub into: Option<String>,
    #[serde(default = "default_true")]
    pub worktrees: bool,
    #[serde(default = "default_true")]
    pub git_exclude: bool,
}

fn default_true() -> bool {
    true
}

/// Names of the leader agent definitions (the workspace sidebar entries).
pub fn leader_names(agents: &[AgentDef]) -> Vec<String> {
    agents
        .iter()
        .filter(|agent| agent.leader)
        .map(|agent| agent.name.clone())
        .collect()
}

impl PackageDecl {
    /// The `[repo/]name[@version]` spec `aciddog-pkg` consumes.
    pub fn spec(&self) -> String {
        let mut s = String::new();
        if let Some(repo) = &self.repo {
            s.push_str(repo);
            s.push('/');
        }
        s.push_str(&self.name);
        if let Some(version) = &self.version {
            s.push('@');
            s.push_str(version);
        }
        s
    }
}

/// The version/tag grammar shared with the bridge's pkg spec validation:
/// alphanumeric start, then [A-Za-z0-9._-], max 64 — structurally excludes
/// a leading `-` (option injection) and path separators.
pub(crate) fn valid_version_tag(s: &str) -> bool {
    s.len() <= 64
        && s.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

#[derive(Debug, Clone)]
pub struct StoredWorkspace {
    pub id: String,
    pub name: String,
    pub root: PathBuf,
    pub agents: Vec<AgentDef>,
    pub scripts: Vec<ScriptDef>,
    pub tests: Vec<TestDef>,
    pub vaults: Vec<VaultDef>,
    pub repos: Vec<RepoDef>,
    pub packages: Vec<PackageDecl>,
    pub webhooks: Vec<WebhookDef>,
    pub crons: Vec<CronDef>,
}

pub fn discover(base: &Path) -> Result<Vec<StoredWorkspace>> {
    std::fs::create_dir_all(base)
        .with_context(|| format!("create workspace directory {}", base.display()))?;
    let mut out = Vec::new();
    for entry in std::fs::read_dir(base)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                tracing::warn!("workspace entry: {e}");
                continue;
            }
        };
        let root = entry.path();
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(_) => continue,
        };
        if !kind.is_dir() || kind.is_symlink() {
            continue;
        }
        let config = root.join("workspace.wcl");
        if !config.is_file() {
            continue;
        }
        match read(&root) {
            Ok(ws) => out.push(ws),
            Err(e) => tracing::warn!(path = %config.display(), "skipping invalid workspace: {e:#}"),
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

pub fn read(root: &Path) -> Result<StoredWorkspace> {
    let config = root.join("workspace.wcl");
    let doc = Document::from_file(&config)
        .map_err(|e| anyhow::anyhow!("{e:?}"))
        .with_context(|| format!("parse {}", config.display()))?;
    let block = doc.get("workspace").context("missing workspace block")?;
    let id = block
        .child("id")
        .and_then(|v| v.value().ok())
        .as_ref()
        .and_then(as_string)
        .context("workspace.id must be a string")?;
    let name = block
        .child("name")
        .and_then(|v| v.value().ok())
        .as_ref()
        .and_then(as_string)
        .context("workspace.name must be a string")?;
    let dir = root
        .file_name()
        .and_then(|v| v.to_str())
        .context("invalid workspace directory")?;
    if id != dir || !valid_slug(&id) {
        bail!("workspace.id must match its directory slug")
    }
    // Every kind but `script` now takes one line through the block-kind seam
    // (#30, #31, #32 — `script`'s impl exists and only its call sites are
    // still hand-written). `read` itself stays hand-written: it builds all
    // eight lists in one expression, so there is no dispatch point until #36
    // takes the last leg (#16).
    Ok(StoredWorkspace {
        id,
        name,
        root: root.to_path_buf(),
        agents: blockkind::read_blocks(&doc, &config),
        scripts: read_scripts(&doc, &config),
        tests: blockkind::read_blocks(&doc, &config),
        vaults: blockkind::read_blocks(&doc, &config),
        repos: blockkind::read_blocks(&doc, &config),
        packages: blockkind::read_blocks(&doc, &config),
        webhooks: blockkind::read_blocks(&doc, &config),
        crons: blockkind::read_blocks(&doc, &config),
    })
}

fn as_u64(value: &Value) -> Option<u64> {
    match value {
        Value::U8(v) => Some(u64::from(*v)),
        Value::U16(v) => Some(u64::from(*v)),
        Value::U32(v) => Some(u64::from(*v)),
        Value::U64(v) => Some(*v),
        Value::Usize(v) => u64::try_from(*v).ok(),
        Value::I8(v) => u64::try_from(*v).ok(),
        Value::I16(v) => u64::try_from(*v).ok(),
        Value::I32(v) => u64::try_from(*v).ok(),
        Value::I64(v) => u64::try_from(*v).ok(),
        Value::Isize(v) => u64::try_from(*v).ok(),
        Value::I128(v) => u64::try_from(*v).ok(),
        Value::U128(v) => u64::try_from(*v).ok(),
        _ => None,
    }
}

fn read_scripts(doc: &Document, config: &Path) -> Vec<ScriptDef> {
    let mut scripts = Vec::new();
    for block in doc.blocks().filter(|b| b.kind() == "script") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|labels| labels.into_iter().next())
            .as_ref()
            .and_then(as_string)
        else {
            tracing::warn!(path = %config.display(), "skipping script block without a name label");
            continue;
        };
        if !valid_slug(&name) || scripts.iter().any(|s: &ScriptDef| s.name == name) {
            tracing::warn!(path = %config.display(), script = %name, "skipping invalid or duplicate script definition");
            continue;
        }
        let command = block
            .field("command")
            .and_then(|field| field.value().ok())
            .and_then(as_string)
            .map(|value| value.trim_end_matches('\n').to_string());
        let Some(command) = command.filter(|command| !command.trim().is_empty()) else {
            tracing::warn!(path = %config.display(), script = %name, "skipping script: missing command");
            continue;
        };
        let timeout_secs = match block.field("timeout") {
            None => DEFAULT_SCRIPT_TIMEOUT_SECS,
            Some(field) => {
                let Some(timeout) = field.value().ok().and_then(as_u64) else {
                    tracing::warn!(path = %config.display(), script = %name, "skipping script: timeout must be an integer");
                    continue;
                };
                timeout
            }
        };
        if !(1..=86_400).contains(&timeout_secs) {
            tracing::warn!(path = %config.display(), script = %name, "skipping script: timeout must be 1-86400 seconds");
            continue;
        }
        let mailbox = block
            .field("mailbox")
            .and_then(|field| field.value().ok())
            .and_then(|value| match value {
                Value::Bool(b) => Some(*b),
                _ => None,
            })
            .unwrap_or(false);
        scripts.push(ScriptDef {
            name,
            command,
            timeout_secs,
            mailbox,
        });
    }
    scripts
}

/// Parse the top-level `test "<name>" { … }` blocks. Same leniency contract
/// as `read_scripts`: an invalid block warns and is skipped.
///
/// **Superseded by `impl BlockKind for TestDef` (#30) and kept only as its
/// equivalence witness** — `read` no longer calls this, the tests do, and
/// they assert the two readers agree on the rejections as well as the
/// accepted values. #36 deletes it with the other seven.
#[allow(dead_code)]
fn read_tests(doc: &Document, config: &Path) -> Vec<TestDef> {
    let mut tests: Vec<TestDef> = Vec::new();
    for block in doc.blocks().filter(|b| b.kind() == "test") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|labels| labels.into_iter().next())
            .as_ref()
            .and_then(as_string)
        else {
            tracing::warn!(path = %config.display(), "skipping test block without a name label");
            continue;
        };
        if !valid_slug(&name) || tests.iter().any(|t| t.name == name) {
            tracing::warn!(path = %config.display(), test = %name, "skipping invalid or duplicate test definition");
            continue;
        }
        let field = |key: &str| {
            block
                .field(key)
                .and_then(|f| f.value().ok())
                .and_then(as_string)
        };
        let command = field("command").map(|value| value.trim_end_matches('\n').to_string());
        let Some(command) = command.filter(|command| !command.trim().is_empty()) else {
            tracing::warn!(path = %config.display(), test = %name, "skipping test: missing command");
            continue;
        };
        let timeout_secs = match block.field("timeout") {
            None => DEFAULT_TEST_TIMEOUT_SECS,
            Some(f) => {
                let Some(timeout) = f.value().ok().and_then(as_u64) else {
                    tracing::warn!(path = %config.display(), test = %name, "skipping test: timeout must be an integer");
                    continue;
                };
                timeout
            }
        };
        if !(1..=86_400).contains(&timeout_secs) {
            tracing::warn!(path = %config.display(), test = %name, "skipping test: timeout must be 1-86400 seconds");
            continue;
        }
        let repo = field("repo").filter(|s| !s.is_empty());
        if repo.as_deref().is_some_and(|r| !valid_slug(r)) {
            tracing::warn!(path = %config.display(), test = %name, "skipping test: repo must be a kebab-case slug");
            continue;
        }
        let env: Vec<String> = block
            .field("env")
            .and_then(|f| f.value().ok())
            .map(|value| match value {
                Value::List(items) => items.iter().filter_map(as_string).collect(),
                _ => Vec::new(),
            })
            .unwrap_or_default();
        if let Some(bad) = env.iter().find(|pair| !valid_env_pair(pair)) {
            tracing::warn!(path = %config.display(), test = %name, pair = %bad, "skipping test: env entries must be \"KEY=VALUE\"");
            continue;
        }
        tests.push(TestDef {
            name,
            command,
            repo,
            dir: field("dir").filter(|s| !s.is_empty()),
            timeout_secs,
            env,
        });
    }
    tests
}

/// Parse the top-level `agent "<name>" { … }` blocks. An invalid block warns
/// and is skipped — it must never make the whole workspace unreadable (that
/// would hide it from `discover`).
///
/// Superseded by `impl BlockKind for AgentDef` (#30); see [`read_tests`].
#[allow(dead_code)]
fn read_agents(doc: &Document, config: &Path) -> Vec<AgentDef> {
    let mut agents: Vec<AgentDef> = Vec::new();
    for block in doc.blocks().filter(|b| b.kind() == "agent") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|ls| ls.into_iter().next())
            .as_ref()
            .and_then(as_string)
        else {
            tracing::warn!(path = %config.display(), "skipping agent block without a name label");
            continue;
        };
        if !valid_slug(&name) {
            tracing::warn!(path = %config.display(), agent = %name, "skipping agent: name must be a kebab-case slug");
            continue;
        }
        if agents.iter().any(|a| a.name == name) {
            tracing::warn!(path = %config.display(), agent = %name, "skipping duplicate agent definition");
            continue;
        }
        let field = |key: &str| {
            block
                .field(key)
                .and_then(|f| f.value().ok())
                .and_then(as_string)
        };
        let bool_field = |key: &str| {
            block
                .field(key)
                .and_then(|f| f.value().ok())
                .and_then(|value| match value {
                    Value::Bool(value) => Some(*value),
                    _ => None,
                })
        };
        let Some(harness) = field("harness") else {
            tracing::warn!(path = %config.display(), agent = %name, "skipping agent: missing harness");
            continue;
        };
        if !HARNESSES.contains(&harness.as_str()) {
            tracing::warn!(
                path = %config.display(), agent = %name, harness = %harness,
                "skipping agent: unknown harness (expected one of {})", HARNESSES.join(", ")
            );
            continue;
        }
        let system_prompt = field("system_prompt")
            .map(|prompt| prompt.trim_end_matches('\n').to_string())
            .filter(|prompt| !prompt.is_empty());
        let system_prompt_mode = if system_prompt.is_some() {
            match field("system_prompt_mode").as_deref().unwrap_or("append") {
                "append" => Some(crate::runner_defaults::SystemPromptMode::Append),
                "replace" => Some(crate::runner_defaults::SystemPromptMode::Replace),
                _ => {
                    tracing::warn!(path = %config.display(), agent = %name, "skipping agent: invalid system_prompt_mode");
                    continue;
                }
            }
        } else {
            None
        };
        agents.push(AgentDef {
            name: name.clone(),
            harness,
            model: field("model").filter(|s| !s.is_empty()),
            // Heredoc values carry a trailing newline; normalize so
            // parse↔write round-trips.
            prompt: field("prompt")
                .map(|p| p.trim_end_matches('\n').to_string())
                .filter(|s| !s.is_empty()),
            system_prompt,
            system_prompt_mode,
            subscription: field("subscription").filter(|s| !s.is_empty()),
            vaults: block.blocks().filter(|b| b.kind() == "vault").filter_map(|grant| {
                let selector = grant.labels().ok()?.into_iter().next().as_ref().and_then(as_string)?;
                let access = grant.field("access").and_then(|f| f.value().ok()).and_then(as_string)?;
                if !valid_vault_selector(&selector) || !matches!(access.as_str(), "read" | "write") {
                    tracing::warn!(path = %config.display(), agent = %name, vault = %selector, "skipping invalid vault grant");
                    return None;
                }
                Some(VaultGrant { vault: selector, access })
            }).collect(),
            disabled_tools: {
                let mut tools: Vec<String> = block
                    .field("disabled_tools")
                    .and_then(|f| f.value().ok())
                    .map(|value| match value {
                        Value::List(items) => items
                            .iter()
                            .filter_map(as_string)
                            .filter(|s| !s.is_empty())
                            .collect(),
                        _ => Vec::new(),
                    })
                    .unwrap_or_default();
                let mut seen = std::collections::HashSet::new();
                tools.retain(|t| seen.insert(t.clone()));
                tools
            },
            remotes: block
                .blocks()
                .filter(|b| b.kind() == "remote")
                .filter_map(|grant| {
                    let machine = grant
                        .labels()
                        .ok()?
                        .into_iter()
                        .next()
                        .as_ref()
                        .and_then(as_string)?;
                    if !valid_slug(&machine) {
                        tracing::warn!(path = %config.display(), agent = %name, remote = %machine, "skipping invalid remote grant");
                        return None;
                    }
                    let bool_value = |key: &str| {
                        grant
                            .field(key)
                            .and_then(|f| f.value().ok())
                            .and_then(|value| match value {
                                Value::Bool(value) => Some(*value),
                                _ => None,
                            })
                            .unwrap_or(false)
                    };
                    let blocked_commands = grant
                        .field("blocked_commands")
                        .and_then(|f| f.value().ok())
                        .map(|value| match value {
                            Value::List(items) => items.iter().filter_map(as_string).collect(),
                            _ => Vec::new(),
                        })
                        .unwrap_or_default();
                    Some(RemoteGrant {
                        machine,
                        elevation: bool_value("elevation"),
                        interactive: bool_value("interactive"),
                        blocked_commands,
                    })
                })
                .collect(),
            // Fail closed: an `api` block with an unknown or missing scope
            // grants nothing rather than defaulting to the narrower value —
            // a typo must never look like a working grant.
            api: block
                .blocks()
                .find(|b| b.kind() == "api")
                .and_then(|grant| {
                    let scope = grant
                        .field("scope")
                        .and_then(|f| f.value().ok())
                        .and_then(as_string)
                        .as_deref()
                        .and_then(ApiScope::parse);
                    if scope.is_none() {
                        tracing::warn!(path = %config.display(), agent = %name,
                            "skipping api grant: scope must be \"workspace\" or \"global\"");
                    }
                    scope.map(|scope| ApiGrant { scope })
                }),
            pinned: bool_field("pinned").unwrap_or(false),
            task_worktree: bool_field("task_worktree").unwrap_or(true),
            mailbox: bool_field("mailbox").unwrap_or(true),
            leader: bool_field("leader").unwrap_or(false),
        });
    }
    agents
}

/// Parse the top-level `vault "<name>" { … }` blocks. The body is empty by
/// construction, so this is the whole reader: a label, a slug check and a
/// duplicate check.
///
/// Superseded by `impl BlockKind for VaultDef` (#32); see [`read_tests`].
#[allow(dead_code)]
fn read_vaults(doc: &Document, config: &Path) -> Vec<VaultDef> {
    let mut vaults = Vec::new();
    for block in doc.blocks().filter(|b| b.kind() == "vault") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|v| v.into_iter().next())
            .as_ref()
            .and_then(as_string)
        else {
            tracing::warn!(path = %config.display(), "skipping vault without a name");
            continue;
        };
        if !valid_slug(&name) || vaults.iter().any(|v: &VaultDef| v.name == name) {
            tracing::warn!(path = %config.display(), vault = %name, "skipping invalid or duplicate vault");
            continue;
        }
        vaults.push(VaultDef { name });
    }
    vaults
}

/// Parse the top-level `repo "<name>" { … }` blocks. Same leniency contract
/// as `read_agents`: an invalid block warns and is skipped.
///
/// Superseded by `impl BlockKind for RepoDef` (#31); see [`read_tests`].
#[allow(dead_code)]
fn read_repos(doc: &Document, config: &Path) -> Vec<RepoDef> {
    let mut repos: Vec<RepoDef> = Vec::new();
    for block in doc.blocks().filter(|b| b.kind() == "repo") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|ls| ls.into_iter().next())
            .as_ref()
            .and_then(as_string)
        else {
            tracing::warn!(path = %config.display(), "skipping repo block without a name label");
            continue;
        };
        if !valid_slug(&name) {
            tracing::warn!(path = %config.display(), repo = %name, "skipping repo: name must be a kebab-case slug");
            continue;
        }
        if repos.iter().any(|r| r.name == name) {
            tracing::warn!(path = %config.display(), repo = %name, "skipping duplicate repo definition");
            continue;
        }
        let field = |key: &str| {
            block
                .field(key)
                .and_then(|f| f.value().ok())
                .and_then(as_string)
        };
        let Some(url) = field("url").filter(|s| !s.is_empty()) else {
            tracing::warn!(path = %config.display(), repo = %name, "skipping repo: missing url");
            continue;
        };
        repos.push(RepoDef {
            name,
            url,
            credential: field("credential").filter(|s| !s.is_empty()),
        });
    }
    repos
}

/// Parse the top-level `package "<name>" { … }` blocks. Same leniency
/// contract as `read_repos`: an invalid block warns and is skipped, and a
/// file with no package blocks parses to an empty list (full compat with
/// existing workspaces).
///
/// Superseded by `impl BlockKind for PackageDecl` (#31); see [`read_tests`].
#[allow(dead_code)]
fn read_packages(doc: &Document, config: &Path) -> Vec<PackageDecl> {
    let mut packages: Vec<PackageDecl> = Vec::new();
    for block in doc.blocks().filter(|b| b.kind() == "package") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|ls| ls.into_iter().next())
            .as_ref()
            .and_then(as_string)
        else {
            tracing::warn!(path = %config.display(), "skipping package block without a name label");
            continue;
        };
        if !valid_slug(&name) {
            tracing::warn!(path = %config.display(), package = %name, "skipping package: name must be a kebab-case slug");
            continue;
        }
        if packages.iter().any(|p| p.name == name) {
            tracing::warn!(path = %config.display(), package = %name, "skipping duplicate package declaration");
            continue;
        }
        let field = |key: &str| {
            block
                .field(key)
                .and_then(|f| f.value().ok())
                .and_then(as_string)
                .filter(|s| !s.is_empty())
        };
        let bool_field = |key: &str| {
            block
                .field(key)
                .and_then(|f| f.value().ok())
                .and_then(|value| match value {
                    Value::Bool(value) => Some(*value),
                    _ => None,
                })
        };
        let repo = field("repo");
        let into = field("into");
        let version = field("version");
        if repo.as_deref().is_some_and(|r| !valid_slug(r)) {
            tracing::warn!(path = %config.display(), package = %name, "skipping package: repo must be a kebab-case slug");
            continue;
        }
        if into.as_deref().is_some_and(|r| !valid_slug(r)) {
            tracing::warn!(path = %config.display(), package = %name, "skipping package: into must name a workspace repo (kebab-case slug)");
            continue;
        }
        if version.as_deref().is_some_and(|v| !valid_version_tag(v)) {
            tracing::warn!(path = %config.display(), package = %name, "skipping package: invalid version tag");
            continue;
        }
        packages.push(PackageDecl {
            name,
            repo,
            version,
            into,
            worktrees: bool_field("worktrees").unwrap_or(true),
            git_exclude: bool_field("git_exclude").unwrap_or(true),
        });
    }
    packages
}

/// A webhook payload filter: `dotted.path=value` with non-empty path
/// segments. The value may be empty (matches an empty-string field).
pub(crate) fn valid_filter(s: &str) -> bool {
    s.split_once('=').is_some_and(|(path, _)| {
        !path.is_empty() && path.split('.').all(|segment| !segment.is_empty())
    })
}

/// Parse the top-level `webhook "<name>" { … }` blocks. Same leniency
/// contract as `read_repos`: an invalid block warns and is skipped.
///
/// Superseded by `impl BlockKind for WebhookDef` (#32); see [`read_tests`].
#[allow(dead_code)]
fn read_webhooks(doc: &Document, config: &Path) -> Vec<WebhookDef> {
    let mut webhooks: Vec<WebhookDef> = Vec::new();
    for block in doc.blocks().filter(|b| b.kind() == "webhook") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|ls| ls.into_iter().next())
            .as_ref()
            .and_then(as_string)
        else {
            tracing::warn!(path = %config.display(), "skipping webhook block without a name label");
            continue;
        };
        if !valid_slug(&name) {
            tracing::warn!(path = %config.display(), webhook = %name, "skipping webhook: name must be a kebab-case slug");
            continue;
        }
        if webhooks.iter().any(|w| w.name == name) {
            tracing::warn!(path = %config.display(), webhook = %name, "skipping duplicate webhook definition");
            continue;
        }
        let field = |key: &str| {
            block
                .field(key)
                .and_then(|f| f.value().ok())
                .and_then(as_string)
        };
        let Some(to) = field("to").filter(|s| !s.is_empty()) else {
            tracing::warn!(path = %config.display(), webhook = %name, "skipping webhook: missing to (a mailbox: \"user\" or a definition name)");
            continue;
        };
        if to != "user" && !valid_slug(&to) {
            tracing::warn!(path = %config.display(), webhook = %name, "skipping webhook: to must be \"user\" or a kebab-case definition name");
            continue;
        }
        let Some(secret_file) = field("secret_file").filter(|s| !s.trim().is_empty()) else {
            tracing::warn!(path = %config.display(), webhook = %name, "skipping webhook: missing secret_file");
            continue;
        };
        let filters: Vec<String> = block
            .field("filters")
            .and_then(|f| f.value().ok())
            .map(|value| match value {
                Value::List(items) => items.iter().filter_map(as_string).collect(),
                _ => Vec::new(),
            })
            .unwrap_or_default();
        if let Some(bad) = filters.iter().find(|f| !valid_filter(f)) {
            tracing::warn!(path = %config.display(), webhook = %name, filter = %bad, "skipping webhook: filters must be \"dotted.path=value\"");
            continue;
        }
        let enabled = block
            .field("enabled")
            .and_then(|f| f.value().ok())
            .and_then(|value| match value {
                Value::Bool(b) => Some(*b),
                _ => None,
            })
            .unwrap_or(true);
        webhooks.push(WebhookDef {
            name,
            to,
            secret_file,
            event: field("event").filter(|s| !s.is_empty()),
            filters,
            enabled,
        });
    }
    webhooks
}

/// Parse the top-level `cron "<name>" { … }` blocks. Same leniency contract
/// as `read_webhooks`: an invalid block warns and is skipped. Trigger
/// expressions are validated here so the scheduler never re-warns per tick.
///
/// Superseded by `impl BlockKind for CronDef` (#30); see [`read_tests`].
#[allow(dead_code)]
fn read_crons(doc: &Document, config: &Path) -> Vec<CronDef> {
    let mut crons: Vec<CronDef> = Vec::new();
    for block in doc.blocks().filter(|b| b.kind() == "cron") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|labels| labels.into_iter().next())
            .as_ref()
            .and_then(as_string)
        else {
            tracing::warn!(path = %config.display(), "skipping cron block without a name label");
            continue;
        };
        if !valid_slug(&name) {
            tracing::warn!(path = %config.display(), cron = %name, "skipping cron: name must be a kebab-case slug");
            continue;
        }
        if crons.iter().any(|c| c.name == name) {
            tracing::warn!(path = %config.display(), cron = %name, "skipping duplicate cron definition");
            continue;
        }
        let field = |key: &str| {
            block
                .field(key)
                .and_then(|f| f.value().ok())
                .and_then(as_string)
        };
        let schedule = field("schedule").filter(|s| !s.trim().is_empty());
        let every = field("every").filter(|s| !s.trim().is_empty());
        match (&schedule, &every) {
            (Some(expr), None) => {
                if let Err(e) = crate::cron::CronExpr::parse(expr) {
                    tracing::warn!(path = %config.display(), cron = %name, "skipping cron: invalid schedule: {e}");
                    continue;
                }
            }
            (None, Some(expr)) => {
                if let Err(e) = crate::cron::parse_every(expr) {
                    tracing::warn!(path = %config.display(), cron = %name, "skipping cron: invalid every: {e}");
                    continue;
                }
            }
            _ => {
                tracing::warn!(path = %config.display(), cron = %name, "skipping cron: exactly one of schedule or every is required");
                continue;
            }
        }
        let script = field("script").filter(|s| !s.is_empty());
        if script.as_deref().is_some_and(|s| !valid_slug(s)) {
            tracing::warn!(path = %config.display(), cron = %name, "skipping cron: script must be a kebab-case definition name");
            continue;
        }
        let mail = block.blocks().find(|b| b.kind() == "mail").map(|b| {
            let sub = |key: &str| {
                b.field(key)
                    .and_then(|f| f.value().ok())
                    .and_then(as_string)
                    .unwrap_or_default()
            };
            CronMail {
                to: sub("to"),
                body: sub("body"),
            }
        });
        if let Some(mail) = &mail {
            if mail.to != "user" && !valid_slug(&mail.to) {
                tracing::warn!(path = %config.display(), cron = %name, "skipping cron: mail.to must be \"user\" or a kebab-case definition name");
                continue;
            }
            if mail.body.trim().is_empty() {
                tracing::warn!(path = %config.display(), cron = %name, "skipping cron: mail.body is required");
                continue;
            }
        }
        let ticket = block.blocks().find(|b| b.kind() == "ticket").map(|b| {
            let sub = |key: &str| {
                b.field(key)
                    .and_then(|f| f.value().ok())
                    .and_then(as_string)
            };
            CronTicket {
                title: sub("title").unwrap_or_default(),
                description: sub("description").unwrap_or_default(),
                column: sub("column").filter(|s| !s.is_empty()),
                board: sub("board").filter(|s| !s.is_empty()),
            }
        });
        if ticket.as_ref().is_some_and(|t| t.title.trim().is_empty()) {
            tracing::warn!(path = %config.display(), cron = %name, "skipping cron: ticket.title is required");
            continue;
        }
        let actions = usize::from(script.is_some())
            + usize::from(mail.is_some())
            + usize::from(ticket.is_some());
        if actions != 1 {
            tracing::warn!(path = %config.display(), cron = %name, "skipping cron: exactly one of script, mail or ticket is required");
            continue;
        }
        let enabled = block
            .field("enabled")
            .and_then(|f| f.value().ok())
            .and_then(|value| match value {
                Value::Bool(b) => Some(*b),
                _ => None,
            })
            .unwrap_or(true);
        crons.push(CronDef {
            name,
            schedule,
            every,
            script,
            mail,
            ticket,
            enabled,
        });
    }
    crons
}

pub fn create(base: &Path, requested_name: &str) -> Result<StoredWorkspace> {
    std::fs::create_dir_all(base)?;
    let display = if requested_name.trim().is_empty() {
        "Workspace"
    } else {
        requested_name.trim()
    };
    let stem = slugify(display);
    let mut id = stem.clone();
    let mut suffix = 2;
    while base.join(&id).exists() {
        id = format!("{stem}-{suffix}");
        suffix += 1;
    }
    let root = base.join(&id);
    std::fs::create_dir(&root)?;
    let ws = StoredWorkspace {
        id,
        name: display.to_string(),
        root,
        agents: Vec::new(),
        scripts: Vec::new(),
        tests: Vec::new(),
        vaults: Vec::new(),
        repos: Vec::new(),
        packages: Vec::new(),
        webhooks: Vec::new(),
        crons: Vec::new(),
    };
    if let Err(e) = write(&ws) {
        let _ = std::fs::remove_dir(&ws.root);
        return Err(e);
    }
    Ok(ws)
}

/// Regenerate `workspace.wcl` canonically: the workspace block plus one
/// `agent`/`repo` block per definition. The file is bridge-owned;
/// hand-written comments do not survive a rewrite.
pub fn write(ws: &StoredWorkspace) -> Result<()> {
    let mut content = format!(
        "workspace {{\n  version = 1\n  id = \"{}\"\n  name = {}\n}}\n",
        ws.id,
        quote(&ws.name)
    );
    blockkind::write_blocks(&ws.repos, &mut content);
    blockkind::write_blocks(&ws.packages, &mut content);
    blockkind::write_blocks(&ws.vaults, &mut content);
    blockkind::write_blocks(&ws.agents, &mut content);
    for script in &ws.scripts {
        content.push_str(&format!(
            "\nscript \"{}\" {{\n  command = {}\n",
            script.name,
            quote(&script.command)
        ));
        if script.timeout_secs != DEFAULT_SCRIPT_TIMEOUT_SECS {
            content.push_str(&format!("  timeout = {}\n", script.timeout_secs));
        }
        if script.mailbox {
            content.push_str("  mailbox = true\n");
        }
        content.push_str("}\n");
    }
    blockkind::write_blocks(&ws.tests, &mut content);
    blockkind::write_blocks(&ws.webhooks, &mut content);
    blockkind::write_blocks(&ws.crons, &mut content);
    let path = ws.root.join("workspace.wcl");
    let tmp = ws.root.join(".workspace.wcl.tmp");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// The hand-written `agent` stanza `write` used to emit inline.
///
/// **Superseded by `impl BlockKind for AgentDef` (#30) and kept only as its
/// equivalence witness**: the migration's proof is that the trait renders
/// these bytes exactly, and an assertion against a literal typed into the
/// test would agree with a formatting drift just as happily. #36 deletes it.
#[allow(dead_code)]
fn write_agents(agents: &[AgentDef], content: &mut String) {
    for agent in agents {
        content.push_str(&format!(
            "\nagent \"{}\" {{\n  harness = \"{}\"\n",
            agent.name, agent.harness
        ));
        if let Some(model) = &agent.model {
            content.push_str(&format!("  model = {}\n", quote(model)));
        }
        if let Some(subscription) = &agent.subscription {
            content.push_str(&format!("  subscription = {}\n", quote(subscription)));
        }
        if let Some(prompt) = &agent.prompt {
            content.push_str(&format!("  prompt = {}\n", prompt_literal(prompt)));
        }
        if let Some(prompt) = &agent.system_prompt {
            let mode = agent.system_prompt_mode.unwrap_or_default();
            content.push_str(&format!(
                "  system_prompt_mode = {}\n",
                quote(mode.as_str())
            ));
            content.push_str(&format!("  system_prompt = {}\n", prompt_literal(prompt)));
        }
        if !agent.disabled_tools.is_empty() {
            content.push_str(&format!(
                "  disabled_tools = [{}]\n",
                agent
                    .disabled_tools
                    .iter()
                    .map(|t| quote(t))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        for grant in &agent.remotes {
            content.push_str(&format!("  remote {} {{\n", quote(&grant.machine)));
            if grant.elevation {
                content.push_str("    elevation = true\n");
            }
            if grant.interactive {
                content.push_str("    interactive = true\n");
            }
            if !grant.blocked_commands.is_empty() {
                content.push_str(&format!(
                    "    blocked_commands = [{}]\n",
                    grant
                        .blocked_commands
                        .iter()
                        .map(|pattern| quote(pattern))
                        .collect::<Vec<_>>()
                        .join(", ")
                ));
            }
            content.push_str("  }\n");
        }
        if agent.pinned {
            content.push_str("  pinned = true\n");
        }
        if !agent.task_worktree {
            content.push_str("  task_worktree = false\n");
        }
        if !agent.mailbox {
            content.push_str("  mailbox = false\n");
        }
        if agent.leader {
            content.push_str("  leader = true\n");
        }
        for grant in &agent.vaults {
            content.push_str(&format!(
                "  vault {} {{ access = {} }}\n",
                quote(&grant.vault),
                quote(&grant.access)
            ));
        }
        if let Some(grant) = &agent.api {
            content.push_str(&format!(
                "  api {{ scope = {} }}\n",
                quote(grant.scope.as_str())
            ));
        }
        content.push_str("}\n");
    }
}

/// The hand-written `repo` stanza. Superseded by `impl BlockKind for RepoDef`
/// (#31); see [`write_agents`].
#[allow(dead_code)]
fn write_repos(repos: &[RepoDef], content: &mut String) {
    for repo in repos {
        content.push_str(&format!(
            "\nrepo \"{}\" {{\n  url = {}\n",
            repo.name,
            quote(&repo.url)
        ));
        if let Some(credential) = &repo.credential {
            content.push_str(&format!("  credential = {}\n", quote(credential)));
        }
        content.push_str("}\n");
    }
}

/// The hand-written `package` stanza. Superseded by
/// `impl BlockKind for PackageDecl` (#31); see [`write_agents`].
///
/// This is the stanza #16 held up as the example: `worktrees` and
/// `git_exclude` are emitted **only when false**, and the matching
/// default-true read lives ~280 lines away in `read_packages`. Keeping the
/// pair as a witness is what proves `BoolField` reproduces both halves — the
/// round-trip on its own would pass with both halves deleted.
#[allow(dead_code)]
fn write_packages(packages: &[PackageDecl], content: &mut String) {
    for pkg in packages {
        content.push_str(&format!("\npackage \"{}\" {{\n", pkg.name));
        if let Some(repo) = &pkg.repo {
            content.push_str(&format!("  repo = {}\n", quote(repo)));
        }
        if let Some(version) = &pkg.version {
            content.push_str(&format!("  version = {}\n", quote(version)));
        }
        if let Some(into) = &pkg.into {
            content.push_str(&format!("  into = {}\n", quote(into)));
        }
        if !pkg.worktrees {
            content.push_str("  worktrees = false\n");
        }
        if !pkg.git_exclude {
            content.push_str("  git_exclude = false\n");
        }
        content.push_str("}\n");
    }
}

/// The hand-written `test` stanza. Superseded by `impl BlockKind for TestDef`
/// (#30); see [`write_agents`].
#[allow(dead_code)]
fn write_tests(tests: &[TestDef], content: &mut String) {
    for test in tests {
        content.push_str(&format!(
            "\ntest \"{}\" {{\n  command = {}\n",
            test.name,
            quote(&test.command)
        ));
        if let Some(repo) = &test.repo {
            content.push_str(&format!("  repo = {}\n", quote(repo)));
        }
        if let Some(dir) = &test.dir {
            content.push_str(&format!("  dir = {}\n", quote(dir)));
        }
        if test.timeout_secs != DEFAULT_TEST_TIMEOUT_SECS {
            content.push_str(&format!("  timeout = {}\n", test.timeout_secs));
        }
        if !test.env.is_empty() {
            content.push_str(&format!(
                "  env = [{}]\n",
                test.env
                    .iter()
                    .map(|pair| quote(pair))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        content.push_str("}\n");
    }
}

/// The hand-written `cron` stanza. Superseded by `impl BlockKind for CronDef`
/// (#30); see [`write_agents`].
#[allow(dead_code)]
fn write_crons(crons: &[CronDef], content: &mut String) {
    for cron in crons {
        content.push_str(&format!("\ncron \"{}\" {{\n", cron.name));
        if let Some(schedule) = &cron.schedule {
            content.push_str(&format!("  schedule = {}\n", quote(schedule)));
        }
        if let Some(every) = &cron.every {
            content.push_str(&format!("  every = {}\n", quote(every)));
        }
        if let Some(script) = &cron.script {
            content.push_str(&format!("  script = {}\n", quote(script)));
        }
        if let Some(mail) = &cron.mail {
            content.push_str("  mail {\n");
            content.push_str(&format!("    to = {}\n", quote(&mail.to)));
            content.push_str(&format!("    body = {}\n", quote(&mail.body)));
            content.push_str("  }\n");
        }
        if let Some(ticket) = &cron.ticket {
            content.push_str("  ticket {\n");
            content.push_str(&format!("    title = {}\n", quote(&ticket.title)));
            if !ticket.description.is_empty() {
                content.push_str(&format!(
                    "    description = {}\n",
                    quote(&ticket.description)
                ));
            }
            if let Some(column) = &ticket.column {
                content.push_str(&format!("    column = {}\n", quote(column)));
            }
            if let Some(board) = &ticket.board {
                content.push_str(&format!("    board = {}\n", quote(board)));
            }
            content.push_str("  }\n");
        }
        if !cron.enabled {
            content.push_str("  enabled = false\n");
        }
        content.push_str("}\n");
    }
}

/// The hand-written `vault` stanza. Superseded by
/// `impl BlockKind for VaultDef` (#32); see [`write_agents`].
///
/// It is **one line** — `vault "x" {}`, not `vault "x" {\n}` — and that is the
/// only thing about this kind's writer there was ever anything to get wrong.
/// The generic frame emits an opening brace, a body and a closing brace on
/// three lines, which is right for every kind that has fields and wrong for
/// the one that has none, so [`blockkind::BlockKind::BODYLESS`] exists to say
/// so. Extracting the stanza the monolithic [`write`] used to hold inline is
/// what lets the test compare *bytes* rather than a literal typed into it,
/// which would have agreed with the drift just as happily.
#[allow(dead_code)]
fn write_vaults(vaults: &[VaultDef], content: &mut String) {
    for vault in vaults {
        content.push_str(&format!("\nvault \"{}\" {{}}\n", vault.name));
    }
}

/// The hand-written `webhook` stanza. Superseded by
/// `impl BlockKind for WebhookDef` (#32); see [`write_agents`].
#[allow(dead_code)]
fn write_webhooks(webhooks: &[WebhookDef], content: &mut String) {
    for hook in webhooks {
        content.push_str(&format!(
            "\nwebhook \"{}\" {{\n  to = {}\n  secret_file = {}\n",
            hook.name,
            quote(&hook.to),
            quote(&hook.secret_file)
        ));
        if let Some(event) = &hook.event {
            content.push_str(&format!("  event = {}\n", quote(event)));
        }
        if !hook.filters.is_empty() {
            content.push_str(&format!(
                "  filters = [{}]\n",
                hook.filters
                    .iter()
                    .map(|f| quote(f))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if !hook.enabled {
            content.push_str("  enabled = false\n");
        }
        content.push_str("}\n");
    }
}

/// Rewrite only the identity, preserving the agent, repo and package
/// definitions on disk (the in-memory `Workspace` doesn't carry the agents).
pub fn write_identity(root: &Path, id: &str, name: &str) -> Result<()> {
    let mut ws = read(root).unwrap_or_else(|_| StoredWorkspace {
        id: String::new(),
        name: String::new(),
        root: root.to_path_buf(),
        agents: Vec::new(),
        scripts: Vec::new(),
        tests: Vec::new(),
        vaults: Vec::new(),
        repos: Vec::new(),
        packages: Vec::new(),
        webhooks: Vec::new(),
        crons: Vec::new(),
    });
    ws.id = id.to_string();
    ws.name = name.to_string();
    ws.root = root.to_path_buf();
    write(&ws)
}

/// The vault's upsert — create-only, and deliberately so.
///
/// #32 replaced the bespoke push with [`blockkind::upsert_block`], so the list
/// operation is the seam's like every other kind's. The two guards around it
/// are what is left of the bespoke trio, and each is here rather than in the
/// trait for its own reason:
///
/// - The **slug check** is a precondition of [`blockkind::write_blocks`],
///   which emits the label with no escaping because `read_blocks` only ever
///   admits a slug. No other kind's upsert re-checks it (their routes do), so
///   this one is drift in the *harmless* direction; #36 is free to hoist it to
///   the route beside the identical check `memory_vault_create` already runs.
/// - The **duplicate refusal** is why this is `add` and not `upsert`. Replace
///   would be indistinguishable from create — a [`VaultDef`] is nothing but
///   its name — so the only observable difference is whether a second create
///   is refused, and the caller's next hop (`vault.create` on the memory
///   daemon) refuses it too. Silently succeeding here would have the store
///   disagree with the daemon about whether anything happened.
///
/// **There is no `prev_name`-taking sibling**, for [`upsert_repo`]'s reason
/// almost exactly: a vault's name is a key *outside* this file — the
/// `workspace/<name>` selector in every agent's grants (see
/// [`revoke_vault_grants`]) and the daemon's sqlite path
/// `.aciddog/vaults/<name>.sqlite3`. Renaming the declaration alone would
/// strand the store and silently revoke every grant naming it.
pub fn add_vault(root: &Path, name: &str) -> Result<()> {
    if !valid_slug(name) {
        bail!("vault name must be a kebab-case slug");
    }
    let mut ws = read(root)?;
    if ws.vaults.iter().any(|v| v.name == name) {
        bail!("vault already exists");
    }
    blockkind::upsert_block(
        &mut ws.vaults,
        VaultDef {
            name: name.to_string(),
        },
        None,
    )?;
    write(&ws)
}

/// Delete a vault declaration **and revoke the grants that named it**.
///
/// The cascade is the last cross-kind rule in this file, and #32 kept it
/// hand-written rather than growing a trait hook — the same call #31 made for
/// `upsert_package`'s [`validate_package_into`], now with a population of one.
/// Three reasons, in order of weight:
///
/// 1. **A hook would have to hand every kind the whole [`StoredWorkspace`].**
///    The generic mutators take `&mut Vec<K>`, and *not* depending on the
///    store is the property that makes a kind testable against a bare vector —
///    which is what every equivalence test in this file is built on. One
///    kind's delete is a bad price for eight kinds' independence.
/// 2. **It is not a property of a vault block.** A `vault "x" {}` nobody
///    grants reads fine, and so does an agent grant naming a vault that was
///    never declared — `read` accepts both and always has. The rule belongs to
///    the *delete operation on a workspace*, one level up, which is exactly
///    where it now sits.
/// 3. **The trait already has a vault reader that is not this one.**
///    `AgentDef::parse_body` parses the `vault` **child** blocks — the grants
///    an agent holds — while this is the top-level [`VaultDef`]. A hook named
///    for vaults hanging off the block-kind trait would sit one identifier
///    away from that, and #30 flagged the confusion before it happened.
///
/// The error text is now the seam's uniform `no vault named "x"` rather than
/// `vault not found`; it reaches an operator as an `ApiError::internal`
/// string.
pub fn delete_vault(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::delete_block(&mut ws.vaults, name)?;
    revoke_vault_grants(&mut ws.agents, &format!("workspace/{name}"));
    write(&ws)
}

/// Revoke the grants naming a vault that is gone — the cascade on its own,
/// with no vault to delete. It is what a **global** vault's deletion runs, in
/// every workspace (`routes::vaults::memory_vault_delete`), and there is no
/// `global` [`VaultDef`] anywhere in a `workspace.wcl` for it to remove.
///
/// That is the sharpest argument for keeping revocation outside the trait:
/// this call has no block, no kind and no list of its own to operate on.
pub fn remove_vault_grants(root: &Path, selector: &str) -> Result<()> {
    let mut ws = read(root)?;
    revoke_vault_grants(&mut ws.agents, selector);
    write(&ws)
}

/// Drop every `vault "<selector>" {}` grant from every agent definition.
///
/// Takes the agent list rather than the workspace for the same reason the
/// generic mutators take `&mut Vec<K>`: it makes the cascade — the part with
/// the actual behaviour — testable without a workspace on disk.
fn revoke_vault_grants(agents: &mut [AgentDef], selector: &str) {
    for agent in agents {
        agent.vaults.retain(|grant| grant.vault != selector);
    }
}

fn valid_vault_selector(value: &str) -> bool {
    value
        .split_once('/')
        .is_some_and(|(scope, name)| matches!(scope, "global" | "workspace") && valid_slug(name))
}

/// Insert or replace an agent definition. `prev_name` is the definition being
/// replaced (rename support); defaults to `def.name`.
///
/// The read-modify-write of the whole file stays here (#16): the generic
/// mutator takes the list alone, so it has no way to reach `StoredWorkspace`
/// — which is what keeps a kind testable against a bare vector.
pub fn upsert_agent(root: &Path, def: AgentDef, prev_name: Option<&str>) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::upsert_block(&mut ws.agents, def, prev_name)?;
    write(&ws)
}

pub fn delete_agent(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::delete_block(&mut ws.agents, name)?;
    write(&ws)
}

pub fn upsert_script(root: &Path, def: ScriptDef, prev_name: Option<&str>) -> Result<()> {
    let mut ws = read(root)?;
    let prev = prev_name.unwrap_or(&def.name);
    if def.name != prev && ws.scripts.iter().any(|script| script.name == def.name) {
        bail!("a script named \"{}\" already exists", def.name);
    }
    match ws.scripts.iter_mut().find(|script| script.name == prev) {
        Some(slot) => *slot = def,
        None if prev_name.is_some() => bail!("no script named \"{prev}\""),
        None => ws.scripts.push(def),
    }
    write(&ws)
}

pub fn delete_script(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    let before = ws.scripts.len();
    ws.scripts.retain(|script| script.name != name);
    if ws.scripts.len() == before {
        bail!("no script named \"{name}\"");
    }
    write(&ws)
}

pub fn upsert_test(root: &Path, def: TestDef, prev_name: Option<&str>) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::upsert_block(&mut ws.tests, def, prev_name)?;
    write(&ws)
}

pub fn delete_test(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::delete_block(&mut ws.tests, name)?;
    write(&ws)
}

pub fn upsert_cron(root: &Path, def: CronDef, prev_name: Option<&str>) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::upsert_block(&mut ws.crons, def, prev_name)?;
    write(&ws)
}

pub fn delete_cron(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::delete_block(&mut ws.crons, name)?;
    write(&ws)
}

/// Insert or replace a repo definition (keyed by name).
///
/// **There is deliberately no `prev_name`-taking sibling** (#31). `RepoDef`
/// takes the seam's ordinary [`blockkind::Rename::ByPrevName`], so the *list*
/// operation would handle a rename correctly — refusing a clash, refusing a
/// `prev_name` that names nothing — but a correct list operation is not a
/// correct rename, and for this one kind the difference is state corruption:
///
/// - The name **is a path**. The checkout lives at `<workspace root>/<name>`
///   and its worktrees at `<name>/.tree/<wt>`, so renaming the declaration
///   alone leaves the clone on disk under the old name, invisible to the
///   workspace model and unreachable by every repo route — and unreapable by
///   the orphan sweeper, which only ever looks *inside* a declared repo.
/// - The name **is a cross-reference key**: `package.into`, `test.repo`, the
///   daemon's per-task `repository`, and the spawn paths' `repo` parameter
///   all name a repo by this string, and nothing in this file can rewrite
///   the ones that live outside it.
/// - Moving the checkout to match needs `git worktree repair` and the
///   live-session guard `delete_repo`'s caller already has (a cwd-prefix
///   check over running sessions) — both of which live in `gitrepo.rs`, not
///   here. A store that renamed the declaration and left that to its caller
///   would be handing out a footgun with the safe-looking name of an upsert.
///
/// The **credential assignment is the half that is already safe**, and is so
/// for a structural reason worth recording: `credential` is a *field of this
/// block*, so it travels with a rename by construction, and the generated
/// per-workspace ssh_config (`gitcred::ensure_workspace_ssh_config`) is
/// rebuilt from the current repo list on every spawn, so its
/// `Host aciddog-<ws>-<repo>` aliases follow too. Nothing keyed on the old
/// name survives anywhere in the credential path.
pub fn upsert_repo(root: &Path, def: RepoDef) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::upsert_block(&mut ws.repos, def, None)?;
    write(&ws)
}

pub fn delete_repo(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::delete_block(&mut ws.repos, name)?;
    write(&ws)
}

/// `into` must name a declared workspace repo.
///
/// **This is the cross-kind check #16 recorded as having no home in the
/// trait, and #31 kept it hand-written rather than adding a hook.** It reads
/// `ws.repos` to judge a `ws.packages` entry, so any trait-shaped home for it
/// would have to hand `parse_body` or the mutators the whole
/// [`StoredWorkspace`] — and *not* depending on `StoredWorkspace` is the
/// property that makes a kind testable against a bare `Vec`, which is what
/// every equivalence test in this file is built on. Trading that for a hook
/// with a population of two (this, and `delete_vault`'s cascade — #32) buys
/// nothing: the rule is not a property of a package block at all. A package
/// block naming a repo that does not exist is perfectly *readable*, and
/// `read_packages` has always accepted one — only *writing* a new one is
/// refused, because that is where the operator can still be told.
fn validate_package_into(ws: &StoredWorkspace, decl: &PackageDecl) -> Result<()> {
    if let Some(into) = &decl.into {
        if !ws.repos.iter().any(|r| &r.name == into) {
            bail!("no repo named \"{into}\" in this workspace");
        }
    }
    Ok(())
}

/// Insert or replace a package declaration (keyed by name).
pub fn upsert_package(root: &Path, decl: PackageDecl) -> Result<()> {
    let mut ws = read(root)?;
    validate_package_into(&ws, &decl)?;
    blockkind::upsert_block(&mut ws.packages, decl, None)?;
    write(&ws)
}

/// Rename a package declaration: replace the entry called `prev_name`.
///
/// Unlike a repo (see [`upsert_repo`]) a package name keys nothing outside
/// this file — it is one component of the `[repo/]name[@version]` spec
/// `aciddog-pkg` consumes, and deployment is *declarative*, so the next
/// `pkg_sync` converges the deploy root to the renamed list exactly as it
/// does for the add and remove that this replaces. That is what makes the
/// rename safe here and not there.
///
/// No route calls this yet: the two call sites the store has
/// (`pkg_sync::sync_workspace`'s add/remove) are fixed-arity and belong to
/// another file, which #31 was scoped out of. #36 folds this into
/// [`upsert_package`]'s own signature when it is free to touch them.
#[allow(dead_code)]
pub fn rename_package(root: &Path, prev_name: &str, decl: PackageDecl) -> Result<()> {
    let mut ws = read(root)?;
    validate_package_into(&ws, &decl)?;
    blockkind::upsert_block(&mut ws.packages, decl, Some(prev_name))?;
    write(&ws)
}

pub fn delete_package(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::delete_block(&mut ws.packages, name)?;
    write(&ws)
}

/// Insert or replace a webhook definition, renaming the entry called
/// `prev_name` when one is given.
///
/// **The kind had no mutation path at all before #32** — the bridge read
/// `webhook` blocks and never wrote one, so the only way to declare a hook was
/// to hand-edit `workspace.wcl` (and then have the next unrelated save
/// regenerate the file around it). Nothing keyed on the name lives outside
/// this file: the delivery route resolves `webhook "<name>"` per request from
/// the path (`POST /api/webhook/<workspace>/<name>`), and `to` and
/// `secret_file` are fields of the block, so both travel with a rename by
/// construction — the same structural argument that made `repo`'s `credential`
/// safe in #31, and the reason this kind gets the `prev_name` entry point that
/// `repo` deliberately does not. The URL an existing sender posts to does move
/// with the rename, which is a property of the declaration, not a hazard the
/// store can absorb.
///
/// No route calls this yet: #32 was scoped to this file, so wiring it is #36's
/// (the kind still has no CRUD handler at all).
#[allow(dead_code)]
pub fn upsert_webhook(root: &Path, def: WebhookDef, prev_name: Option<&str>) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::upsert_block(&mut ws.webhooks, def, prev_name)?;
    write(&ws)
}

/// Remove a webhook definition. See [`upsert_webhook`] — no caller yet.
#[allow(dead_code)]
pub fn delete_webhook(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    blockkind::delete_block(&mut ws.webhooks, name)?;
    write(&ws)
}

/// A WCL double-quoted string literal (escapes: `\\ \" \n \t \r`).
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Multi-line prompts prefer a raw heredoc (readable, no escaping); fall back
/// to a quoted literal when the heredoc lexer would alter the body (common
/// indent is stripped, whitespace-only lines are blanked).
fn prompt_literal(prompt: &str) -> String {
    if !prompt.contains('\n') {
        return quote(prompt);
    }
    let heredoc_safe = !prompt.contains('\r')
        && prompt
            .lines()
            .any(|l| !l.is_empty() && !l.starts_with([' ', '\t']))
        && !prompt
            .lines()
            .any(|l| !l.is_empty() && l.chars().all(char::is_whitespace));
    if !heredoc_safe {
        return quote(prompt);
    }
    let mut tag = "PROMPT".to_string();
    let mut n = 1;
    while prompt.lines().any(|l| l.trim() == tag) {
        n += 1;
        tag = format!("PROMPT{n}");
    }
    format!("<<'{tag}'\n{prompt}\n{tag}")
}

pub fn delete(base: &Path, root: &Path) -> Result<()> {
    let base = std::fs::canonicalize(base)?;
    let root = std::fs::canonicalize(root)?;
    if root.parent() != Some(base.as_path()) {
        bail!("workspace is not an immediate child of the workspace directory")
    }
    if std::fs::symlink_metadata(&root)?.file_type().is_symlink() {
        bail!("refusing to delete a symlink workspace")
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

fn as_string(value: &Value) -> Option<String> {
    match value {
        Value::Utf8(s) | Value::Ascii(s) | Value::Identifier(s) | Value::Symbol(s) => {
            Some(s.clone())
        }
        _ => None,
    }
}

pub(crate) fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub(crate) fn slugify(name: &str) -> String {
    let slug = name
        .to_ascii_lowercase()
        .chars()
        .fold(String::new(), |mut out, c| {
            if c.is_ascii_alphanumeric() {
                out.push(c);
            } else if !out.ends_with('-') {
                out.push('-');
            }
            out
        });
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "workspace".into()
    } else {
        slug.into()
    }
}

/// The block-kind seam — the expand half of the `workspace.wcl`
/// expand-contract migration (issue #16, migrations #30/#31/#32).
///
/// A `workspace.wcl` holds eight kinds of block — agent, script, test, cron,
/// repo, package, vault, webhook — and each kind is the same six pieces of
/// code copied once per kind: a `read_*` loop, a stanza of the monolithic
/// [`write`], an `upsert_*`, a `delete_*`, a snapshot refresh and a save
/// handler. Copies drift, and these already had: `repo` and `package`
/// upserts never grew rename support (closed by #31 — the list operation is
/// the seam's now, though see [`upsert_repo`] for why only one of the two
/// got a store-level entry point), `vault` had a bespoke
/// add/delete/remove-grants trio instead of upsert/delete, and `webhook` had
/// neither, being read-only in the bridge (both closed by #32). What repeats
/// across all eight is not the field lists — those genuinely differ — but the
/// *frame*: pull the label, slug-check it, reject a duplicate, then per field
/// decide a default on read and an omission on write.
///
/// This module makes the kind a parameter of that frame. **All eight kinds
/// now implement [`BlockKind`], and seven of them reach it from their call
/// sites** — `agent`, `test` and `cron` (issue #30), `repo` and `package`
/// (#31), `vault` and `webhook` (#32). `script` is the exception: its impl
/// has existed since #16 and only tests exercise it, because its three call
/// sites still open-code the list operations. **Both forms coexist on
/// purpose**: every hand-written reader and writer a migrated kind used to
/// reach is still in this file, kept as the equivalence witness its tests
/// compare against byte for byte, and #36 is what deletes them now that the
/// last kind has crossed.
///
/// Deliberately **not** in the trait: which `Vec` of [`StoredWorkspace`] a
/// kind lives in. The generic mutators take `&mut Vec<K>`, so the trait has
/// no dependency on `StoredWorkspace` at all — a kind is testable against a
/// bare vector, and that independence is why both cross-kind rules stayed
/// hand-written wrappers rather than becoming validate hooks:
/// `upsert_package`'s `into` check (#16, #31) and [`delete_vault`]'s grant
/// cascade (#32), which is the last one there is.
///
/// `#[allow(dead_code)]` is expand-phase scaffolding, not an oversight: parts
/// of the vocabulary now belong to nobody (`Rename::KeyedOnly` was repo's and
/// package's until #31 gave them the ordinary shape) or to kinds whose call
/// sites have not moved yet, so the warnings would say nothing except "the
/// contract half of expand-contract has not happened yet". Delete the
/// attribute with the last hand-written leg.
#[allow(dead_code)]
pub(crate) mod blockkind {
    use super::{
        as_string, as_u64, prompt_literal, quote, valid_env_pair, valid_slug, valid_vault_selector,
        valid_version_tag, AgentDef, ApiGrant, ApiScope, CronDef, CronMail, CronTicket,
        PackageDecl, RemoteGrant, RepoDef, ScriptDef, TestDef, VaultDef, VaultGrant, WebhookDef,
        DEFAULT_SCRIPT_TIMEOUT_SECS, DEFAULT_TEST_TIMEOUT_SECS,
    };
    use crate::sessions::HARNESSES;
    use anyhow::{bail, Result};
    use std::path::Path;
    use wcl_lang::{Block, Document, Value};

    /// A boolean field whose **read default and write omission are one
    /// declaration**.
    ///
    /// That pairing used to be enforced by nothing, and `package` was the
    /// case #16 named: `worktrees`/`git_exclude` defaulted to `true` in
    /// `read_packages` and were emitted by `write` only when `false`, with
    /// the two halves ~280 lines apart agreeing by hand. #31 closed it —
    /// those two are now one `BoolField` const each, and the hand-written
    /// halves survive only as [`write_packages`]/[`read_packages`], which the
    /// tests hold the seam against. Break either half and the file the
    /// operator wrote is silently rewritten rather than misread: drop the
    /// writer half and a `worktrees = false` comes back as `true` the next
    /// time an unrelated block is saved; drop the reader half and the same
    /// line stops meaning anything. Neither shows up as a failing test,
    /// because a round-trip test that constructs the value it expects passes
    /// either way once *both* halves are gone.
    ///
    /// With one `BoolField` const per field there is only one place to break.
    pub(crate) struct BoolField {
        key: &'static str,
        default: bool,
    }

    impl BoolField {
        pub(crate) const fn new(key: &'static str, default: bool) -> Self {
            Self { key, default }
        }

        /// Absent — or present with a non-boolean value — reads as the
        /// declared default. The leniency is the hand-written readers'
        /// (`bool_field(..).unwrap_or(..)`) and is kept on purpose: a
        /// mistyped optional flag must not take the whole block down, which
        /// for `enabled` would mean a webhook or cron silently vanishing.
        pub(crate) fn read(&self, block: &Block<'_>) -> bool {
            block
                .field(self.key)
                .and_then(|field| field.value().ok())
                .and_then(|value| match value {
                    Value::Bool(value) => Some(*value),
                    _ => None,
                })
                .unwrap_or(self.default)
        }

        /// Emit only when the value differs from the declared default, so a
        /// canonical rewrite stays as quiet as the hand-written one — the
        /// file is bridge-owned and every save regenerates it whole, so an
        /// unconditional emit would spray defaults through every operator's
        /// workspace on the first save after the change.
        pub(crate) fn write(&self, value: bool, out: &mut String) {
            if value != self.default {
                out.push_str(&format!("  {} = {value}\n", self.key));
            }
        }
    }

    /// An integer field with a default and an inclusive accepted range —
    /// `timeout` in both `script` and `test`.
    ///
    /// Read is deliberately tri-state and so cannot collapse into a
    /// `unwrap_or`: **absent** is the default, but **present and unparseable**
    /// or **present and out of range** rejects the whole block. That
    /// asymmetry is the hand-written readers' too, and it is the right way
    /// round — an absent field means "I did not say", while `timeout = 0`
    /// means something the bridge must not quietly reinterpret as ten
    /// minutes.
    pub(crate) struct IntField {
        key: &'static str,
        default: u64,
        min: u64,
        max: u64,
    }

    impl IntField {
        pub(crate) const fn new(key: &'static str, default: u64, min: u64, max: u64) -> Self {
            Self {
                key,
                default,
                min,
                max,
            }
        }

        /// `Err` carries the operator-facing reason the block is being
        /// skipped, which [`read_blocks`] logs — the readers' one job when
        /// they reject something is to say why in the file's own vocabulary.
        pub(crate) fn read(&self, block: &Block<'_>) -> Result<u64, String> {
            let Some(field) = block.field(self.key) else {
                return Ok(self.default);
            };
            let Some(value) = field.value().ok().and_then(as_u64) else {
                return Err(format!("{} must be an integer", self.key));
            };
            if !(self.min..=self.max).contains(&value) {
                return Err(format!(
                    "{} must be {}-{} seconds",
                    self.key, self.min, self.max
                ));
            }
            Ok(value)
        }

        pub(crate) fn write(&self, value: u64, out: &mut String) {
            if value != self.default {
                out.push_str(&format!("  {} = {value}\n", self.key));
            }
        }
    }

    /// A required string field: absent, empty or whitespace-only rejects the
    /// block, and the value is always emitted.
    ///
    /// `trim_trailing_newlines` mirrors the readers' heredoc normalization.
    /// It is a round-trip property, not cosmetics: a heredoc body carries a
    /// trailing newline the writer would then re-quote, so without the trim
    /// `read → write → read` is not the identity and a save moves the file
    /// under the operator.
    pub(crate) struct TextField {
        key: &'static str,
        trim_trailing_newlines: bool,
    }

    impl TextField {
        pub(crate) const fn new(key: &'static str, trim_trailing_newlines: bool) -> Self {
            Self {
                key,
                trim_trailing_newlines,
            }
        }

        pub(crate) fn read(&self, block: &Block<'_>) -> Result<String, String> {
            let value = block
                .field(self.key)
                .and_then(|field| field.value().ok())
                .and_then(as_string)
                .map(|value| {
                    if self.trim_trailing_newlines {
                        value.trim_end_matches('\n').to_string()
                    } else {
                        value
                    }
                })
                .filter(|value| !value.trim().is_empty());
            value.ok_or_else(|| format!("missing {}", self.key))
        }

        pub(crate) fn write(&self, value: &str, out: &mut String) {
            out.push_str(&format!("  {} = {}\n", self.key, quote(value)));
        }
    }

    /// When a *present* string counts as "not said". The three readers this
    /// covers disagree, and the disagreement is load-bearing rather than
    /// sloppy, so it is declared per field instead of averaged.
    enum Absent {
        /// Only a missing field. An empty value is a **wrong** value and has
        /// to reach the per-kind check: `vault`'s `access = ""` warns about
        /// an invalid grant, and `agent`'s `harness = ""` reports an unknown
        /// harness — neither may quietly become "unset" and pick up a
        /// default.
        Missing,
        /// Missing, or the empty string. The common case: `model = ""` and no
        /// `model` line mean the same thing.
        Empty,
        /// …or whitespace only. `cron`'s `schedule`/`every`, whose
        /// exactly-one-trigger check must read `schedule = "   "` as unset —
        /// with it counted as set, that block is rejected for having two
        /// triggers instead of running on its `every`.
        Blank,
    }

    /// How a string value is rendered back out.
    enum Render {
        /// A WCL double-quoted literal.
        Quoted,
        /// A prompt body: a heredoc when the lexer would return it unchanged.
        /// Implies trimming trailing newlines on **read**, because a heredoc
        /// body carries one and re-quoting it would move the file under the
        /// operator on the next save.
        Prompt,
    }

    /// An optional string field — the same read-default/write-omission
    /// pairing [`BoolField`] owns for flags, for the `Option<String>` half of
    /// nearly every kind. Absent reads as `None`; `None` writes nothing.
    ///
    /// Splitting the two halves is how `write` came to have thirteen
    /// `if let Some(..)` arms that each have to remember which emptiness rule
    /// their reader used, ~700 lines away.
    pub(crate) struct OptTextField {
        key: &'static str,
        absent: Absent,
        render: Render,
    }

    impl OptTextField {
        /// Absent when missing or empty; written quoted.
        pub(crate) const fn new(key: &'static str) -> Self {
            Self {
                key,
                absent: Absent::Empty,
                render: Render::Quoted,
            }
        }

        /// Absent only when missing — see [`Absent::Missing`].
        pub(crate) const fn verbatim(key: &'static str) -> Self {
            Self {
                key,
                absent: Absent::Missing,
                render: Render::Quoted,
            }
        }

        /// Absent when missing, empty or whitespace-only — see
        /// [`Absent::Blank`].
        pub(crate) const fn blank_absent(key: &'static str) -> Self {
            Self {
                key,
                absent: Absent::Blank,
                render: Render::Quoted,
            }
        }

        /// A prompt body — see [`Render::Prompt`].
        pub(crate) const fn prompt(key: &'static str) -> Self {
            Self {
                key,
                absent: Absent::Empty,
                render: Render::Prompt,
            }
        }

        pub(crate) fn read(&self, block: &Block<'_>) -> Option<String> {
            block
                .field(self.key)
                .and_then(|field| field.value().ok())
                .and_then(as_string)
                .map(|value| match self.render {
                    Render::Prompt => value.trim_end_matches('\n').to_string(),
                    Render::Quoted => value,
                })
                .filter(|value| match self.absent {
                    Absent::Missing => true,
                    Absent::Empty => !value.is_empty(),
                    Absent::Blank => !value.trim().is_empty(),
                })
        }

        pub(crate) fn write(&self, value: Option<&str>, out: &mut String) {
            let Some(value) = value else { return };
            let literal = match self.render {
                Render::Prompt => prompt_literal(value),
                Render::Quoted => quote(value),
            };
            out.push_str(&format!("  {} = {literal}\n", self.key));
        }
    }

    /// A list-of-strings field: `agent`'s `disabled_tools`, its `remote`
    /// grants' `blocked_commands`, `test`'s `env` and `webhook`'s `filters`.
    ///
    /// The pairing here is **omit when empty**, and it is the one that bites
    /// hardest: an empty list and an absent field are the same state, so
    /// emitting `env = []` would be legal, round-trip clean, and still churn
    /// every workspace file on its next save. A field that is not a list at
    /// all reads as empty rather than rejecting the block — the hand-written
    /// readers' leniency, kept.
    ///
    /// Per-entry validation rides here too, because a bad entry rejects the
    /// **whole block** and that decision belongs next to the entries it
    /// judges, not 200 lines away in a reader loop.
    /// A rule every entry of a [`ListField`] must satisfy, paired with the
    /// operator-facing reason a block is skipped when one does not — phrased
    /// to follow "skipping <kind>: ".
    type EntryRule = (fn(&str) -> bool, &'static str);

    pub(crate) struct ListField {
        key: &'static str,
        valid: Option<EntryRule>,
        /// Drop empty entries and later duplicates, keeping first-seen order.
        /// `disabled_tools` alone: repeating a tool id is harmless and
        /// dropping the repeat keeps the written file canonical.
        unique: bool,
    }

    impl ListField {
        pub(crate) const fn new(key: &'static str) -> Self {
            Self {
                key,
                valid: None,
                unique: false,
            }
        }

        pub(crate) const fn unique(key: &'static str) -> Self {
            Self {
                key,
                valid: None,
                unique: true,
            }
        }

        pub(crate) const fn validated(
            key: &'static str,
            valid: fn(&str) -> bool,
            reason: &'static str,
        ) -> Self {
            Self {
                key,
                valid: Some((valid, reason)),
                unique: false,
            }
        }

        pub(crate) fn read(&self, block: &Block<'_>) -> Result<Vec<String>, String> {
            let mut items: Vec<String> = block
                .field(self.key)
                .and_then(|field| field.value().ok())
                .map(|value| match value {
                    Value::List(items) => items.iter().filter_map(as_string).collect(),
                    _ => Vec::new(),
                })
                .unwrap_or_default();
            if self.unique {
                items.retain(|item| !item.is_empty());
                let mut seen = std::collections::HashSet::new();
                items.retain(|item| seen.insert(item.clone()));
            }
            if let Some((valid, reason)) = self.valid {
                if let Some(bad) = items.iter().find(|item| !valid(item)) {
                    // The offending entry rides in the message rather than as
                    // a tracing field: `read_blocks` logs the reason string,
                    // and a list rejection nobody can locate is a bug report
                    // waiting to happen.
                    return Err(format!("{reason} (got {})", quote(bad)));
                }
            }
            Ok(items)
        }

        pub(crate) fn write(&self, items: &[String], out: &mut String) {
            if items.is_empty() {
                return;
            }
            out.push_str(&format!(
                "  {} = [{}]\n",
                self.key,
                items
                    .iter()
                    .map(|item| quote(item))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }

    /// A child block — `agent`'s `vault`/`remote`/`api`, `cron`'s
    /// `mail`/`ticket`. The same read-default/write-omission pairing one
    /// level down, plus the two things the hand-written nesting gets wrong by
    /// hand: the indent of the body and the pairing of `{` with `}`.
    ///
    /// The body is rendered by the ordinary field helpers at their usual one
    /// indent and then **shifted**, so a field declaration reads the same
    /// wherever it is used and nothing has to thread a depth parameter
    /// through. That is also what makes the one-line form free: the same body,
    /// squashed onto the header line.
    pub(crate) struct ChildBlock {
        kind: &'static str,
        inline: bool,
    }

    impl ChildBlock {
        /// `remote "build-host" {` … `}` over several lines.
        pub(crate) const fn new(kind: &'static str) -> Self {
            Self {
                kind,
                inline: false,
            }
        }

        /// `api { scope = "workspace" }` on one line — what the hand-written
        /// writer emits for the two single-field children.
        pub(crate) const fn inline(kind: &'static str) -> Self {
            Self { kind, inline: true }
        }

        /// The first child of this kind. `api`, `mail` and `ticket` are
        /// at-most-one, and a second one is ignored rather than rejected.
        pub(crate) fn first<'a>(&self, block: &Block<'a>) -> Option<Block<'a>> {
            let kind = self.kind;
            block.blocks().find(|child| child.kind() == kind)
        }

        /// Every child of this kind, in file order — `vault` and `remote`
        /// grants, which are lists.
        pub(crate) fn all<'a>(&self, block: &Block<'a>) -> Vec<Block<'a>> {
            let kind = self.kind;
            block
                .blocks()
                .filter(|child| child.kind() == kind)
                .collect()
        }

        pub(crate) fn write(
            &self,
            label: Option<&str>,
            out: &mut String,
            body: impl FnOnce(&mut String),
        ) {
            let mut inner = String::new();
            body(&mut inner);
            match label {
                Some(label) => out.push_str(&format!("  {} {} {{", self.kind, quote(label))),
                None => out.push_str(&format!("  {} {{", self.kind)),
            }
            if self.inline {
                let squashed = inner.lines().map(str::trim).collect::<Vec<_>>().join(" ");
                if squashed.is_empty() {
                    out.push_str("}\n");
                } else {
                    out.push_str(&format!(" {squashed} }}\n"));
                }
                return;
            }
            out.push('\n');
            for line in inner.lines() {
                out.push_str("  ");
                out.push_str(line);
                out.push('\n');
            }
            out.push_str("  }\n");
        }
    }

    /// How a kind's upsert treats a rename.
    ///
    /// `KeyedOnly` existed so `repo` and `package` could adopt the trait
    /// *without pretending* they support something they did not — an
    /// expand-phase trait that only modelled the rename-capable shape would
    /// have forced those two kinds to either grow behaviour in a migration
    /// commit or stay outside the seam forever. #31 chose to grow the
    /// behaviour, so **no kind uses `KeyedOnly` any more**. It is kept
    /// anyway, and not just out of caution: the test double `KeyedDef`
    /// exercises it, and it is the only executable statement of what the
    /// drift actually *was* — that a `prev_name`-shaped call against those
    /// two kinds used to append a second entry rather than rename the first.
    pub(crate) enum Rename {
        /// `upsert(root, def, prev_name)`: `prev_name` names the entry being
        /// replaced, so a rename is one call and a clash with an existing
        /// name is an error. Every kind, since #31.
        ByPrevName,
        /// The label is the whole key: an upsert replaces the entry with the
        /// same name or appends, and there is no way to express "this used to
        /// be called something else". No kind, since #31.
        KeyedOnly,
    }

    /// One kind of `workspace.wcl` block, as a parameter.
    ///
    /// Implementors own only what genuinely differs per kind — the field
    /// list, in both directions. Everything the eight copies share (label
    /// extraction, slug validation, duplicate rejection, the block header and
    /// footer, rename semantics, and the leniency contract that an invalid
    /// block warns and is skipped rather than making the whole workspace
    /// unreadable) belongs to the free functions below.
    pub(crate) trait BlockKind: Sized {
        /// The wcl keyword: `script` in `script "lint" { … }`.
        const KIND: &'static str;
        /// The noun operator-facing errors use. Defaults to [`Self::KIND`];
        /// `cron` overrides it with "cron job", which is what its
        /// hand-written messages already say.
        const NOUN: &'static str = Self::KIND;
        /// The indefinite article for `NOUN` — `agent` needs "an".
        const ARTICLE: &'static str = "a";
        /// The shape all eight kinds want, since #31. Nothing overrides it —
        /// see [`Rename`] for why the other arm is still there.
        const RENAME: Rename = Rename::ByPrevName;
        /// A kind that declares **no fields at all**, whose stanza is
        /// therefore one line: `vault "x" {}`. `vault` is the only one, and
        /// #32 gave it a const rather than letting [`write_blocks`] collapse
        /// any body that happens to come out empty — `package "defaults" {}`
        /// does exactly that and is written over three lines, so an
        /// instance-level rule would silently rewrite every operator's
        /// package declarations. "This kind has a body" is a property of the
        /// kind; "this instance's body is empty" is not the same claim.
        const BODYLESS: bool = false;

        /// The block's label. Every kind is keyed by one kebab-case slug.
        fn name(&self) -> &str;

        /// Parse the body of a block whose label has already been extracted,
        /// slug-checked and deduped. `Err` is the operator-facing reason this
        /// block is skipped, phrased to follow "skipping <kind>: ".
        ///
        /// `config` is the file being read, and is here for one reason: a
        /// kind whose **child** blocks can be individually invalid warns
        /// about them without failing the parent (`agent` drops a malformed
        /// vault, remote or api grant and keeps the definition). Those warns
        /// name the file, and an operator with several workspaces cannot act
        /// on one that does not.
        fn parse_body(block: &Block<'_>, name: String, config: &Path) -> Result<Self, String>;

        /// Render the lines between `<kind> "<name>" {` and `}` — and nothing
        /// else, so [`write_blocks`] owns the frame for every kind.
        fn write_body(&self, out: &mut String);
    }

    /// The shared reader loop. Leniency contract, identical for every kind: a
    /// block that fails any check warns and is skipped, because one bad block
    /// must never make a workspace unreadable — that would hide it from
    /// `discover` entirely.
    pub(crate) fn read_blocks<K: BlockKind>(doc: &Document, config: &Path) -> Vec<K> {
        let mut out: Vec<K> = Vec::new();
        for block in doc.blocks().filter(|block| block.kind() == K::KIND) {
            let Some(name) = block
                .labels()
                .ok()
                .and_then(|labels| labels.into_iter().next())
                .as_ref()
                .and_then(as_string)
            else {
                tracing::warn!(path = %config.display(), kind = K::KIND,
                    "skipping {} block without a name label", K::KIND);
                continue;
            };
            if !valid_slug(&name) || out.iter().any(|item| item.name() == name) {
                tracing::warn!(path = %config.display(), kind = K::KIND, name = %name,
                    "skipping invalid or duplicate {} definition", K::KIND);
                continue;
            }
            match K::parse_body(&block, name.clone(), config) {
                Ok(def) => out.push(def),
                Err(reason) => {
                    tracing::warn!(path = %config.display(), kind = K::KIND, name = %name,
                        "skipping {}: {reason}", K::KIND);
                }
            }
        }
        out
    }

    /// The shared writer loop, appending to the canonical file `write`
    /// regenerates. The leading blank line and the `"` around the label match
    /// the hand-written stanzas byte for byte — the label needs no escaping
    /// because `read_blocks` only ever admits a slug.
    pub(crate) fn write_blocks<K: BlockKind>(items: &[K], out: &mut String) {
        for item in items {
            if K::BODYLESS {
                out.push_str(&format!("\n{} \"{}\" {{}}\n", K::KIND, item.name()));
                continue;
            }
            out.push_str(&format!("\n{} \"{}\" {{\n", K::KIND, item.name()));
            item.write_body(out);
            out.push_str("}\n");
        }
    }

    /// Insert or replace one definition in a kind's list, per [`Rename`].
    /// Takes the list rather than a workspace root so the caller keeps the
    /// read-modify-write of the whole file, which is still `write`'s job.
    pub(crate) fn upsert_block<K: BlockKind>(
        items: &mut Vec<K>,
        def: K,
        prev_name: Option<&str>,
    ) -> Result<()> {
        match K::RENAME {
            Rename::ByPrevName => {
                let prev = prev_name.unwrap_or(def.name()).to_string();
                if def.name() != prev && items.iter().any(|item| item.name() == def.name()) {
                    bail!(
                        "{} {} named \"{}\" already exists",
                        K::ARTICLE,
                        K::NOUN,
                        def.name()
                    );
                }
                match items.iter_mut().find(|item| item.name() == prev) {
                    Some(slot) => *slot = def,
                    // An explicit `prev_name` that matches nothing is a
                    // rename of something that is gone, never a create — the
                    // caller believed it was editing an entry that another
                    // writer has since removed.
                    None if prev_name.is_some() => bail!("no {} named \"{prev}\"", K::NOUN),
                    None => items.push(def),
                }
            }
            Rename::KeyedOnly => {
                if prev_name.is_some_and(|prev| prev != def.name()) {
                    bail!("renaming a {} is not supported", K::NOUN);
                }
                match items.iter_mut().find(|item| item.name() == def.name()) {
                    Some(slot) => *slot = def,
                    None => items.push(def),
                }
            }
        }
        Ok(())
    }

    /// Remove one definition. Deleting something that is not there is an
    /// error for every kind today, and stays one: it means the caller's view
    /// of the workspace is stale.
    pub(crate) fn delete_block<K: BlockKind>(items: &mut Vec<K>, name: &str) -> Result<()> {
        let before = items.len();
        items.retain(|item| item.name() != name);
        if items.len() == before {
            bail!("no {} named \"{name}\"", K::NOUN);
        }
        Ok(())
    }

    const SCRIPT_COMMAND: TextField = TextField::new("command", true);
    const SCRIPT_TIMEOUT: IntField =
        IntField::new("timeout", DEFAULT_SCRIPT_TIMEOUT_SECS, 1, 86_400);
    const SCRIPT_MAILBOX: BoolField = BoolField::new("mailbox", false);

    /// The first kind through the seam. Field order in `parse_body` is
    /// load-bearing: `?` short-circuits, so it decides which reason a block
    /// failing two checks is reported with, and it is the order
    /// `read_scripts` checks in.
    impl BlockKind for ScriptDef {
        const KIND: &'static str = "script";

        fn name(&self) -> &str {
            &self.name
        }

        fn parse_body(block: &Block<'_>, name: String, _config: &Path) -> Result<Self, String> {
            Ok(ScriptDef {
                name,
                command: SCRIPT_COMMAND.read(block)?,
                timeout_secs: SCRIPT_TIMEOUT.read(block)?,
                mailbox: SCRIPT_MAILBOX.read(block),
            })
        }

        fn write_body(&self, out: &mut String) {
            SCRIPT_COMMAND.write(&self.command, out);
            SCRIPT_TIMEOUT.write(self.timeout_secs, out);
            SCRIPT_MAILBOX.write(self.mailbox, out);
        }
    }

    const TEST_COMMAND: TextField = TextField::new("command", true);
    const TEST_REPO: OptTextField = OptTextField::new("repo");
    const TEST_DIR: OptTextField = OptTextField::new("dir");
    const TEST_TIMEOUT: IntField = IntField::new("timeout", DEFAULT_TEST_TIMEOUT_SECS, 1, 86_400);
    const TEST_ENV: ListField =
        ListField::validated("env", valid_env_pair, "env entries must be \"KEY=VALUE\"");

    /// `test` is `script` plus two optional strings and a list — the kind
    /// that shows the vocabulary is enough on its own, with no per-kind prose
    /// beyond `repo`'s slug rule.
    impl BlockKind for TestDef {
        const KIND: &'static str = "test";

        fn name(&self) -> &str {
            &self.name
        }

        fn parse_body(block: &Block<'_>, name: String, _config: &Path) -> Result<Self, String> {
            // Check order decides which reason a block failing twice is
            // reported with, and this is `read_tests`'s order.
            let command = TEST_COMMAND.read(block)?;
            let timeout_secs = TEST_TIMEOUT.read(block)?;
            let repo = TEST_REPO.read(block);
            if repo.as_deref().is_some_and(|repo| !valid_slug(repo)) {
                return Err("repo must be a kebab-case slug".into());
            }
            let env = TEST_ENV.read(block)?;
            Ok(TestDef {
                name,
                command,
                repo,
                // `dir` is deliberately unvalidated here, as it always has
                // been: it is confined below the checkout at run time
                // (`gitrepo::resolve_spawn_dir`), where the checkout exists.
                dir: TEST_DIR.read(block),
                timeout_secs,
                env,
            })
        }

        fn write_body(&self, out: &mut String) {
            TEST_COMMAND.write(&self.command, out);
            TEST_REPO.write(self.repo.as_deref(), out);
            TEST_DIR.write(self.dir.as_deref(), out);
            TEST_TIMEOUT.write(self.timeout_secs, out);
            TEST_ENV.write(&self.env, out);
        }
    }

    // `harness` is read verbatim rather than as a `TextField`: an empty value
    // must reach the allowlist check below and be reported as an unknown
    // harness, not as a missing one.
    const AGENT_HARNESS: OptTextField = OptTextField::verbatim("harness");
    const AGENT_MODEL: OptTextField = OptTextField::new("model");
    const AGENT_SUBSCRIPTION: OptTextField = OptTextField::new("subscription");
    const AGENT_PROMPT: OptTextField = OptTextField::prompt("prompt");
    const AGENT_SYSTEM_PROMPT: OptTextField = OptTextField::prompt("system_prompt");
    // Same reason as `harness`: `system_prompt_mode = ""` is a typo, and it
    // must not read as absent and quietly become "append".
    const AGENT_SYSTEM_PROMPT_MODE: OptTextField = OptTextField::verbatim("system_prompt_mode");
    const AGENT_DISABLED_TOOLS: ListField = ListField::unique("disabled_tools");
    const AGENT_PINNED: BoolField = BoolField::new("pinned", false);
    const AGENT_TASK_WORKTREE: BoolField = BoolField::new("task_worktree", true);
    const AGENT_MAILBOX: BoolField = BoolField::new("mailbox", true);
    const AGENT_LEADER: BoolField = BoolField::new("leader", false);
    const AGENT_VAULT: ChildBlock = ChildBlock::inline("vault");
    const VAULT_ACCESS: OptTextField = OptTextField::verbatim("access");
    const AGENT_REMOTE: ChildBlock = ChildBlock::new("remote");
    const REMOTE_ELEVATION: BoolField = BoolField::new("elevation", false);
    const REMOTE_INTERACTIVE: BoolField = BoolField::new("interactive", false);
    const REMOTE_BLOCKED_COMMANDS: ListField = ListField::new("blocked_commands");
    const AGENT_API: ChildBlock = ChildBlock::inline("api");
    const API_SCOPE: OptTextField = OptTextField::verbatim("scope");

    /// The kind with the most surface: three capability child blocks, a
    /// coupled prompt/mode pair, and an allowlist.
    ///
    /// The three grant lists share a rule the field helpers cannot express
    /// and that is deliberate — **a bad grant drops the grant, not the
    /// definition**. Failing the whole block would take an agent offline over
    /// a typo in a capability it may not even use, while dropping the grant
    /// fails closed on exactly the capability that was mistyped.
    impl BlockKind for AgentDef {
        const KIND: &'static str = "agent";
        const ARTICLE: &'static str = "an";

        fn name(&self) -> &str {
            &self.name
        }

        fn parse_body(block: &Block<'_>, name: String, config: &Path) -> Result<Self, String> {
            let harness = AGENT_HARNESS.read(block).ok_or("missing harness")?;
            // Whole-block invariant, not a field declaration (#16): the value
            // has to name a harness this build can actually spawn.
            if !HARNESSES.contains(&harness.as_str()) {
                return Err(format!(
                    "unknown harness (expected one of {})",
                    HARNESSES.join(", ")
                ));
            }
            let system_prompt = AGENT_SYSTEM_PROMPT.read(block);
            // The mode is meaningless without a body, so it is read only when
            // there is one — and an unreadable mode rejects the block rather
            // than falling back to "append", which would silently *append* a
            // system prompt the operator meant to replace with.
            let system_prompt_mode = match &system_prompt {
                None => None,
                Some(_) => match AGENT_SYSTEM_PROMPT_MODE
                    .read(block)
                    .as_deref()
                    .unwrap_or("append")
                {
                    "append" => Some(crate::runner_defaults::SystemPromptMode::Append),
                    "replace" => Some(crate::runner_defaults::SystemPromptMode::Replace),
                    _ => return Err("invalid system_prompt_mode".into()),
                },
            };
            Ok(AgentDef {
                harness,
                model: AGENT_MODEL.read(block),
                prompt: AGENT_PROMPT.read(block),
                system_prompt,
                system_prompt_mode,
                subscription: AGENT_SUBSCRIPTION.read(block),
                vaults: AGENT_VAULT
                    .all(block)
                    .into_iter()
                    .filter_map(|grant| {
                        let selector = grant
                            .labels()
                            .ok()?
                            .into_iter()
                            .next()
                            .as_ref()
                            .and_then(as_string)?;
                        let access = VAULT_ACCESS.read(&grant)?;
                        if !valid_vault_selector(&selector)
                            || !matches!(access.as_str(), "read" | "write")
                        {
                            tracing::warn!(path = %config.display(), agent = %name, vault = %selector, "skipping invalid vault grant");
                            return None;
                        }
                        Some(VaultGrant {
                            vault: selector,
                            access,
                        })
                    })
                    .collect(),
                disabled_tools: AGENT_DISABLED_TOOLS.read(block)?,
                remotes: AGENT_REMOTE
                    .all(block)
                    .into_iter()
                    .filter_map(|grant| {
                        let machine = grant
                            .labels()
                            .ok()?
                            .into_iter()
                            .next()
                            .as_ref()
                            .and_then(as_string)?;
                        if !valid_slug(&machine) {
                            tracing::warn!(path = %config.display(), agent = %name, remote = %machine, "skipping invalid remote grant");
                            return None;
                        }
                        Some(RemoteGrant {
                            machine,
                            elevation: REMOTE_ELEVATION.read(&grant),
                            interactive: REMOTE_INTERACTIVE.read(&grant),
                            // Infallible: the list carries no validator, so
                            // the `?` can only be the block's own rejection.
                            blocked_commands: REMOTE_BLOCKED_COMMANDS.read(&grant).ok()?,
                        })
                    })
                    .collect(),
                // Fail closed: an `api` block with an unknown or missing
                // scope grants nothing rather than defaulting to the narrower
                // value — a typo must never look like a working grant.
                api: AGENT_API.first(block).and_then(|grant| {
                    let scope = API_SCOPE.read(&grant).as_deref().and_then(ApiScope::parse);
                    if scope.is_none() {
                        tracing::warn!(path = %config.display(), agent = %name,
                            "skipping api grant: scope must be \"workspace\" or \"global\"");
                    }
                    scope.map(|scope| ApiGrant { scope })
                }),
                pinned: AGENT_PINNED.read(block),
                task_worktree: AGENT_TASK_WORKTREE.read(block),
                mailbox: AGENT_MAILBOX.read(block),
                leader: AGENT_LEADER.read(block),
                name,
            })
        }

        fn write_body(&self, out: &mut String) {
            AGENT_HARNESS.write(Some(&self.harness), out);
            AGENT_MODEL.write(self.model.as_deref(), out);
            AGENT_SUBSCRIPTION.write(self.subscription.as_deref(), out);
            AGENT_PROMPT.write(self.prompt.as_deref(), out);
            // The mode rides with the body it modifies — writing it alone
            // would produce a line the reader ignores, and losing it while
            // keeping the body would silently change what the agent does.
            if let Some(prompt) = &self.system_prompt {
                let mode = self.system_prompt_mode.unwrap_or_default();
                AGENT_SYSTEM_PROMPT_MODE.write(Some(mode.as_str()), out);
                AGENT_SYSTEM_PROMPT.write(Some(prompt), out);
            }
            AGENT_DISABLED_TOOLS.write(&self.disabled_tools, out);
            for grant in &self.remotes {
                AGENT_REMOTE.write(Some(&grant.machine), out, |body| {
                    REMOTE_ELEVATION.write(grant.elevation, body);
                    REMOTE_INTERACTIVE.write(grant.interactive, body);
                    REMOTE_BLOCKED_COMMANDS.write(&grant.blocked_commands, body);
                });
            }
            AGENT_PINNED.write(self.pinned, out);
            AGENT_TASK_WORKTREE.write(self.task_worktree, out);
            AGENT_MAILBOX.write(self.mailbox, out);
            AGENT_LEADER.write(self.leader, out);
            for grant in &self.vaults {
                AGENT_VAULT.write(Some(&grant.vault), out, |body| {
                    VAULT_ACCESS.write(Some(&grant.access), body);
                });
            }
            if let Some(grant) = &self.api {
                AGENT_API.write(None, out, |body| {
                    API_SCOPE.write(Some(grant.scope.as_str()), body);
                });
            }
        }
    }

    const CRON_SCHEDULE: OptTextField = OptTextField::blank_absent("schedule");
    const CRON_EVERY: OptTextField = OptTextField::blank_absent("every");
    const CRON_SCRIPT: OptTextField = OptTextField::new("script");
    const CRON_ENABLED: BoolField = BoolField::new("enabled", true);
    const CRON_MAIL: ChildBlock = ChildBlock::new("mail");
    const CRON_MAIL_TO: TextField = TextField::new("to", false);
    const CRON_MAIL_BODY: TextField = TextField::new("body", false);
    const CRON_TICKET: ChildBlock = ChildBlock::new("ticket");
    const CRON_TICKET_TITLE: TextField = TextField::new("title", false);
    const CRON_TICKET_DESCRIPTION: OptTextField = OptTextField::new("description");
    const CRON_TICKET_COLUMN: OptTextField = OptTextField::new("column");
    const CRON_TICKET_BOARD: OptTextField = OptTextField::new("board");

    /// The kind with the most *invariants*: exactly one trigger and exactly
    /// one action, neither of which is a property of any single field. Both
    /// stay prose here (#16), and both are why the trigger fields are
    /// [`Absent::Blank`] — a whitespace-only `schedule` counted as set would
    /// reject a block whose real trigger is its `every`.
    ///
    /// Trigger expressions are validated on read so the scheduler, which
    /// re-reads every `workspace.wcl` once a minute, never re-warns per tick.
    impl BlockKind for CronDef {
        const KIND: &'static str = "cron";
        const NOUN: &'static str = "cron job";

        fn name(&self) -> &str {
            &self.name
        }

        fn parse_body(block: &Block<'_>, name: String, _config: &Path) -> Result<Self, String> {
            let schedule = CRON_SCHEDULE.read(block);
            let every = CRON_EVERY.read(block);
            match (&schedule, &every) {
                (Some(expr), None) => {
                    if let Err(e) = crate::cron::CronExpr::parse(expr) {
                        return Err(format!("invalid schedule: {e}"));
                    }
                }
                (None, Some(expr)) => {
                    if let Err(e) = crate::cron::parse_every(expr) {
                        return Err(format!("invalid every: {e}"));
                    }
                }
                _ => return Err("exactly one of schedule or every is required".into()),
            }
            let script = CRON_SCRIPT.read(block);
            if script.as_deref().is_some_and(|script| !valid_slug(script)) {
                return Err("script must be a kebab-case definition name".into());
            }
            // The child readers report in the parent's vocabulary
            // ("mail.body is required"), so a missing field inside a child is
            // not confused with the same key at the top level.
            let mail = CRON_MAIL
                .first(block)
                .map(|mail| {
                    const TO: &str = "mail.to must be \"user\" or a kebab-case definition name";
                    let to = CRON_MAIL_TO.read(&mail).map_err(|_| TO.to_string())?;
                    if to != "user" && !valid_slug(&to) {
                        return Err(TO.to_string());
                    }
                    let body = CRON_MAIL_BODY
                        .read(&mail)
                        .map_err(|_| "mail.body is required".to_string())?;
                    Ok(CronMail { to, body })
                })
                .transpose()?;
            let ticket = CRON_TICKET
                .first(block)
                .map(|ticket| -> Result<CronTicket, String> {
                    let title = CRON_TICKET_TITLE
                        .read(&ticket)
                        .map_err(|_| "ticket.title is required".to_string())?;
                    Ok(CronTicket {
                        title,
                        description: CRON_TICKET_DESCRIPTION.read(&ticket).unwrap_or_default(),
                        column: CRON_TICKET_COLUMN.read(&ticket),
                        board: CRON_TICKET_BOARD.read(&ticket),
                    })
                })
                .transpose()?;
            let actions = usize::from(script.is_some())
                + usize::from(mail.is_some())
                + usize::from(ticket.is_some());
            if actions != 1 {
                return Err("exactly one of script, mail or ticket is required".into());
            }
            Ok(CronDef {
                name,
                schedule,
                every,
                script,
                mail,
                ticket,
                enabled: CRON_ENABLED.read(block),
            })
        }

        fn write_body(&self, out: &mut String) {
            CRON_SCHEDULE.write(self.schedule.as_deref(), out);
            CRON_EVERY.write(self.every.as_deref(), out);
            CRON_SCRIPT.write(self.script.as_deref(), out);
            if let Some(mail) = &self.mail {
                CRON_MAIL.write(None, out, |body| {
                    CRON_MAIL_TO.write(&mail.to, body);
                    CRON_MAIL_BODY.write(&mail.body, body);
                });
            }
            if let Some(ticket) = &self.ticket {
                CRON_TICKET.write(None, out, |body| {
                    CRON_TICKET_TITLE.write(&ticket.title, body);
                    CRON_TICKET_DESCRIPTION.write(
                        Some(ticket.description.as_str()).filter(|d| !d.is_empty()),
                        body,
                    );
                    CRON_TICKET_COLUMN.write(ticket.column.as_deref(), body);
                    CRON_TICKET_BOARD.write(ticket.board.as_deref(), body);
                });
            }
            CRON_ENABLED.write(self.enabled, out);
        }
    }

    // `url` is an `OptTextField` plus an explicit "missing url" rather than a
    // `TextField`, and the difference is one shape: `TextField` also rejects
    // a whitespace-only value, and `read_repos` accepts one. #31 is a
    // migration, not a policy change — and the stricter reading is not even
    // obviously the better one here, because rejecting the block makes the
    // repo vanish from the sidebar, while accepting it leaves a visible entry
    // that fails loudly at clone time with the operator's own typo in the
    // message.
    const REPO_URL: OptTextField = OptTextField::new("url");
    const REPO_CREDENTIAL: OptTextField = OptTextField::new("credential");

    /// The smallest kind: a url and the *name* of a git credential (never
    /// secret material — see [`RepoDef`]).
    ///
    /// It takes the default [`Rename::ByPrevName`] like every other kind
    /// since #31, but note precisely what that buys and what it does not: it
    /// makes the *list* operation correct under a rename, and it does not
    /// make renaming a repo safe. The name is a filesystem path and a
    /// cross-reference key; [`super::upsert_repo`] carries the full argument
    /// and is why no `prev_name`-taking entry point exists.
    impl BlockKind for RepoDef {
        const KIND: &'static str = "repo";

        fn name(&self) -> &str {
            &self.name
        }

        fn parse_body(block: &Block<'_>, name: String, _config: &Path) -> Result<Self, String> {
            Ok(RepoDef {
                name,
                url: REPO_URL.read(block).ok_or("missing url")?,
                credential: REPO_CREDENTIAL.read(block),
            })
        }

        fn write_body(&self, out: &mut String) {
            REPO_URL.write(Some(&self.url), out);
            REPO_CREDENTIAL.write(self.credential.as_deref(), out);
        }
    }

    const PACKAGE_REPO: OptTextField = OptTextField::new("repo");
    const PACKAGE_VERSION: OptTextField = OptTextField::new("version");
    const PACKAGE_INTO: OptTextField = OptTextField::new("into");
    // The pairing #16 held up as the example, and the reason the helper
    // exists: **default true on read, emitted only when false on write**.
    // Getting it wrong is silent in both directions — a dropped writer half
    // turns an operator's `worktrees = false` back into `true` on the next
    // unrelated save, which redeploys the package into every worktree of the
    // target repo; a dropped reader half stops the line meaning anything.
    const PACKAGE_WORKTREES: BoolField = BoolField::new("worktrees", true);
    const PACKAGE_GIT_EXCLUDE: BoolField = BoolField::new("git_exclude", true);

    /// Desired state for one deployed package. Three optional strings with a
    /// validation rule each, and the two default-true flags above.
    ///
    /// `into` is checked for *shape* here and for *existence* nowhere in this
    /// impl: whether it names a real workspace repo is a question about the
    /// whole [`super::StoredWorkspace`], which the trait deliberately cannot
    /// see. It lives in [`super::validate_package_into`], on the write path
    /// only — a declaration pointing at a repo that has since been removed
    /// still reads, exactly as it always has.
    impl BlockKind for PackageDecl {
        const KIND: &'static str = "package";

        fn name(&self) -> &str {
            &self.name
        }

        fn parse_body(block: &Block<'_>, name: String, _config: &Path) -> Result<Self, String> {
            // `read_packages`'s check order, which decides which reason a
            // block failing two of them is reported with.
            let repo = PACKAGE_REPO.read(block);
            if repo.as_deref().is_some_and(|repo| !valid_slug(repo)) {
                return Err("repo must be a kebab-case slug".into());
            }
            let into = PACKAGE_INTO.read(block);
            if into.as_deref().is_some_and(|into| !valid_slug(into)) {
                return Err("into must name a workspace repo (kebab-case slug)".into());
            }
            let version = PACKAGE_VERSION.read(block);
            if version
                .as_deref()
                .is_some_and(|version| !valid_version_tag(version))
            {
                return Err("invalid version tag".into());
            }
            Ok(PackageDecl {
                name,
                repo,
                version,
                into,
                worktrees: PACKAGE_WORKTREES.read(block),
                git_exclude: PACKAGE_GIT_EXCLUDE.read(block),
            })
        }

        fn write_body(&self, out: &mut String) {
            // Emission order is `write_packages`', which is *not* the order
            // the fields are read and validated in — `into` is written last
            // of the three and checked second of the three. Both orders are
            // load-bearing for different reasons (bytes on disk; which reason
            // an invalid block reports), so neither may be "tidied" into the
            // other.
            PACKAGE_REPO.write(self.repo.as_deref(), out);
            PACKAGE_VERSION.write(self.version.as_deref(), out);
            PACKAGE_INTO.write(self.into.as_deref(), out);
            PACKAGE_WORKTREES.write(self.worktrees, out);
            PACKAGE_GIT_EXCLUDE.write(self.git_exclude, out);
        }
    }

    // `to` is `Absent::Empty` and `secret_file` is `Absent::Blank` because
    // `read_webhooks` genuinely disagrees about the two. The asymmetry is
    // load-bearing for one of them and only cosmetic for the other, and it is
    // worth knowing which is which: `secret_file = "   "` read as *said*
    // becomes a path the delivery route opens, so `Blank` is what makes an
    // unauthenticable hook skipped rather than live. `to = "   "` is skipped
    // either way — as an invalid mailbox under `Empty`, as a missing one under
    // `Blank` — so there the choice only decides which reason the operator is
    // told, and `Empty` is the hand-written reader's.
    const WEBHOOK_TO: OptTextField = OptTextField::new("to");
    const WEBHOOK_SECRET_FILE: OptTextField = OptTextField::blank_absent("secret_file");
    const WEBHOOK_EVENT: OptTextField = OptTextField::new("event");
    const WEBHOOK_FILTERS: ListField = ListField::validated(
        "filters",
        super::valid_filter,
        "filters must be \"dotted.path=value\"",
    );
    const WEBHOOK_ENABLED: BoolField = BoolField::new("enabled", true);

    /// An inbound webhook — an ordinary kind on a field list, and the whole of
    /// the migration's easy half (#32).
    ///
    /// What made it drift was not its shape but its *absence of one*: it had
    /// no upsert and no delete, because nothing in the bridge had ever written
    /// a `webhook` block. See [`super::upsert_webhook`].
    impl BlockKind for WebhookDef {
        const KIND: &'static str = "webhook";

        fn name(&self) -> &str {
            &self.name
        }

        fn parse_body(block: &Block<'_>, name: String, _config: &Path) -> Result<Self, String> {
            // `read_webhooks`' check order, which decides which reason a block
            // failing two of them is reported with.
            let to = WEBHOOK_TO
                .read(block)
                .ok_or("missing to (a mailbox: \"user\" or a definition name)")?;
            if to != "user" && !valid_slug(&to) {
                return Err("to must be \"user\" or a kebab-case definition name".into());
            }
            let secret_file = WEBHOOK_SECRET_FILE
                .read(block)
                .ok_or("missing secret_file")?;
            Ok(WebhookDef {
                name,
                to,
                secret_file,
                event: WEBHOOK_EVENT.read(block),
                filters: WEBHOOK_FILTERS.read(block)?,
                enabled: WEBHOOK_ENABLED.read(block),
            })
        }

        fn write_body(&self, out: &mut String) {
            WEBHOOK_TO.write(Some(&self.to), out);
            WEBHOOK_SECRET_FILE.write(Some(&self.secret_file), out);
            WEBHOOK_EVENT.write(self.event.as_deref(), out);
            WEBHOOK_FILTERS.write(&self.filters, out);
            WEBHOOK_ENABLED.write(self.enabled, out);
        }
    }

    /// A workspace memory vault. The kind with **no body at all** — its whole
    /// declaration is its name — so `parse_body` cannot fail and `write_body`
    /// emits nothing. See [`BlockKind::BODYLESS`] for the one line of writer
    /// behaviour that follows from that.
    ///
    /// Read and write are therefore trivial, and were never where this kind's
    /// drift lived: its `add`/`delete`/`remove-grants` trio was, and the
    /// cascade in [`super::delete_vault`] is the part that stayed outside the
    /// trait. Note also what this is **not** — `AgentDef::parse_body` reads
    /// `vault` *child* blocks, the grants an agent holds, and those are
    /// [`VaultGrant`]s with a scoped selector and an access mode. Two
    /// different things spelled the same way (#30).
    impl BlockKind for VaultDef {
        const KIND: &'static str = "vault";
        const BODYLESS: bool = true;

        fn name(&self) -> &str {
            &self.name
        }

        fn parse_body(_block: &Block<'_>, name: String, _config: &Path) -> Result<Self, String> {
            Ok(VaultDef { name })
        }

        fn write_body(&self, _out: &mut String) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_discovers_and_renames_workspaces() {
        let temp = tempfile::tempdir().unwrap();
        let first = create(temp.path(), "My Project").unwrap();
        let second = create(temp.path(), "My Project").unwrap();
        assert_eq!(first.id, "my-project");
        assert_eq!(second.id, "my-project-2");
        let mut loaded = discover(temp.path()).unwrap();
        assert_eq!(loaded.len(), 2);
        loaded[0].name = "Renamed".into();
        write(&loaded[0]).unwrap();
        assert_eq!(read(&loaded[0].root).unwrap().name, "Renamed");
    }

    #[test]
    fn ignores_directories_without_metadata_and_rejects_non_child_delete() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("plain-project")).unwrap();
        assert!(discover(temp.path()).unwrap().is_empty());
        let outside = tempfile::tempdir().unwrap();
        assert!(delete(temp.path(), outside.path()).is_err());
    }

    #[test]
    fn agent_definitions_round_trip_including_multiline_prompts() {
        let temp = tempfile::tempdir().unwrap();
        let mut ws = create(temp.path(), "Agents").unwrap();
        ws.agents = vec![
            AgentDef {
                name: "testbot".into(),
                harness: "claude".into(),
                model: Some("claude-sonnet-5".into()),
                prompt: Some("You are testbot.\nReply \"briefly\" — with ${care}.".into()),
                system_prompt: Some("You are the senior reviewer.\nBe exact.".into()),
                system_prompt_mode: Some(crate::runner_defaults::SystemPromptMode::Replace),
                subscription: Some("work-account".into()),
                vaults: vec![VaultGrant {
                    vault: "global/shared".into(),
                    access: "read".into(),
                }],
                disabled_tools: vec!["WebSearch".into(), "Bash".into()],
                remotes: vec![RemoteGrant {
                    machine: "build-host".into(),
                    elevation: true,
                    interactive: false,
                    blocked_commands: vec!["rm\\s+-rf".into()],
                }],
                api: Some(ApiGrant {
                    scope: ApiScope::Workspace,
                }),
                pinned: true,
                task_worktree: false,
                mailbox: false,
                leader: true,
            },
            AgentDef {
                name: "plain".into(),
                harness: "codex".into(),
                model: None,
                prompt: Some("one line with \\backslash".into()),
                system_prompt: None,
                system_prompt_mode: None,
                subscription: None,
                vaults: Vec::new(),
                disabled_tools: Vec::new(),
                remotes: Vec::new(),
                api: None,
                pinned: false,
                task_worktree: true,
                mailbox: true,
                leader: false,
            },
        ];
        ws.vaults = vec![VaultDef {
            name: "project-memory".into(),
        }];
        write(&ws).unwrap();
        let source = std::fs::read_to_string(ws.root.join("workspace.wcl")).unwrap();
        assert!(source.contains("pinned = true"));
        assert!(source.contains("task_worktree = false"));
        assert_eq!(source.matches("pinned =").count(), 1);
        assert_eq!(source.matches("task_worktree =").count(), 1);
        // Non-default mailbox/leader values round-trip; defaults stay silent.
        assert_eq!(source.matches("mailbox =").count(), 1);
        assert!(source.contains("mailbox = false"));
        assert_eq!(source.matches("leader =").count(), 1);
        assert!(source.contains("leader = true"));
        assert_eq!(source.matches("api {").count(), 1);
        assert!(source.contains("api { scope = \"workspace\" }"));
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.agents, ws.agents);
        assert_eq!(leader_names(&loaded.agents), vec!["testbot".to_string()]);
        assert_eq!(loaded.vaults, ws.vaults);

        // An indented multi-line prompt survives via the quoted fallback
        // (a heredoc would strip the common indent).
        ws.agents[0].prompt = Some("  indented\n  lines".into());
        write(&ws).unwrap();
        assert_eq!(
            read(&ws.root).unwrap().agents[0].prompt,
            ws.agents[0].prompt
        );
    }

    #[test]
    fn upsert_delete_and_identity_rewrite_preserve_agents() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Agents").unwrap();
        let def = AgentDef {
            name: "testbot".into(),
            harness: "claude".into(),
            model: None,
            prompt: None,
            system_prompt: None,
            system_prompt_mode: None,
            subscription: None,
            vaults: Vec::new(),
            disabled_tools: Vec::new(),
            remotes: Vec::new(),
            api: None,
            pinned: false,
            task_worktree: true,
            mailbox: true,
            leader: false,
        };
        upsert_agent(&ws.root, def.clone(), None).unwrap();
        // Update in place.
        let updated = AgentDef {
            model: Some("claude-sonnet-5".into()),
            ..def.clone()
        };
        upsert_agent(&ws.root, updated.clone(), None).unwrap();
        assert_eq!(read(&ws.root).unwrap().agents, vec![updated.clone()]);
        // Rename.
        let renamed = AgentDef {
            name: "helper".into(),
            ..updated
        };
        upsert_agent(&ws.root, renamed.clone(), Some("testbot")).unwrap();
        assert_eq!(read(&ws.root).unwrap().agents, vec![renamed.clone()]);
        // Renaming onto an existing name fails.
        upsert_agent(&ws.root, def.clone(), None).unwrap();
        let clash = AgentDef {
            name: "helper".into(),
            ..def
        };
        assert!(upsert_agent(&ws.root, clash, Some("testbot")).is_err());
        // Workspace rename keeps the definitions.
        write_identity(&ws.root, &ws.id, "Renamed").unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.name, "Renamed");
        assert_eq!(loaded.agents.len(), 2);
        // Delete.
        delete_agent(&ws.root, "helper").unwrap();
        assert_eq!(read(&ws.root).unwrap().agents.len(), 1);
        assert!(delete_agent(&ws.root, "helper").is_err());
    }

    #[test]
    fn script_definitions_round_trip_rename_and_delete() {
        let temp = tempfile::tempdir().unwrap();
        let mut ws = create(temp.path(), "Scripts").unwrap();
        ws.scripts = vec![ScriptDef {
            name: "lint".into(),
            command: "printf '%s\\n' \"quoted\"\ncargo clippy".into(),
            timeout_secs: 90,
            mailbox: true,
        }];
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().scripts, ws.scripts);
        let source = std::fs::read_to_string(ws.root.join("workspace.wcl")).unwrap();
        assert!(source.contains("mailbox = true"));

        let renamed = ScriptDef {
            name: "check".into(),
            command: "cargo test".into(),
            timeout_secs: DEFAULT_SCRIPT_TIMEOUT_SECS,
            mailbox: false,
        };
        upsert_script(&ws.root, renamed.clone(), Some("lint")).unwrap();
        assert_eq!(read(&ws.root).unwrap().scripts, vec![renamed]);
        write_identity(&ws.root, &ws.id, "Renamed").unwrap();
        assert_eq!(read(&ws.root).unwrap().scripts.len(), 1);
        delete_script(&ws.root, "check").unwrap();
        assert!(read(&ws.root).unwrap().scripts.is_empty());
        assert!(delete_script(&ws.root, "check").is_err());
    }

    #[test]
    fn invalid_script_blocks_are_skipped() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Scripts").unwrap();
        let path = ws.root.join("workspace.wcl");
        let mut source = std::fs::read_to_string(&path).unwrap();
        source.push_str(
            "\nscript \"good\" { command = \"true\" }\n\
             script \"good\" { command = \"duplicate\" }\n\
             script \"Bad Name\" { command = \"true\" }\n\
             script \"missing\" {}\n\
             script \"slow\" { command = \"true\" timeout = 0 }\n\
             script \"typed-wrong\" { command = \"true\" timeout = \"fast\" }\n",
        );
        std::fs::write(path, source).unwrap();
        let scripts = read(&ws.root).unwrap().scripts;
        assert_eq!(scripts.len(), 1);
        assert_eq!(scripts[0].name, "good");
        assert_eq!(scripts[0].timeout_secs, DEFAULT_SCRIPT_TIMEOUT_SECS);
    }

    #[test]
    fn test_definitions_round_trip_rename_and_delete() {
        let temp = tempfile::tempdir().unwrap();
        let mut ws = create(temp.path(), "Tests").unwrap();
        ws.tests = vec![
            TestDef {
                name: "e2e-ui".into(),
                command: "just e2e".into(),
                repo: Some("myapp".into()),
                dir: Some("web".into()),
                timeout_secs: 5400,
                env: vec!["HEADLESS=1".into(), "BASE_URL=http://localhost:3000".into()],
            },
            TestDef {
                name: "smoke".into(),
                command: "just smoke".into(),
                repo: None,
                dir: None,
                timeout_secs: DEFAULT_TEST_TIMEOUT_SECS,
                env: Vec::new(),
            },
        ];
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().tests, ws.tests);
        let source = std::fs::read_to_string(ws.root.join("workspace.wcl")).unwrap();
        // Defaults stay silent.
        assert_eq!(source.matches("timeout =").count(), 1);

        // Identity rewrite keeps the definitions.
        write_identity(&ws.root, &ws.id, "Renamed").unwrap();
        assert_eq!(read(&ws.root).unwrap().tests, ws.tests);

        // Rename via upsert; renaming onto an existing name fails.
        let renamed = TestDef {
            name: "smoke-fast".into(),
            ..ws.tests[1].clone()
        };
        upsert_test(&ws.root, renamed.clone(), Some("smoke")).unwrap();
        assert_eq!(read(&ws.root).unwrap().tests[1], renamed);
        let clash = TestDef {
            name: "e2e-ui".into(),
            ..renamed
        };
        assert!(upsert_test(&ws.root, clash, Some("smoke-fast")).is_err());

        delete_test(&ws.root, "smoke-fast").unwrap();
        assert_eq!(read(&ws.root).unwrap().tests.len(), 1);
        assert!(delete_test(&ws.root, "smoke-fast").is_err());
    }

    #[test]
    fn invalid_test_blocks_are_skipped_not_fatal() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Tests").unwrap();
        let path = ws.root.join("workspace.wcl");
        let mut source = std::fs::read_to_string(&path).unwrap();
        source.push_str(
            "\ntest \"good\" { command = \"just e2e\" }\n\
             test \"good\" { command = \"duplicate\" }\n\
             test \"Bad Name\" { command = \"true\" }\n\
             test \"missing\" {}\n\
             test \"slow\" { command = \"true\" timeout = 0 }\n\
             test \"bad-env\" { command = \"true\" env = [\"-inject\"] }\n\
             test \"legacy-env\" { command = \"true\" environment { template = \"tpl\" } }\n",
        );
        std::fs::write(path, source).unwrap();
        let tests = read(&ws.root).unwrap().tests;
        // A legacy `environment {}` block (the removed ephemeral-env feature)
        // is ignored, not fatal: the test parses as a plain host test.
        assert_eq!(tests.len(), 2);
        assert_eq!(tests[0].name, "good");
        assert_eq!(tests[0].timeout_secs, DEFAULT_TEST_TIMEOUT_SECS);
        assert_eq!(tests[1].name, "legacy-env");
    }

    #[test]
    fn repo_definitions_round_trip_and_survive_identity_rewrite() {
        let temp = tempfile::tempdir().unwrap();
        let mut ws = create(temp.path(), "Repos").unwrap();
        ws.repos = vec![
            RepoDef {
                name: "aciddog".into(),
                url: "https://github.com/you/aciddog.git".into(),
                credential: Some("gh-work".into()),
            },
            RepoDef {
                name: "notes".into(),
                url: "git@github.com:you/notes.git".into(),
                credential: None,
            },
        ];
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().repos, ws.repos);

        // Identity rewrite keeps repos (and agents).
        write_identity(&ws.root, &ws.id, "Renamed").unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.name, "Renamed");
        assert_eq!(loaded.repos, ws.repos);
    }

    #[test]
    fn upsert_and_delete_repo() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Repos").unwrap();
        let def = RepoDef {
            name: "aciddog".into(),
            url: "https://example.com/a.git".into(),
            credential: None,
        };
        upsert_repo(&ws.root, def.clone()).unwrap();
        // Replace in place.
        let updated = RepoDef {
            credential: Some("gh-work".into()),
            ..def
        };
        upsert_repo(&ws.root, updated.clone()).unwrap();
        assert_eq!(read(&ws.root).unwrap().repos, vec![updated]);
        delete_repo(&ws.root, "aciddog").unwrap();
        assert!(read(&ws.root).unwrap().repos.is_empty());
        assert!(delete_repo(&ws.root, "aciddog").is_err());
    }

    #[test]
    fn invalid_repo_blocks_are_skipped_not_fatal() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Repos").unwrap();
        let content = format!(
            "workspace {{\n  version = 1\n  id = \"{}\"\n  name = \"Repos\"\n}}\n\n\
             repo \"ok\" {{\n  url = \"https://example.com/a.git\"\n}}\n\n\
             repo \"no-url\" {{\n  credential = \"x\"\n}}\n\n\
             repo \"Bad Name\" {{\n  url = \"https://example.com/b.git\"\n}}\n\n\
             repo \"ok\" {{\n  url = \"https://example.com/dup.git\"\n}}\n",
            ws.id
        );
        std::fs::write(ws.root.join("workspace.wcl"), content).unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.repos.len(), 1);
        assert_eq!(loaded.repos[0].url, "https://example.com/a.git");
    }

    #[test]
    fn invalid_agent_blocks_are_skipped_not_fatal() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Agents").unwrap();
        let content = format!(
            "workspace {{\n  version = 1\n  id = \"{}\"\n  name = \"Agents\"\n}}\n\n\
             agent \"ok\" {{\n  harness = \"claude\"\n}}\n\n\
             agent \"bad-harness\" {{\n  harness = \"nonsense\"\n}}\n\n\
             agent \"ok\" {{\n  harness = \"codex\"\n}}\n",
            ws.id
        );
        std::fs::write(ws.root.join("workspace.wcl"), content).unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.agents.len(), 1);
        assert_eq!(loaded.agents[0].harness, "claude");
    }

    #[test]
    fn api_grants_parse_both_scopes_and_drop_invalid_ones() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Meta").unwrap();
        let content = format!(
            "workspace {{\n  version = 1\n  id = \"{}\"\n  name = \"Meta\"\n}}\n\n\
             agent \"scoped\" {{\n  harness = \"claude\"\n  api {{ scope = \"workspace\" }}\n}}\n\n\
             agent \"admin\" {{\n  harness = \"claude\"\n  api {{ scope = \"global\" }}\n}}\n\n\
             agent \"typo\" {{\n  harness = \"claude\"\n  api {{ scope = \"installation\" }}\n}}\n\n\
             agent \"empty\" {{\n  harness = \"claude\"\n  api {{}}\n}}\n\n\
             agent \"none\" {{\n  harness = \"claude\"\n}}\n",
            ws.id
        );
        std::fs::write(ws.root.join("workspace.wcl"), content).unwrap();
        let loaded = read(&ws.root).unwrap();
        let grant = |name: &str| {
            loaded
                .agents
                .iter()
                .find(|a| a.name == name)
                .unwrap_or_else(|| panic!("agent {name}"))
                .api
        };
        assert_eq!(
            grant("scoped"),
            Some(ApiGrant {
                scope: ApiScope::Workspace
            })
        );
        assert_eq!(
            grant("admin"),
            Some(ApiGrant {
                scope: ApiScope::Global
            })
        );
        // Fail closed: an unparseable scope grants nothing, it does not fall
        // back to the narrower value.
        assert_eq!(grant("typo"), None);
        assert_eq!(grant("empty"), None);
        assert_eq!(grant("none"), None);

        // Both scopes survive a write→read round-trip.
        let mut ws = loaded;
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().agents, ws.agents);
        ws.agents[0].api = None;
        write(&ws).unwrap();
        let source = std::fs::read_to_string(ws.root.join("workspace.wcl")).unwrap();
        assert_eq!(source.matches("api {").count(), 1);
        assert!(source.contains("api { scope = \"global\" }"));
    }

    #[test]
    fn package_declarations_round_trip_and_survive_identity_rewrite() {
        let temp = tempfile::tempdir().unwrap();
        let mut ws = create(temp.path(), "Pkgs").unwrap();
        ws.repos = vec![RepoDef {
            name: "myrepo".into(),
            url: "https://example.com/a.git".into(),
            credential: None,
        }];
        ws.packages = vec![
            PackageDecl {
                name: "rust-dev".into(),
                repo: Some("core".into()),
                version: Some("1.2.3".into()),
                into: Some("myrepo".into()),
                worktrees: false,
                git_exclude: false,
            },
            PackageDecl {
                name: "base-skills".into(),
                repo: None,
                version: None,
                into: None,
                worktrees: true,
                git_exclude: true,
            },
        ];
        write(&ws).unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.packages, ws.packages);
        assert_eq!(loaded.packages[0].spec(), "core/rust-dev@1.2.3");
        assert_eq!(loaded.packages[1].spec(), "base-skills");

        write_identity(&ws.root, &ws.id, "Renamed").unwrap();
        assert_eq!(read(&ws.root).unwrap().packages, ws.packages);
    }

    #[test]
    fn upsert_and_delete_package_validate_into() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Pkgs").unwrap();
        let decl = PackageDecl {
            name: "rust-dev".into(),
            repo: None,
            version: None,
            into: None,
            worktrees: true,
            git_exclude: true,
        };
        upsert_package(&ws.root, decl.clone()).unwrap();
        // into must reference a declared repo.
        let bad = PackageDecl {
            into: Some("nope".into()),
            ..decl.clone()
        };
        assert!(upsert_package(&ws.root, bad).is_err());
        // Replace in place.
        let updated = PackageDecl {
            version: Some("2.0.0".into()),
            ..decl
        };
        upsert_package(&ws.root, updated.clone()).unwrap();
        assert_eq!(read(&ws.root).unwrap().packages, vec![updated]);
        delete_package(&ws.root, "rust-dev").unwrap();
        assert!(read(&ws.root).unwrap().packages.is_empty());
        assert!(delete_package(&ws.root, "rust-dev").is_err());
    }

    #[test]
    fn invalid_package_blocks_are_skipped_not_fatal() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Pkgs").unwrap();
        let content = format!(
            "workspace {{\n  version = 1\n  id = \"{}\"\n  name = \"Pkgs\"\n}}\n\n\
             package \"ok\" {{\n  repo = \"core\"\n}}\n\n\
             package \"Bad Name\" {{}}\n\n\
             package \"bad-version\" {{\n  version = \"-x\"\n}}\n\n\
             package \"ok\" {{}}\n",
            ws.id
        );
        std::fs::write(ws.root.join("workspace.wcl"), content).unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.packages.len(), 1);
        assert_eq!(loaded.packages[0].repo.as_deref(), Some("core"));
        // Defaults hold for unspecified booleans.
        assert!(loaded.packages[0].worktrees);
        assert!(loaded.packages[0].git_exclude);
    }

    #[test]
    fn webhook_definitions_round_trip_and_survive_identity_rewrite() {
        let temp = tempfile::tempdir().unwrap();
        let mut ws = create(temp.path(), "Hooks").unwrap();
        ws.webhooks = vec![
            WebhookDef {
                name: "gh-actions".into(),
                to: "ci-fixer".into(),
                secret_file: "~/.config/aciddog-web/webhooks/gh-actions.secret".into(),
                event: Some("workflow_run".into()),
                filters: vec![
                    "action=completed".into(),
                    "workflow_run.conclusion=failure".into(),
                ],
                enabled: false,
            },
            WebhookDef {
                name: "generic".into(),
                to: "user".into(),
                secret_file: "/etc/hook.secret".into(),
                event: None,
                filters: Vec::new(),
                enabled: true,
            },
        ];
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().webhooks, ws.webhooks);

        write_identity(&ws.root, &ws.id, "Renamed").unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.name, "Renamed");
        assert_eq!(loaded.webhooks, ws.webhooks);
    }

    #[test]
    fn invalid_webhook_blocks_are_skipped_not_fatal() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Hooks").unwrap();
        let content = format!(
            "workspace {{\n  version = 1\n  id = \"{}\"\n  name = \"Hooks\"\n}}\n\n\
             webhook \"ok\" {{\n  to = \"user\"\n  secret_file = \"/etc/hook.secret\"\n}}\n\n\
             webhook \"no-to\" {{\n  secret_file = \"/etc/hook.secret\"\n}}\n\n\
             webhook \"no-secret\" {{\n  to = \"user\"\n}}\n\n\
             webhook \"Bad Name\" {{\n  to = \"user\"\n  secret_file = \"/s\"\n}}\n\n\
             webhook \"bad-to\" {{\n  to = \"Not A Slug\"\n  secret_file = \"/s\"\n}}\n\n\
             webhook \"bad-filter\" {{\n  to = \"user\"\n  secret_file = \"/s\"\n  filters = [\"no-equals\"]\n}}\n\n\
             webhook \"ok\" {{\n  to = \"user\"\n  secret_file = \"/dup\"\n}}\n",
            ws.id
        );
        std::fs::write(ws.root.join("workspace.wcl"), content).unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.webhooks.len(), 1);
        assert_eq!(loaded.webhooks[0].secret_file, "/etc/hook.secret");
        assert!(loaded.webhooks[0].enabled);
    }

    #[test]
    fn cron_definitions_round_trip_rename_and_delete() {
        let temp = tempfile::tempdir().unwrap();
        let mut ws = create(temp.path(), "Crons").unwrap();
        ws.crons = vec![
            CronDef {
                name: "morning-report".into(),
                schedule: Some("0 9 * * 1-5".into()),
                every: None,
                script: Some("gen-report".into()),
                mail: None,
                ticket: None,
                enabled: false,
            },
            CronDef {
                name: "interval-ping".into(),
                schedule: None,
                every: Some("15m".into()),
                script: None,
                mail: Some(CronMail {
                    to: "user".into(),
                    body: "Check the dashboards.\nLine \"two\".".into(),
                }),
                ticket: None,
                enabled: true,
            },
            CronDef {
                name: "weekly-triage".into(),
                schedule: Some("0 9 * * 1".into()),
                every: None,
                script: None,
                mail: None,
                ticket: Some(CronTicket {
                    title: "Weekly triage".into(),
                    description: "Sweep the backlog.".into(),
                    column: Some("c-123".into()),
                    board: Some("b-456".into()),
                }),
                enabled: true,
            },
        ];
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().crons, ws.crons);

        write_identity(&ws.root, &ws.id, "Renamed").unwrap();
        assert_eq!(read(&ws.root).unwrap().crons, ws.crons);

        // Rename via upsert; a clash with an existing name errors.
        let mut renamed = ws.crons[1].clone();
        renamed.name = "interval-pong".into();
        upsert_cron(&ws.root, renamed.clone(), Some("interval-ping")).unwrap();
        let loaded = read(&ws.root).unwrap();
        assert!(loaded.crons.contains(&renamed));
        assert!(!loaded.crons.iter().any(|c| c.name == "interval-ping"));
        let mut clash = renamed.clone();
        clash.name = "weekly-triage".into();
        assert!(upsert_cron(&ws.root, clash, Some("interval-pong")).is_err());
        assert!(upsert_cron(&ws.root, renamed, Some("nope")).is_err());

        delete_cron(&ws.root, "interval-pong").unwrap();
        assert!(!read(&ws.root)
            .unwrap()
            .crons
            .iter()
            .any(|c| c.name == "interval-pong"));
        assert!(delete_cron(&ws.root, "interval-pong").is_err());
    }

    #[test]
    fn invalid_cron_blocks_are_skipped_not_fatal() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Crons").unwrap();
        let content = format!(
            "workspace {{\n  version = 1\n  id = \"{}\"\n  name = \"Crons\"\n}}\n\n\
             cron \"ok\" {{\n  every = \"15m\"\n  script = \"lint\"\n}}\n\n\
             cron \"both-triggers\" {{\n  schedule = \"* * * * *\"\n  every = \"15m\"\n  script = \"lint\"\n}}\n\n\
             cron \"no-trigger\" {{\n  script = \"lint\"\n}}\n\n\
             cron \"bad-schedule\" {{\n  schedule = \"61 * * * *\"\n  script = \"lint\"\n}}\n\n\
             cron \"bad-every\" {{\n  every = \"15x\"\n  script = \"lint\"\n}}\n\n\
             cron \"no-action\" {{\n  every = \"15m\"\n}}\n\n\
             cron \"two-actions\" {{\n  every = \"15m\"\n  script = \"lint\"\n  mail {{\n    to = \"user\"\n    body = \"x\"\n  }}\n}}\n\n\
             cron \"bad-mail-to\" {{\n  every = \"15m\"\n  mail {{\n    to = \"Not A Slug\"\n    body = \"x\"\n  }}\n}}\n\n\
             cron \"empty-mail-body\" {{\n  every = \"15m\"\n  mail {{\n    to = \"user\"\n  }}\n}}\n\n\
             cron \"empty-ticket-title\" {{\n  every = \"15m\"\n  ticket {{\n    description = \"x\"\n  }}\n}}\n\n\
             cron \"Bad Name\" {{\n  every = \"15m\"\n  script = \"lint\"\n}}\n\n\
             cron \"ok\" {{\n  every = \"30m\"\n  script = \"dup\"\n}}\n",
            ws.id
        );
        std::fs::write(ws.root.join("workspace.wcl"), content).unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.crons.len(), 1);
        assert_eq!(loaded.crons[0].name, "ok");
        assert_eq!(loaded.crons[0].script.as_deref(), Some("lint"));
        assert!(loaded.crons[0].enabled);
    }

    // ── The block-kind seam (issue #16) ──────────────────────────────────
    //
    // These test `blockkind` against the hand-written `script` path rather
    // than against expectations written out by hand. That is the whole point
    // of the expand phase: the trait is only trustworthy while it is
    // indistinguishable from the code it will eventually replace, and an
    // assertion on a literal I typed here would agree with a mistake in the
    // trait just as happily as with a correct one.

    /// Every block shape the hand-written `read_scripts` distinguishes, valid
    /// and invalid, so the two readers have to agree about the rejections and
    /// not just the happy path.
    const SCRIPT_FIXTURE: &str =
        "\nscript \"full\" { command = \"cargo clippy\" timeout = 90 mailbox = true }\n\
         script \"defaults\" { command = \"true\" }\n\
         script \"defaults\" { command = \"duplicate\" }\n\
         script \"Bad Name\" { command = \"true\" }\n\
         script \"no-command\" {}\n\
         script \"empty-command\" { command = \"   \" }\n\
         script \"zero-timeout\" { command = \"true\" timeout = 0 }\n\
         script \"huge-timeout\" { command = \"true\" timeout = 86401 }\n\
         script \"typed-wrong\" { command = \"true\" timeout = \"fast\" }\n\
         script \"quiet\" { command = \"true\" mailbox = \"yes\" }\n";

    #[test]
    fn script_blocks_read_and_write_identically_through_the_trait() {
        use blockkind::{read_blocks, write_blocks};

        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Scripts").unwrap();
        let path = ws.root.join("workspace.wcl");
        let mut source = std::fs::read_to_string(&path).unwrap();
        source.push_str(SCRIPT_FIXTURE);
        std::fs::write(&path, source).unwrap();

        // Read leg: same definitions, in the same order, from the same file —
        // including which blocks were dropped and which defaults were filled.
        let doc = Document::from_file(&path).unwrap();
        let hand_written = read_scripts(&doc, &path);
        let via_trait: Vec<ScriptDef> = read_blocks(&doc, &path);
        assert_eq!(via_trait, hand_written);
        // Guard against the assertion passing vacuously if the fixture ever
        // stops parsing at all.
        assert_eq!(via_trait.len(), 3);
        assert_eq!(via_trait[1].timeout_secs, DEFAULT_SCRIPT_TIMEOUT_SECS);
        // A non-boolean `mailbox` is per-field leniency, not a rejection.
        assert_eq!(via_trait[2].name, "quiet");
        assert!(!via_trait[2].mailbox);

        // Write leg: byte-identical to the stanzas `write` emits. The
        // workspace block is `write`'s alone, so strip exactly it and the
        // remainder must be what the trait renders — not merely something
        // that parses back the same, which would let a formatting drift
        // through and churn every operator's file on its next save.
        let mut ws = read(&ws.root).unwrap();
        ws.scripts = via_trait.clone();
        write(&ws).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        let header = format!(
            "workspace {{\n  version = 1\n  id = \"{}\"\n  name = {}\n}}\n",
            ws.id,
            quote(&ws.name)
        );
        let hand_written_stanzas = written
            .strip_prefix(&header)
            .expect("write() starts with the workspace block");
        let mut rendered = String::new();
        write_blocks(&via_trait, &mut rendered);
        assert_eq!(rendered, hand_written_stanzas);

        // And the round trip closes: what the trait wrote, the trait reads
        // back unchanged.
        let doc = Document::from_file(&path).unwrap();
        assert_eq!(read_blocks::<ScriptDef>(&doc, &path), via_trait);
    }

    #[test]
    fn optional_fields_pair_their_read_default_with_their_write_omission() {
        use blockkind::{write_blocks, BoolField};

        // The pairing this exists for is `package`'s, which has not migrated
        // yet — so witness the helper on exactly that declaration. A
        // default-true flag is omitted when true and emitted when false, and
        // an absent field reads back as true, from one const.
        let worktrees = BoolField::new("worktrees", true);
        let mut out = String::new();
        worktrees.write(true, &mut out);
        assert!(out.is_empty());
        worktrees.write(false, &mut out);
        assert_eq!(out, "  worktrees = false\n");

        // Same property end to end for the kind that has migrated: a
        // definition holding only defaults renders no optional line at all,
        // and reading that back reconstructs the defaults.
        let temp = tempfile::tempdir().unwrap();
        let mut ws = create(temp.path(), "Scripts").unwrap();
        let bare = ScriptDef {
            name: "bare".into(),
            command: "true".into(),
            timeout_secs: DEFAULT_SCRIPT_TIMEOUT_SECS,
            mailbox: false,
        };
        let mut rendered = String::new();
        write_blocks(std::slice::from_ref(&bare), &mut rendered);
        assert_eq!(rendered, "\nscript \"bare\" {\n  command = \"true\"\n}\n");
        ws.scripts = vec![bare.clone()];
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().scripts, vec![bare]);
    }

    // ── The first migration batch (issue #30) ───────────────────────────
    //
    // agent, test and cron now go through the seam for real: `read`, `write`,
    // `upsert_*` and `delete_*` all dispatch through `BlockKind`. Each kind
    // gets the same three-legged proof the `script` expand used, against the
    // hand-written path it replaced — which is exactly why `read_agents` /
    // `write_agents` and their siblings are still in this file. The
    // difference from `script` is that these tests are the *only* remaining
    // caller of those functions, so the two forms cannot drift apart
    // unnoticed between here and #36.
    //
    // Byte-for-byte on the write leg, not "parses back the same": a
    // formatting drift round-trips perfectly well and would still rewrite
    // every operator's workspace.wcl on its next unrelated save.

    /// Every `agent` shape `read_agents` distinguishes. The three capability
    /// child blocks each appear valid *and* invalid, because their rule is
    /// the one no field declaration carries: a bad grant drops the grant, not
    /// the definition, and a reader that failed the block instead would still
    /// pass a happy-path round-trip test.
    const AGENT_FIXTURE: &str = r#"
agent "full" {
  harness = "claude"
  model = "claude-sonnet-5"
  subscription = "work-account"
  prompt = "You are testbot.\nReply \"briefly\" — with ${care}."
  system_prompt_mode = "replace"
  system_prompt = "You are the senior reviewer.\nBe exact."
  disabled_tools = ["WebSearch", "", "Bash", "WebSearch"]
  pinned = true
  task_worktree = false
  mailbox = false
  leader = true
  remote "build-host" {
    elevation = true
    blocked_commands = ["rm\\s+-rf"]
  }
  remote "quiet-host" {}
  remote "Bad Machine" {}
  vault "global/shared" { access = "read" }
  vault "workspace/notes" { access = "write" }
  vault "global/sideways" { access = "sideways" }
  vault "bogus-selector" { access = "read" }
  vault "workspace/no-access" {}
  api { scope = "workspace" }
}
agent "defaults" { harness = "codex" }
agent "defaults" { harness = "claude" }
agent "Bad Name" { harness = "claude" }
agent "no-harness" {}
agent "empty-harness" { harness = "" }
agent "unknown-harness" { harness = "nonsense" }
agent "bad-mode" { harness = "claude" system_prompt = "x" system_prompt_mode = "sideways" }
agent "mode-without-body" { harness = "claude" system_prompt_mode = "sideways" }
agent "lenient" { harness = "claude" pinned = "yes" model = "" api {} }
"#;

    #[test]
    fn agent_blocks_read_and_write_identically_through_the_trait() {
        use blockkind::{read_blocks, write_blocks};

        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Agents").unwrap();
        let path = ws.root.join("workspace.wcl");
        let mut source = std::fs::read_to_string(&path).unwrap();
        source.push_str(AGENT_FIXTURE);
        std::fs::write(&path, source).unwrap();

        let doc = Document::from_file(&path).unwrap();
        let hand_written = read_agents(&doc, &path);
        let via_trait: Vec<AgentDef> = read_blocks(&doc, &path);
        assert_eq!(via_trait, hand_written);
        // Non-vacuous: the fixture rejects nine blocks and keeps four.
        assert_eq!(
            via_trait
                .iter()
                .map(|a| a.name.as_str())
                .collect::<Vec<_>>(),
            ["full", "defaults", "mode-without-body", "lenient"]
        );
        // The grant lists survive with exactly the bad entries dropped.
        assert_eq!(via_trait[0].vaults.len(), 2);
        assert_eq!(via_trait[0].remotes.len(), 2);
        assert_eq!(via_trait[0].disabled_tools, ["WebSearch", "Bash"]);
        assert!(via_trait[0].api.is_some());
        // A mode with no body to modify is dropped, not rejected.
        assert_eq!(via_trait[2].system_prompt_mode, None);
        // Per-field leniency, not a rejection.
        assert!(!via_trait[3].pinned);
        assert_eq!(via_trait[3].model, None);
        assert_eq!(via_trait[3].api, None);
        // Defaults fill in from silence.
        assert!(via_trait[1].task_worktree && via_trait[1].mailbox);

        let mut rendered = String::new();
        write_blocks(&via_trait, &mut rendered);
        let mut hand_rendered = String::new();
        write_agents(&via_trait, &mut hand_rendered);
        assert_eq!(rendered, hand_rendered);
        // Nesting is what the hand-written writer indents by hand, so pin the
        // shapes the helper is responsible for.
        assert!(rendered.contains("  remote \"build-host\" {\n    elevation = true\n"));
        assert!(rendered.contains("  remote \"quiet-host\" {\n  }\n"));
        assert!(rendered.contains("  vault \"global/shared\" { access = \"read\" }\n"));
        assert!(rendered.contains("  api { scope = \"workspace\" }\n"));

        // And the round trip closes through the real `write`, which now
        // dispatches through the trait.
        let mut ws = read(&ws.root).unwrap();
        ws.agents = via_trait.clone();
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().agents, via_trait);
    }

    /// Every `test` shape `read_tests` distinguishes.
    const TEST_FIXTURE: &str = r#"
test "full" {
  command = "just e2e"
  repo = "myapp"
  dir = "web"
  timeout = 5400
  env = ["HEADLESS=1", "BASE_URL=http://localhost:3000"]
}
test "defaults" { command = "true" }
test "defaults" { command = "duplicate" }
test "Bad Name" { command = "true" }
test "no-command" {}
test "empty-command" { command = "   " }
test "zero-timeout" { command = "true" timeout = 0 }
test "huge-timeout" { command = "true" timeout = 86401 }
test "typed-wrong" { command = "true" timeout = "fast" }
test "bad-repo" { command = "true" repo = "Not A Slug" }
test "empty-strings" { command = "true" repo = "" dir = "" }
test "bad-env" { command = "true" env = ["-inject"] }
test "typed-env" { command = "true" env = "HEADLESS=1" }
test "legacy-env" { command = "true" environment { template = "tpl" } }
"#;

    #[test]
    fn test_blocks_read_and_write_identically_through_the_trait() {
        use blockkind::{read_blocks, write_blocks};

        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Tests").unwrap();
        let path = ws.root.join("workspace.wcl");
        let mut source = std::fs::read_to_string(&path).unwrap();
        source.push_str(TEST_FIXTURE);
        std::fs::write(&path, source).unwrap();

        let doc = Document::from_file(&path).unwrap();
        let hand_written = read_tests(&doc, &path);
        let via_trait: Vec<TestDef> = read_blocks(&doc, &path);
        assert_eq!(via_trait, hand_written);
        assert_eq!(
            via_trait
                .iter()
                .map(|t| t.name.as_str())
                .collect::<Vec<_>>(),
            [
                "full",
                "defaults",
                "empty-strings",
                "typed-env",
                "legacy-env"
            ]
        );
        assert_eq!(via_trait[1].timeout_secs, DEFAULT_TEST_TIMEOUT_SECS);
        // An empty optional string is the same state as an absent one.
        assert_eq!(via_trait[2].repo, None);
        assert_eq!(via_trait[2].dir, None);
        // A field that is not a list reads as no entries, not a rejection.
        assert!(via_trait[3].env.is_empty());

        let mut rendered = String::new();
        write_blocks(&via_trait, &mut rendered);
        let mut hand_rendered = String::new();
        write_tests(&via_trait, &mut hand_rendered);
        assert_eq!(rendered, hand_rendered);

        let mut ws = read(&ws.root).unwrap();
        ws.tests = via_trait.clone();
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().tests, via_trait);
    }

    /// Every `cron` shape `read_crons` distinguishes, including the two
    /// whole-block invariants (exactly one trigger, exactly one action) and
    /// the blank trigger that is why they are declared `Absent::Blank`.
    const CRON_FIXTURE: &str = r#"
cron "scripted" { schedule = "0 9 * * 1-5" script = "gen-report" enabled = false }
cron "mailer" {
  every = "15m"
  mail {
    to = "user"
    body = "Check the dashboards.\nLine \"two\"."
  }
}
cron "ticketer" {
  schedule = "0 9 * * 1"
  ticket {
    title = "Weekly triage"
    description = "Sweep the backlog."
    column = "c-123"
    board = "b-456"
  }
}
cron "bare-ticket" { every = "1h" ticket { title = "Just a title" } }
cron "blank-trigger" { schedule = "   " every = "15m" script = "lint" }
cron "lenient" { every = "5m" script = "lint" enabled = "no" }
cron "scripted" { every = "30m" script = "dup" }
cron "Bad Name" { every = "15m" script = "lint" }
cron "both-triggers" { schedule = "* * * * *" every = "15m" script = "lint" }
cron "no-trigger" { script = "lint" }
cron "bad-schedule" { schedule = "61 * * * *" script = "lint" }
cron "bad-every" { every = "15x" script = "lint" }
cron "no-action" { every = "15m" }
cron "two-actions" { every = "15m" script = "lint" mail { to = "user" body = "x" } }
cron "bad-script" { every = "15m" script = "Not A Slug" }
cron "no-mail-to" { every = "15m" mail { body = "x" } }
cron "bad-mail-to" { every = "15m" mail { to = "Not A Slug" body = "x" } }
cron "empty-mail-body" { every = "15m" mail { to = "user" } }
cron "empty-ticket-title" { every = "15m" ticket { description = "x" } }
"#;

    #[test]
    fn cron_blocks_read_and_write_identically_through_the_trait() {
        use blockkind::{read_blocks, write_blocks};

        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Crons").unwrap();
        let path = ws.root.join("workspace.wcl");
        let mut source = std::fs::read_to_string(&path).unwrap();
        source.push_str(CRON_FIXTURE);
        std::fs::write(&path, source).unwrap();

        let doc = Document::from_file(&path).unwrap();
        let hand_written = read_crons(&doc, &path);
        let via_trait: Vec<CronDef> = read_blocks(&doc, &path);
        assert_eq!(via_trait, hand_written);
        assert_eq!(
            via_trait
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            [
                "scripted",
                "mailer",
                "ticketer",
                "bare-ticket",
                "blank-trigger",
                "lenient"
            ]
        );
        // A whitespace-only trigger is "not said": the block runs on its
        // `every` rather than being rejected for declaring two triggers.
        assert_eq!(via_trait[4].schedule, None);
        assert_eq!(via_trait[4].every.as_deref(), Some("15m"));
        // Defaults hold, including the lenient non-boolean `enabled`.
        assert!(via_trait[5].enabled);
        assert!(!via_trait[0].enabled);
        assert_eq!(via_trait[3].ticket.as_ref().unwrap().description, "");

        let mut rendered = String::new();
        write_blocks(&via_trait, &mut rendered);
        let mut hand_rendered = String::new();
        write_crons(&via_trait, &mut hand_rendered);
        assert_eq!(rendered, hand_rendered);
        assert!(rendered.contains("  mail {\n    to = \"user\"\n    body = "));
        // An empty description is omitted, and the child block still closes.
        assert!(rendered.contains("  ticket {\n    title = \"Just a title\"\n  }\n"));

        let mut ws = read(&ws.root).unwrap();
        ws.crons = via_trait.clone();
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().crons, via_trait);
    }

    // ── The second migration batch (issue #31) ──────────────────────────
    //
    // repo and package, the two kinds whose upserts never grew rename
    // support. Same three-legged proof as #30: the rejections as well as the
    // accepted values, the emitted bytes, and a real write→read round trip.
    //
    // The default-true pairing (`worktrees`/`git_exclude`) is the one #16
    // named, and it is why the write leg is compared byte for byte against
    // `write_packages` rather than merely round-tripped: a round-trip test
    // that constructs the value it expects passes even with *both* halves of
    // the pairing deleted.

    /// Every `repo` shape `read_repos` distinguishes. `blank-url` is the
    /// discriminating one: a whitespace-only url is **accepted**, which is
    /// why `url` is declared as an `OptTextField` and not a `TextField`.
    const REPO_FIXTURE: &str = r#"
repo "full" { url = "https://example.com/a.git" credential = "gh-work" }
repo "bare" { url = "git@github.com:you/notes.git" }
repo "bare" { url = "https://example.com/dup.git" }
repo "Bad Name" { url = "https://example.com/b.git" }
repo "no-url" { credential = "x" }
repo "empty-url" { url = "" }
repo "blank-url" { url = "   " }
repo "empty-credential" { url = "https://example.com/c.git" credential = "" }
repo "typed-url" { url = 42 }
"#;

    #[test]
    fn repo_blocks_read_and_write_identically_through_the_trait() {
        use blockkind::{read_blocks, write_blocks};

        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Repos").unwrap();
        let path = ws.root.join("workspace.wcl");
        let mut source = std::fs::read_to_string(&path).unwrap();
        source.push_str(REPO_FIXTURE);
        std::fs::write(&path, source).unwrap();

        let doc = Document::from_file(&path).unwrap();
        let hand_written = read_repos(&doc, &path);
        let via_trait: Vec<RepoDef> = read_blocks(&doc, &path);
        assert_eq!(via_trait, hand_written);
        // Non-vacuous: five blocks rejected, four kept.
        assert_eq!(
            via_trait
                .iter()
                .map(|repo| repo.name.as_str())
                .collect::<Vec<_>>(),
            ["full", "bare", "blank-url", "empty-credential"]
        );
        // An empty optional string is the same state as an absent one; a
        // whitespace-only *required* one is not, and is kept verbatim.
        assert_eq!(via_trait[3].credential, None);
        assert_eq!(via_trait[1].credential, None);
        assert_eq!(via_trait[2].url, "   ");

        let mut rendered = String::new();
        write_blocks(&via_trait, &mut rendered);
        let mut hand_rendered = String::new();
        write_repos(&via_trait, &mut hand_rendered);
        assert_eq!(rendered, hand_rendered);

        let mut ws = read(&ws.root).unwrap();
        ws.repos = via_trait.clone();
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().repos, via_trait);
    }

    /// Every `package` shape `read_packages` distinguishes, including the
    /// three the default-true flags turn on: a non-boolean value (lenient —
    /// falls back to the default), an explicit `true` (must be re-emitted as
    /// *silence*), and silence itself (must read back as `true`).
    const PACKAGE_FIXTURE: &str = r#"
package "full" { repo = "core" version = "1.2.3" into = "myrepo" worktrees = false git_exclude = false }
package "defaults" {}
package "defaults" { version = "9.9.9" }
package "Bad Name" {}
package "bad-repo" { repo = "Not A Slug" }
package "bad-into" { into = "Not A Slug" }
package "bad-version" { version = "-x" }
package "path-version" { version = "1.2/3" }
package "empty-strings" { repo = "" version = "" into = "" }
package "lenient-flags" { worktrees = "no" git_exclude = 1 }
package "explicit-true" { worktrees = true git_exclude = true }
package "dangling-into" { into = "no-such-repo" }
"#;

    #[test]
    fn package_blocks_read_and_write_identically_through_the_trait() {
        use blockkind::{read_blocks, write_blocks};

        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Pkgs").unwrap();
        let path = ws.root.join("workspace.wcl");
        let mut source = std::fs::read_to_string(&path).unwrap();
        source.push_str(PACKAGE_FIXTURE);
        std::fs::write(&path, source).unwrap();

        let doc = Document::from_file(&path).unwrap();
        let hand_written = read_packages(&doc, &path);
        let via_trait: Vec<PackageDecl> = read_blocks(&doc, &path);
        assert_eq!(via_trait, hand_written);
        // Non-vacuous: six blocks rejected, six kept.
        assert_eq!(
            via_trait
                .iter()
                .map(|pkg| pkg.name.as_str())
                .collect::<Vec<_>>(),
            [
                "full",
                "defaults",
                "empty-strings",
                "lenient-flags",
                "explicit-true",
                "dangling-into"
            ]
        );
        // The pairing, on read: absent, non-boolean and explicit-true all
        // arrive as `true`; only a literal `false` is false.
        assert!(!via_trait[0].worktrees && !via_trait[0].git_exclude);
        assert!(via_trait[1].worktrees && via_trait[1].git_exclude);
        assert!(via_trait[3].worktrees && via_trait[3].git_exclude);
        assert!(via_trait[4].worktrees && via_trait[4].git_exclude);
        assert_eq!(via_trait[2].repo, None);
        assert_eq!(via_trait[2].version, None);
        assert_eq!(via_trait[2].into, None);
        // `into` is shape-checked on read and existence-checked only on the
        // write path, so a declaration naming a repo that is not there still
        // loads — the workspace must stay readable when a repo is removed.
        assert_eq!(via_trait[5].into.as_deref(), Some("no-such-repo"));
        assert_eq!(via_trait[0].spec(), "core/full@1.2.3");

        let mut rendered = String::new();
        write_blocks(&via_trait, &mut rendered);
        let mut hand_rendered = String::new();
        write_packages(&via_trait, &mut hand_rendered);
        assert_eq!(rendered, hand_rendered);
        // The pairing, on write: only the `false` block says anything at all.
        assert_eq!(rendered.matches("worktrees =").count(), 1);
        assert_eq!(rendered.matches("git_exclude =").count(), 1);
        assert!(rendered.contains("  worktrees = false\n  git_exclude = false\n"));

        let mut ws = read(&ws.root).unwrap();
        ws.packages = via_trait.clone();
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().packages, via_trait);
    }

    #[test]
    fn repo_and_package_stanzas_keep_their_place_in_the_file() {
        use blockkind::read_blocks;

        // Both kinds are written before every other kind, and repos before
        // packages. `write` regenerates the whole file on every save, so a
        // reordering would rewrite every operator's workspace.wcl while
        // round-tripping perfectly — which is why this is asserted on bytes.
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Both").unwrap();
        let path = ws.root.join("workspace.wcl");
        let mut source = std::fs::read_to_string(&path).unwrap();
        source.push_str(REPO_FIXTURE);
        source.push_str(PACKAGE_FIXTURE);
        std::fs::write(&path, source).unwrap();

        let doc = Document::from_file(&path).unwrap();
        let repos: Vec<RepoDef> = read_blocks(&doc, &path);
        let packages: Vec<PackageDecl> = read_blocks(&doc, &path);
        let mut ws = read(&ws.root).unwrap();
        assert_eq!(ws.repos, repos);
        assert_eq!(ws.packages, packages);
        write(&ws).unwrap();

        let mut expected = format!(
            "workspace {{\n  version = 1\n  id = \"{}\"\n  name = {}\n}}\n",
            ws.id,
            quote(&ws.name)
        );
        write_repos(&repos, &mut expected);
        write_packages(&packages, &mut expected);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);

        // And the identity rewrite — the one save that touches no definition
        // — leaves both lists exactly as they were.
        write_identity(&ws.root, &ws.id, "Renamed").unwrap();
        ws = read(&ws.root).unwrap();
        assert_eq!(ws.repos, repos);
        assert_eq!(ws.packages, packages);
    }

    #[test]
    fn repo_and_package_upserts_gained_rename_at_the_seam() {
        use blockkind::upsert_block;

        // The drift #31 closes. Before it, both kinds were `KeyedOnly`: a
        // `prev_name` was either refused outright or — had the generic op
        // ignored `RENAME` — would have appended a second entry, leaving the
        // old declaration live. Now they behave like every other kind.
        let mut repos = vec![
            RepoDef {
                name: "aciddog".into(),
                url: "https://example.com/a.git".into(),
                credential: Some("gh-work".into()),
            },
            RepoDef {
                name: "notes".into(),
                url: "https://example.com/n.git".into(),
                credential: None,
            },
        ];
        let renamed = RepoDef {
            name: "aciddog-web".into(),
            ..repos[0].clone()
        };
        upsert_block(&mut repos, renamed.clone(), Some("aciddog")).unwrap();
        assert_eq!(repos.len(), 2);
        assert_eq!(repos[0], renamed);
        // The credential rides along, because it is a field of the block
        // rather than an entry keyed on the repo's name.
        assert_eq!(repos[0].credential.as_deref(), Some("gh-work"));
        // A clash refuses, and so does a `prev_name` naming nothing — both
        // of which the keyed-only upsert could not even express.
        let clash = RepoDef {
            name: "notes".into(),
            ..renamed.clone()
        };
        assert!(upsert_block(&mut repos, clash.clone(), Some("aciddog-web")).is_err());
        assert!(upsert_block(&mut repos, clash, Some("vanished")).is_err());
        assert_eq!(repos.len(), 2);

        let mut packages = vec![PackageDecl {
            name: "rust-dev".into(),
            repo: Some("core".into()),
            version: Some("1.2.3".into()),
            into: None,
            worktrees: false,
            git_exclude: true,
        }];
        let renamed = PackageDecl {
            name: "python-dev".into(),
            ..packages[0].clone()
        };
        upsert_block(&mut packages, renamed.clone(), Some("rust-dev")).unwrap();
        assert_eq!(packages, vec![renamed.clone()]);
        // A plain create still appends, and the flags are untouched by the
        // rename path.
        let other = PackageDecl {
            name: "base-skills".into(),
            ..renamed.clone()
        };
        upsert_block(&mut packages, other, None).unwrap();
        assert_eq!(packages.len(), 2);
        assert!(!packages[0].worktrees && packages[0].git_exclude);
        let clash = PackageDecl {
            name: "base-skills".into(),
            ..renamed
        };
        assert!(upsert_block(&mut packages, clash.clone(), Some("python-dev")).is_err());
        assert!(upsert_block(&mut packages, clash, Some("vanished")).is_err());
        assert_eq!(packages.len(), 2);
    }

    #[test]
    fn rename_package_keeps_the_cross_kind_into_check() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Pkgs").unwrap();
        upsert_repo(
            &ws.root,
            RepoDef {
                name: "myrepo".into(),
                url: "https://example.com/a.git".into(),
                credential: None,
            },
        )
        .unwrap();
        let decl = PackageDecl {
            name: "rust-dev".into(),
            repo: None,
            version: None,
            into: Some("myrepo".into()),
            worktrees: false,
            git_exclude: true,
        };
        upsert_package(&ws.root, decl.clone()).unwrap();

        // The rename path runs the same validation as the upsert path — a
        // wrapper that forgot it would let a rename smuggle in an `into` the
        // plain upsert refuses.
        let dangling = PackageDecl {
            name: "python-dev".into(),
            into: Some("no-such-repo".into()),
            ..decl.clone()
        };
        assert!(rename_package(&ws.root, "rust-dev", dangling).is_err());
        assert_eq!(read(&ws.root).unwrap().packages, vec![decl.clone()]);

        let renamed = PackageDecl {
            name: "python-dev".into(),
            ..decl
        };
        rename_package(&ws.root, "rust-dev", renamed.clone()).unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.packages, vec![renamed.clone()]);
        // Through the file, not just the list: the default-true flag the
        // declaration set to false is still false after a rename round trip.
        assert!(!loaded.packages[0].worktrees);
        // Renaming something that is gone refuses rather than creating it.
        assert!(rename_package(&ws.root, "rust-dev", renamed).is_err());
        assert_eq!(read(&ws.root).unwrap().packages.len(), 1);
    }

    /* --- #32: vault and webhook -------------------------------------------
     *
     * The last migration batch, and the same three-legged proof #30 and #31
     * used: the rejections as well as the accepted values, the emitted bytes
     * against the *extracted* hand-written writer (neither of these two ever
     * had one — both stanzas lived inline in `write`, and a literal typed into
     * a test would have agreed with a formatting drift just as happily), and a
     * real write→read round trip.
     */

    /// Every `webhook` shape `read_webhooks` distinguishes. The discriminating
    /// pair is `blank-to` versus `blank-secret`: both are whitespace-only,
    /// both are skipped, and only `secret_file` treats blank as *unsaid* —
    /// which is why the two fields carry different `Absent` rules.
    const WEBHOOK_FIXTURE: &str = r#"
webhook "full" { to = "ci-fixer" secret_file = "/s" event = "workflow_run" filters = ["action=completed", "run.conclusion=failure"] enabled = false }
webhook "minimal" { to = "user" secret_file = "/etc/hook.secret" }
webhook "minimal" { to = "user" secret_file = "/dup" }
webhook "Bad Name" { to = "user" secret_file = "/s" }
webhook "no-to" { secret_file = "/s" }
webhook "empty-to" { to = "" secret_file = "/s" }
webhook "blank-to" { to = "   " secret_file = "/s" }
webhook "bad-to" { to = "Not A Slug" secret_file = "/s" }
webhook "typed-to" { to = 42 secret_file = "/s" }
webhook "no-secret" { to = "user" }
webhook "empty-secret" { to = "user" secret_file = "" }
webhook "blank-secret" { to = "user" secret_file = "   " }
webhook "bad-filter" { to = "user" secret_file = "/s" filters = ["no-equals"] }
webhook "empty-segment-filter" { to = "user" secret_file = "/s" filters = ["a..b=1"] }
webhook "empty-value-filter" { to = "user" secret_file = "/s" filters = ["a.b="] }
webhook "empty-filters" { to = "user" secret_file = "/s" filters = [] }
webhook "typed-filters" { to = "user" secret_file = "/s" filters = "not-a-list" }
webhook "empty-event" { to = "user" secret_file = "/s" event = "" }
webhook "lenient-enabled" { to = "user" secret_file = "/s" enabled = "no" }
webhook "explicit-true" { to = "user" secret_file = "/s" enabled = true }
"#;

    #[test]
    fn webhook_blocks_read_and_write_identically_through_the_trait() {
        use blockkind::{read_blocks, write_blocks};

        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Hooks").unwrap();
        let path = ws.root.join("workspace.wcl");
        let mut source = std::fs::read_to_string(&path).unwrap();
        source.push_str(WEBHOOK_FIXTURE);
        std::fs::write(&path, source).unwrap();

        let doc = Document::from_file(&path).unwrap();
        let hand_written = read_webhooks(&doc, &path);
        let via_trait: Vec<WebhookDef> = read_blocks(&doc, &path);
        assert_eq!(via_trait, hand_written);
        // Non-vacuous: eleven blocks rejected, nine kept.
        assert_eq!(
            via_trait
                .iter()
                .map(|hook| hook.name.as_str())
                .collect::<Vec<_>>(),
            [
                "full",
                "minimal",
                "empty-value-filter",
                "empty-filters",
                "typed-filters",
                "empty-event",
                "lenient-enabled",
                "explicit-true",
            ]
        );
        // A filter's *value* may be empty (it matches an empty payload
        // field); a path segment may not.
        assert_eq!(via_trait[2].filters, ["a.b="]);
        // A `filters` that is not a list at all reads as no filters rather
        // than rejecting the hook — the hand-written reader's leniency, kept.
        assert!(via_trait[4].filters.is_empty());
        assert_eq!(via_trait[5].event, None);
        // `enabled` is lenient on read and default-true: a non-boolean and an
        // explicit `true` are indistinguishable from silence.
        assert!(via_trait[6].enabled && via_trait[7].enabled);
        assert!(!via_trait[0].enabled);

        let mut rendered = String::new();
        write_blocks(&via_trait, &mut rendered);
        let mut hand_rendered = String::new();
        write_webhooks(&via_trait, &mut hand_rendered);
        assert_eq!(rendered, hand_rendered);
        // The pairing on write: only the one `false` hook says anything, and
        // an absent `event` or empty `filters` list emits no line at all.
        assert_eq!(rendered.matches("enabled =").count(), 1);
        assert!(rendered.contains("  enabled = false\n"));
        assert_eq!(rendered.matches("event =").count(), 1);
        assert_eq!(rendered.matches("filters =").count(), 2);

        let mut ws = read(&ws.root).unwrap();
        ws.webhooks = via_trait.clone();
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().webhooks, via_trait);
    }

    /// Every `vault` shape `read_vaults` distinguishes — which is only three,
    /// because the body is empty by construction. `with-body` is the one that
    /// pins the leniency: fields inside a vault block are ignored, never a
    /// reason to skip it.
    ///
    /// The `agent` block is the trap #30 warned #32 about. Its `vault` child
    /// blocks are [`VaultGrant`]s — a *scoped selector* and an access mode —
    /// and are a different thing from the top-level [`VaultDef`] that happens
    /// to share the keyword. `read_blocks` walks top-level blocks only, so a
    /// grant must never surface as a declaration.
    const VAULT_FIXTURE: &str = r#"
vault "project-memory" {}
vault "with-body" { access = "read" ignored = 42 }
vault "project-memory" {}
vault "Bad Name" {}
agent "grantee" {
  harness = "claude"
  vault "workspace/project-memory" { access = "write" }
  vault "global/shared" { access = "read" }
}
"#;

    #[test]
    fn vault_blocks_read_and_write_identically_through_the_trait() {
        use blockkind::{read_blocks, write_blocks};

        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Vaults").unwrap();
        let path = ws.root.join("workspace.wcl");
        let mut source = std::fs::read_to_string(&path).unwrap();
        source.push_str(VAULT_FIXTURE);
        std::fs::write(&path, source).unwrap();

        let doc = Document::from_file(&path).unwrap();
        let hand_written = read_vaults(&doc, &path);
        let via_trait: Vec<VaultDef> = read_blocks(&doc, &path);
        assert_eq!(via_trait, hand_written);
        // Non-vacuous: two blocks rejected, two kept — and neither of the
        // agent's two grants is among them.
        assert_eq!(
            via_trait
                .iter()
                .map(|vault| vault.name.as_str())
                .collect::<Vec<_>>(),
            ["project-memory", "with-body"]
        );
        let agents: Vec<AgentDef> = read_blocks(&doc, &path);
        assert_eq!(
            agents[0]
                .vaults
                .iter()
                .map(|grant| grant.vault.as_str())
                .collect::<Vec<_>>(),
            ["workspace/project-memory", "global/shared"]
        );

        // The whole of this kind's writer is its frame, and the frame is
        // where it differs: `vault "x" {}` on one line, not an empty body
        // between two braces. Compared on bytes because a round trip cannot
        // see the difference — both forms parse to the same list.
        let mut rendered = String::new();
        write_blocks(&via_trait, &mut rendered);
        let mut hand_rendered = String::new();
        write_vaults(&via_trait, &mut hand_rendered);
        assert_eq!(rendered, hand_rendered);
        assert_eq!(
            rendered,
            "\nvault \"project-memory\" {}\n\nvault \"with-body\" {}\n"
        );
        // And the body really is empty, rather than the frame hiding a field.
        let mut body = String::new();
        blockkind::BlockKind::write_body(&via_trait[0], &mut body);
        assert!(body.is_empty());

        let mut ws = read(&ws.root).unwrap();
        ws.vaults = via_trait.clone();
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().vaults, via_trait);
    }

    #[test]
    fn vault_and_webhook_stanzas_keep_their_place_in_the_file() {
        // `write` regenerates the whole file on every save, so a reordering
        // would rewrite every operator's workspace.wcl while round-tripping
        // perfectly — which is why this is asserted on bytes. Vaults sit
        // between the packages and the agents; webhooks between the tests and
        // the crons.
        let temp = tempfile::tempdir().unwrap();
        let mut ws = create(temp.path(), "All").unwrap();
        ws.packages = vec![PackageDecl {
            name: "rust-dev".into(),
            repo: None,
            version: None,
            into: None,
            worktrees: true,
            git_exclude: true,
        }];
        ws.vaults = vec![VaultDef {
            name: "project-memory".into(),
        }];
        ws.agents = vec![AgentDef {
            name: "grantee".into(),
            harness: "claude".into(),
            model: None,
            prompt: None,
            system_prompt: None,
            system_prompt_mode: None,
            subscription: None,
            vaults: vec![VaultGrant {
                vault: "workspace/project-memory".into(),
                access: "write".into(),
            }],
            disabled_tools: Vec::new(),
            remotes: Vec::new(),
            api: None,
            pinned: false,
            task_worktree: true,
            mailbox: true,
            leader: false,
        }];
        ws.tests = vec![TestDef {
            name: "e2e".into(),
            command: "just e2e".into(),
            repo: None,
            dir: None,
            timeout_secs: DEFAULT_TEST_TIMEOUT_SECS,
            env: Vec::new(),
        }];
        ws.webhooks = vec![WebhookDef {
            name: "gh-actions".into(),
            to: "user".into(),
            secret_file: "/etc/hook.secret".into(),
            event: None,
            filters: Vec::new(),
            enabled: true,
        }];
        ws.crons = vec![CronDef {
            name: "ping".into(),
            schedule: None,
            every: Some("15m".into()),
            script: None,
            mail: Some(CronMail {
                to: "user".into(),
                body: "hi".into(),
            }),
            ticket: None,
            enabled: true,
        }];
        write(&ws).unwrap();

        let mut expected = format!(
            "workspace {{\n  version = 1\n  id = \"{}\"\n  name = {}\n}}\n",
            ws.id,
            quote(&ws.name)
        );
        write_packages(&ws.packages, &mut expected);
        write_vaults(&ws.vaults, &mut expected);
        write_agents(&ws.agents, &mut expected);
        write_tests(&ws.tests, &mut expected);
        write_webhooks(&ws.webhooks, &mut expected);
        write_crons(&ws.crons, &mut expected);
        let path = ws.root.join("workspace.wcl");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), expected);

        // And the identity rewrite — the one save that touches no definition
        // — leaves both new lists exactly as they were.
        write_identity(&ws.root, &ws.id, "Renamed").unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.name, "Renamed");
        assert_eq!(loaded.vaults, ws.vaults);
        assert_eq!(loaded.webhooks, ws.webhooks);
        assert_eq!(loaded.agents, ws.agents);
    }

    #[test]
    fn webhook_upsert_and_delete_arrived_with_the_seam() {
        // The drift #32 closes: this kind had no mutation path at all, so a
        // hook could only be declared by hand-editing workspace.wcl. It gets
        // the ordinary `ByPrevName` shape — nothing outside this file is keyed
        // on the name, and `to`/`secret_file` are fields of the block, so both
        // travel with a rename.
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Hooks").unwrap();
        let def = WebhookDef {
            name: "gh-actions".into(),
            to: "ci-fixer".into(),
            secret_file: "/etc/hook.secret".into(),
            event: Some("workflow_run".into()),
            filters: vec!["action=completed".into()],
            enabled: false,
        };
        upsert_webhook(&ws.root, def.clone(), None).unwrap();
        assert_eq!(read(&ws.root).unwrap().webhooks, vec![def.clone()]);

        // A second create appends rather than replacing.
        let other = WebhookDef {
            name: "generic".into(),
            to: "user".into(),
            ..def.clone()
        };
        upsert_webhook(&ws.root, other.clone(), None).unwrap();
        assert_eq!(read(&ws.root).unwrap().webhooks.len(), 2);

        // A rename replaces in place, carrying every field with it.
        let renamed = WebhookDef {
            name: "gh-ci".into(),
            ..def
        };
        upsert_webhook(&ws.root, renamed.clone(), Some("gh-actions")).unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.webhooks, vec![renamed.clone(), other]);
        assert_eq!(loaded.webhooks[0].secret_file, "/etc/hook.secret");
        assert_eq!(loaded.webhooks[0].filters, ["action=completed"]);
        assert!(!loaded.webhooks[0].enabled);

        // A clash refuses, and so does a `prev_name` naming nothing.
        let clash = WebhookDef {
            name: "generic".into(),
            ..renamed
        };
        assert!(upsert_webhook(&ws.root, clash.clone(), Some("gh-ci")).is_err());
        assert!(upsert_webhook(&ws.root, clash, Some("vanished")).is_err());
        assert_eq!(read(&ws.root).unwrap().webhooks.len(), 2);

        delete_webhook(&ws.root, "gh-ci").unwrap();
        assert_eq!(read(&ws.root).unwrap().webhooks.len(), 1);
        // Deleting something that is not there is an error for every kind.
        assert!(delete_webhook(&ws.root, "gh-ci").is_err());
    }

    #[test]
    fn deleting_a_vault_revokes_the_grants_that_named_it() {
        // The cascade #32 kept outside the trait. `delete_block` sees only
        // `&mut Vec<VaultDef>`, so this half is a wrapper around it — and the
        // wrapper is where the behaviour that matters lives.
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Vaults").unwrap();
        add_vault(&ws.root, "project-memory").unwrap();
        add_vault(&ws.root, "notes").unwrap();
        // Create-only, and slug-checked: the label is written unescaped.
        assert!(add_vault(&ws.root, "project-memory").is_err());
        assert!(add_vault(&ws.root, "Not A Slug").is_err());
        assert_eq!(read(&ws.root).unwrap().vaults.len(), 2);

        let agent = AgentDef {
            name: "grantee".into(),
            harness: "claude".into(),
            model: None,
            prompt: None,
            system_prompt: None,
            system_prompt_mode: None,
            subscription: None,
            vaults: vec![
                VaultGrant {
                    vault: "workspace/project-memory".into(),
                    access: "write".into(),
                },
                VaultGrant {
                    vault: "workspace/notes".into(),
                    access: "read".into(),
                },
                VaultGrant {
                    vault: "global/shared".into(),
                    access: "read".into(),
                },
            ],
            disabled_tools: Vec::new(),
            remotes: Vec::new(),
            api: None,
            pinned: false,
            task_worktree: true,
            mailbox: true,
            leader: false,
        };
        upsert_agent(&ws.root, agent.clone(), None).unwrap();

        // The selector is scoped: deleting the *workspace* vault must not
        // touch a same-named global one, and must not touch a sibling.
        delete_vault(&ws.root, "project-memory").unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(
            loaded
                .vaults
                .iter()
                .map(|vault| vault.name.as_str())
                .collect::<Vec<_>>(),
            ["notes"]
        );
        assert_eq!(
            loaded.agents[0]
                .vaults
                .iter()
                .map(|grant| grant.vault.as_str())
                .collect::<Vec<_>>(),
            ["workspace/notes", "global/shared"]
        );

        // Deleting one that is gone refuses — and refuses *before* the
        // cascade, so a stale caller cannot strip grants as a side effect.
        assert!(delete_vault(&ws.root, "project-memory").is_err());
        assert_eq!(read(&ws.root).unwrap().agents[0].vaults.len(), 2);

        // Revocation on its own: what a *global* vault's deletion runs, in
        // every workspace. There is no block to remove — the workspace.wcl
        // never declared `global/shared` — which is the sharpest reason this
        // is not a trait hook.
        remove_vault_grants(&ws.root, "global/shared").unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(
            loaded.agents[0]
                .vaults
                .iter()
                .map(|grant| grant.vault.as_str())
                .collect::<Vec<_>>(),
            ["workspace/notes"]
        );
        assert_eq!(loaded.vaults.len(), 1);
        // A selector nothing holds is a no-op, not an error.
        remove_vault_grants(&ws.root, "workspace/no-such-vault").unwrap();
        assert_eq!(read(&ws.root).unwrap().agents[0].vaults.len(), 1);
    }

    /// A kind whose upsert is keyed on the name alone — the shape `repo` and
    /// `package` had until #31 gave them the ordinary one. It lives here
    /// rather than as a real impl because no kind wants it any more; what it
    /// witnesses is what that drift *was*, and that the seam can still say
    /// so uniformly if a ninth kind ever needs to.
    #[derive(Debug, Clone, PartialEq, Eq)]
    struct KeyedDef {
        name: String,
    }

    impl blockkind::BlockKind for KeyedDef {
        const KIND: &'static str = "keyed";
        const RENAME: blockkind::Rename = blockkind::Rename::KeyedOnly;

        fn name(&self) -> &str {
            &self.name
        }

        fn parse_body(
            _block: &wcl_lang::Block<'_>,
            name: String,
            _config: &Path,
        ) -> Result<Self, String> {
            Ok(KeyedDef { name })
        }

        fn write_body(&self, _out: &mut String) {}
    }

    #[test]
    fn upsert_matches_the_hand_written_rename_semantics_of_both_shapes() {
        use blockkind::{delete_block, upsert_block};

        // ByPrevName — mirrors `upsert_script` case for case.
        let mut scripts = vec![ScriptDef {
            name: "lint".into(),
            command: "cargo clippy".into(),
            timeout_secs: DEFAULT_SCRIPT_TIMEOUT_SECS,
            mailbox: false,
        }];
        let renamed = ScriptDef {
            name: "check".into(),
            ..scripts[0].clone()
        };
        upsert_block(&mut scripts, renamed.clone(), Some("lint")).unwrap();
        assert_eq!(scripts, vec![renamed.clone()]);
        // A create still appends.
        let other = ScriptDef {
            name: "fmt".into(),
            ..renamed.clone()
        };
        upsert_block(&mut scripts, other, None).unwrap();
        assert_eq!(scripts.len(), 2);
        // Renaming onto a live name, and renaming something that is gone,
        // both refuse.
        let clash = ScriptDef {
            name: "fmt".into(),
            ..renamed
        };
        assert!(upsert_block(&mut scripts, clash.clone(), Some("check")).is_err());
        assert!(upsert_block(&mut scripts, clash, Some("vanished")).is_err());
        assert_eq!(scripts.len(), 2);
        delete_block(&mut scripts, "check").unwrap();
        assert_eq!(scripts.len(), 1);
        assert!(delete_block(&mut scripts, "check").is_err());

        // KeyedOnly — replace in place, append when new, and refuse a rename
        // outright rather than silently creating a second entry (which is
        // what a `prev_name`-shaped call against repo/package would do today
        // if the generic op ignored `RENAME`).
        let mut keyed = vec![KeyedDef {
            name: "aciddog".into(),
        }];
        upsert_block(
            &mut keyed,
            KeyedDef {
                name: "aciddog".into(),
            },
            None,
        )
        .unwrap();
        assert_eq!(keyed.len(), 1);
        upsert_block(
            &mut keyed,
            KeyedDef {
                name: "notes".into(),
            },
            None,
        )
        .unwrap();
        assert_eq!(keyed.len(), 2);
        assert!(upsert_block(
            &mut keyed,
            KeyedDef {
                name: "renamed".into()
            },
            Some("notes")
        )
        .is_err());
        assert_eq!(keyed.len(), 2);
    }

    #[test]
    fn delete_removes_the_complete_workspace_tree() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Disposable").unwrap();
        std::fs::create_dir(ws.root.join("src")).unwrap();
        std::fs::write(ws.root.join("src/main.rs"), "fn main() {}\n").unwrap();
        delete(temp.path(), &ws.root).unwrap();
        assert!(!ws.root.exists());
    }
}
