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
    Ok(StoredWorkspace {
        id,
        name,
        root: root.to_path_buf(),
        agents: read_agents(&doc, &config),
        scripts: read_scripts(&doc, &config),
        tests: read_tests(&doc, &config),
        vaults: read_vaults(&doc, &config),
        repos: read_repos(&doc, &config),
        packages: read_packages(&doc, &config),
        webhooks: read_webhooks(&doc, &config),
        crons: read_crons(&doc, &config),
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
    for repo in &ws.repos {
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
    for pkg in &ws.packages {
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
    for vault in &ws.vaults {
        content.push_str(&format!("\nvault \"{}\" {{}}\n", vault.name));
    }
    for agent in &ws.agents {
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
    for test in &ws.tests {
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
    for hook in &ws.webhooks {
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
    for cron in &ws.crons {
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
    let path = ws.root.join("workspace.wcl");
    let tmp = ws.root.join(".workspace.wcl.tmp");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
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

pub fn add_vault(root: &Path, name: &str) -> Result<()> {
    if !valid_slug(name) {
        bail!("vault name must be a kebab-case slug");
    }
    let mut ws = read(root)?;
    if ws.vaults.iter().any(|v| v.name == name) {
        bail!("vault already exists");
    }
    ws.vaults.push(VaultDef {
        name: name.to_string(),
    });
    write(&ws)
}

pub fn delete_vault(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    let before = ws.vaults.len();
    ws.vaults.retain(|v| v.name != name);
    if before == ws.vaults.len() {
        bail!("vault not found");
    }
    let selector = format!("workspace/{name}");
    for agent in &mut ws.agents {
        agent.vaults.retain(|g| g.vault != selector);
    }
    write(&ws)
}

pub fn remove_vault_grants(root: &Path, selector: &str) -> Result<()> {
    let mut ws = read(root)?;
    for agent in &mut ws.agents {
        agent.vaults.retain(|grant| grant.vault != selector);
    }
    write(&ws)
}

fn valid_vault_selector(value: &str) -> bool {
    value
        .split_once('/')
        .is_some_and(|(scope, name)| matches!(scope, "global" | "workspace") && valid_slug(name))
}

/// Insert or replace an agent definition. `prev_name` is the definition being
/// replaced (rename support); defaults to `def.name`.
pub fn upsert_agent(root: &Path, def: AgentDef, prev_name: Option<&str>) -> Result<()> {
    let mut ws = read(root)?;
    let prev = prev_name.unwrap_or(&def.name);
    if def.name != prev && ws.agents.iter().any(|a| a.name == def.name) {
        bail!("an agent named \"{}\" already exists", def.name);
    }
    match ws.agents.iter_mut().find(|a| a.name == prev) {
        Some(slot) => *slot = def,
        None if prev_name.is_some() => bail!("no agent named \"{prev}\""),
        None => ws.agents.push(def),
    }
    write(&ws)
}

pub fn delete_agent(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    let before = ws.agents.len();
    ws.agents.retain(|a| a.name != name);
    if ws.agents.len() == before {
        bail!("no agent named \"{name}\"");
    }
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
    let prev = prev_name.unwrap_or(&def.name);
    if def.name != prev && ws.tests.iter().any(|test| test.name == def.name) {
        bail!("a test named \"{}\" already exists", def.name);
    }
    match ws.tests.iter_mut().find(|test| test.name == prev) {
        Some(slot) => *slot = def,
        None if prev_name.is_some() => bail!("no test named \"{prev}\""),
        None => ws.tests.push(def),
    }
    write(&ws)
}

pub fn delete_test(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    let before = ws.tests.len();
    ws.tests.retain(|test| test.name != name);
    if ws.tests.len() == before {
        bail!("no test named \"{name}\"");
    }
    write(&ws)
}

pub fn upsert_cron(root: &Path, def: CronDef, prev_name: Option<&str>) -> Result<()> {
    let mut ws = read(root)?;
    let prev = prev_name.unwrap_or(&def.name);
    if def.name != prev && ws.crons.iter().any(|cron| cron.name == def.name) {
        bail!("a cron job named \"{}\" already exists", def.name);
    }
    match ws.crons.iter_mut().find(|cron| cron.name == prev) {
        Some(slot) => *slot = def,
        None if prev_name.is_some() => bail!("no cron job named \"{prev}\""),
        None => ws.crons.push(def),
    }
    write(&ws)
}

pub fn delete_cron(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    let before = ws.crons.len();
    ws.crons.retain(|cron| cron.name != name);
    if ws.crons.len() == before {
        bail!("no cron job named \"{name}\"");
    }
    write(&ws)
}

/// Insert or replace a repo definition (keyed by name).
pub fn upsert_repo(root: &Path, def: RepoDef) -> Result<()> {
    let mut ws = read(root)?;
    match ws.repos.iter_mut().find(|r| r.name == def.name) {
        Some(slot) => *slot = def,
        None => ws.repos.push(def),
    }
    write(&ws)
}

pub fn delete_repo(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    let before = ws.repos.len();
    ws.repos.retain(|r| r.name != name);
    if ws.repos.len() == before {
        bail!("no repo named \"{name}\"");
    }
    write(&ws)
}

/// Insert or replace a package declaration (keyed by name). `into` must name
/// a declared workspace repo.
pub fn upsert_package(root: &Path, decl: PackageDecl) -> Result<()> {
    let mut ws = read(root)?;
    if let Some(into) = &decl.into {
        if !ws.repos.iter().any(|r| &r.name == into) {
            bail!("no repo named \"{into}\" in this workspace");
        }
    }
    match ws.packages.iter_mut().find(|p| p.name == decl.name) {
        Some(slot) => *slot = decl,
        None => ws.packages.push(decl),
    }
    write(&ws)
}

pub fn delete_package(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    let before = ws.packages.len();
    ws.packages.retain(|p| p.name != name);
    if ws.packages.len() == before {
        bail!("no package named \"{name}\"");
    }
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
/// handler. Copies drift, and these already have: `repo` and `package`
/// upserts never grew rename support, `vault` has a bespoke
/// add/delete/remove-grants trio instead of upsert/delete, and `webhook` has
/// neither. What repeats across all eight is not the field lists — those
/// genuinely differ — but the *frame*: pull the label, slug-check it, reject
/// a duplicate, then per field decide a default on read and an omission on
/// write.
///
/// This module makes the kind a parameter of that frame. **It replaces
/// nothing yet.** Every hand-written reader, writer, upsert and delete is
/// still in this file and still the one its callers reach; only `script`
/// implements [`BlockKind`] so far, and the equivalence proof that it must
/// keep agreeing with the hand-written path byte for byte lives in this
/// file's test module. The migration tickets move kinds across one at a
/// time, and both forms coexist until the last one lands.
///
/// Deliberately **not** in the trait: which `Vec` of [`StoredWorkspace`] a
/// kind lives in. The generic mutators take `&mut Vec<K>`, so the trait has
/// no dependency on `StoredWorkspace` at all — a kind is testable against a
/// bare vector, which is what lets the test module witness the repo/package
/// rename drift (below) without inventing a ninth field on the snapshot.
///
/// `#[allow(dead_code)]` is expand-phase scaffolding, not an oversight: the
/// trait and its generic ops are reachable only from tests until the first
/// kind actually migrates, so the warnings would say nothing except "the
/// contract half of expand-contract has not happened yet". Delete the
/// attribute with the last hand-written leg.
#[allow(dead_code)]
pub(crate) mod blockkind {
    use super::{as_string, as_u64, quote, valid_slug, ScriptDef, DEFAULT_SCRIPT_TIMEOUT_SECS};
    use anyhow::{bail, Result};
    use std::path::Path;
    use wcl_lang::{Block, Document, Value};

    /// A boolean field whose **read default and write omission are one
    /// declaration**.
    ///
    /// That pairing is currently enforced by nothing. `package`'s
    /// `worktrees`/`git_exclude` default to `true` in `read_packages` and are
    /// emitted by `write` only when `false`, and the two halves sit ~280
    /// lines apart agreeing by hand. Break either half and the file the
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

    /// How a kind's upsert treats a rename.
    ///
    /// The variants are a description of what is on disk today, not a
    /// preference. `KeyedOnly` exists so `repo` and `package` can adopt the
    /// trait *without pretending* they support something they do not — an
    /// expand-phase trait that only modelled the rename-capable shape would
    /// force those two kinds to either grow behaviour in a migration commit
    /// or stay outside the seam forever.
    pub(crate) enum Rename {
        /// `upsert(root, def, prev_name)`: `prev_name` names the entry being
        /// replaced, so a rename is one call and a clash with an existing
        /// name is an error. `agent`, `script`, `test` and `cron`.
        ByPrevName,
        /// The label is the whole key: an upsert replaces the entry with the
        /// same name or appends, and there is no way to express "this used to
        /// be called something else". `repo` and `package` as they stand —
        /// renaming either from the UI is simply not possible, which is drift
        /// rather than design and is its own ticket.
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
        /// Defaults to the shape six of the eight kinds want; `repo` and
        /// `package` override it. See [`Rename`].
        const RENAME: Rename = Rename::ByPrevName;

        /// The block's label. Every kind is keyed by one kebab-case slug.
        fn name(&self) -> &str;

        /// Parse the body of a block whose label has already been extracted,
        /// slug-checked and deduped. `Err` is the operator-facing reason this
        /// block is skipped, phrased to follow "skipping <kind>: ".
        fn parse_body(block: &Block<'_>, name: String) -> Result<Self, String>;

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
            match K::parse_body(&block, name.clone()) {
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

        fn parse_body(block: &Block<'_>, name: String) -> Result<Self, String> {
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

    /// A kind whose upsert is keyed on the name alone — the shape `repo` and
    /// `package` have today. It lives here rather than as a real impl because
    /// this ticket migrates one kind; what it witnesses is that the trait can
    /// express that drift uniformly, so the migration commits for those two
    /// need not invent rename support they do not have.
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

        fn parse_body(_block: &wcl_lang::Block<'_>, name: String) -> Result<Self, String> {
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
