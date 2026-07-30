//! Agent definitions, headless spawns, the pinned/mail supervisor loop, and
//! script definitions.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::pkg::{self, PkgError};
use crate::sessions::{OpenPane, PaneKind};

use super::{AppState, MailRetry};

#[derive(Debug, Deserialize)]
pub(super) struct WorkspaceAgentsQuery {
    workspace_id: String,
}

#[derive(Debug, Deserialize)]
struct RunnerSessionsOutput {
    sessions: Vec<RunnerSession>,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
pub(crate) struct RunnerSession {
    pub(crate) pid: u32,
    pub(crate) harness: String,
    pub(crate) cwd: String,
    started_at: String,
    /// `run --model` value; absent = the harness default.
    #[serde(default)]
    model: Option<String>,
    /// subman account from `run --subscription`, as the resolved qualified
    /// `provider/name`; absent = the active login.
    #[serde(default)]
    pub(crate) subscription: Option<String>,
    /// Workspace agent-definition tag from `run --agent-name`.
    #[serde(default)]
    pub(crate) agent_name: Option<String>,
    #[serde(default)]
    pub(crate) pinned: bool,
    #[serde(default)]
    pub(crate) mail_worker: bool,
    #[serde(default)]
    pub(crate) chat: bool,
    /// The chat a `chat` instance serves; one instance per open chat.
    #[serde(default)]
    chat_id: Option<String>,
    pub(crate) state: Option<String>,
    attachments: Option<u64>,
}

pub(crate) enum AgentSpawnPurpose<'a> {
    Manual,
    Ticket(&'a str),
    Pinned,
    MailWorker {
        agent_id: &'a str,
    },
    /// Dedicated participant instance for one open chat. It registers no task
    /// identity at all — it can't be assigned a ticket or mail — so chat
    /// traffic never queues behind the definition's other work. The
    /// supervisor reaps it when that chat closes.
    Chat {
        chat_id: &'a str,
    },
}

impl<'a> AgentSpawnPurpose<'a> {
    /// The ticket this spawn is for; `None` for every other purpose.
    fn ticket(&self) -> Option<&'a str> {
        match self {
            Self::Ticket(task) => Some(task),
            _ => None,
        }
    }
}

fn has_pinned_instance(sessions: &[RunnerSession], name: &str) -> bool {
    sessions
        .iter()
        .any(|session| session.pinned && session.agent_name.as_deref() == Some(name))
}

/* ---------------------------- the agent runner ---------------------------- */

/// The session list is on the path of `GET /api/overview`, the dashboard's
/// cross-workspace snapshot — the one page explicitly required to render when
/// things are down (taskd being off answers 200 with `available: false`). A
/// runner that never returns therefore stalls exactly the page you open to
/// find out what is wrong, and before #19 this call had no timeout at all. Ten
/// seconds is well inside the dashboard's own 30 s poll: `sessions` reads a
/// runtime-dir registry and answers in milliseconds, so anything near this is
/// already a wedged machine rather than a slow one.
const SESSIONS_TIMEOUT: Duration = Duration::from_secs(10);

/// `stop` waits out aciddog-run's own SIGTERM grace before it answers, so it
/// keeps the 30 s the hand-rolled inline timeout gave it (#19 moved the clock,
/// not the budget).
const STOP_TIMEOUT: Duration = Duration::from_secs(30);

/// Resolve the agent runner. The counterpart of `pkg::pkg_bin` and
/// `subman::subman_bin`, and it exists for the same reason they do: a binary
/// that is not there is *not installed* (404), not an internal error. Before
/// #19 a missing `aciddog-run` reached `Command::spawn`, came back as an
/// `ENOENT` io error and was rendered as a 500 — so an aciddog-web installed
/// without the runner reported itself as broken rather than incomplete.
///
/// `cfg.aciddog_run_bin` is a `String`, not the `Option<PathBuf>` its two
/// siblings carry: `Config` resolves it eagerly and falls back to the bare
/// name `aciddog-run` when it finds nothing, so both shapes are live here. A
/// configured path is judged with the same `is_file()` `locate_helper` used to
/// pick it; a bare name goes through the shared PATH + `~/.local/bin` lookup.
fn runner_bin(cfg: &crate::config::Config) -> Result<PathBuf, PkgError> {
    let configured = cfg.aciddog_run_bin.as_str();
    let found = if configured.contains('/') {
        Some(PathBuf::from(configured)).filter(|p| p.is_file())
    } else {
        pkg::find_binary(configured)
    };
    // The configured value, not a fixed "aciddog-run": when a path was named
    // and is wrong, the path is the whole of the diagnosis.
    found.ok_or_else(|| PkgError::NotInstalled(configured.to_string()))
}

/// Run `aciddog-run` through the bridge's one CLI runner, exactly as
/// `subman::run_subman` does: resolve the binary, hand the rest to
/// `pkg::run_bin_env`. The runner is named for the module it grew up in, not
/// for aciddog-pkg — nothing in it is pkg-specific — and routing these two
/// calls through it is what buys them `kill_on_drop`, the timeout, the
/// `~/.local/bin` PATH shim and `gitcred::guard_command_env` in one move
/// (#19). The guard matters here for the same reason it does for the package
/// CLIs: `aciddog-run` runs git of its own, and an inherited `GIT_CONFIG_COUNT`
/// outrunning its pairs makes git refuse every command it would run
/// (t-51e53d5a3f64).
///
/// Both the timeout and the args are parameters because this is also the seam
/// the tests drive — a real child, a short budget, no ten-second sleep.
async fn run_runner(
    cfg: &crate::config::Config,
    args: &[&str],
    timeout: Duration,
) -> Result<pkg::CliRun, PkgError> {
    // No cwd: `sessions` reads a global registry and `stop` takes a pid, so
    // neither is relative to anything. `run_bin_env` therefore runs them in
    // $HOME rather than wherever the bridge happens to have been started.
    pkg::run_bin_env(&runner_bin(cfg)?, args, None, timeout, &[], None).await
}

/// Every live `aciddog-run` session on the machine, workspace or not. The
/// command is global, so per-workspace views are a filter over this (and the
/// dashboard's `/api/overview` takes the unfiltered list).
pub(crate) async fn runner_sessions_all(state: &AppState) -> Result<Vec<RunnerSession>, ApiError> {
    runner_sessions_within(&state.cfg, SESSIONS_TIMEOUT).await
}

/// The list itself, over a `Config` and an explicit budget so the tests can
/// spend milliseconds where the route spends `SESSIONS_TIMEOUT`.
async fn runner_sessions_within(
    cfg: &crate::config::Config,
    timeout: Duration,
) -> Result<Vec<RunnerSession>, ApiError> {
    let run = run_runner(cfg, &["sessions", "--json"], timeout).await?;
    // `json_result` is the package CLI's own `--json` read path: it checks the
    // status and, on failure, renders the child's output through
    // `sanitize_cli_output` (ANSI stripped, credentials redacted, tail only)
    // under the child's own name. This call reported raw `stderr` before #19.
    // The second hop through `from_value` is the shape check, which is the
    // bridge's contract with the runner rather than the runner's own failure.
    let value = pkg::json_result(run)?;
    serde_json::from_value::<RunnerSessionsOutput>(value)
        .map(|parsed| parsed.sessions)
        .map_err(|e| ApiError::internal(format!("invalid aciddog-run session output: {e}")))
}

pub(crate) async fn runner_sessions(
    state: &AppState,
    workspace_id: &str,
) -> Result<Vec<RunnerSession>, ApiError> {
    let root = state
        .sessions
        .workspace_root(workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {workspace_id}")))?;
    let root = std::fs::canonicalize(&root)
        .map_err(|e| ApiError::internal(format!("canonicalize workspace root: {e}")))?;
    Ok(runner_sessions_all(state)
        .await?
        .into_iter()
        .filter(|session| cwd_belongs_to_workspace(&root, PathBuf::from(&session.cwd).as_path()))
        .collect())
}

fn cwd_belongs_to_workspace(root: &std::path::Path, cwd: &std::path::Path) -> bool {
    std::fs::canonicalize(cwd).is_ok_and(|cwd| cwd.starts_with(root))
}

/// Agent definitions parsed from the workspace's `workspace.wcl`.
pub(crate) fn agent_defs(
    state: &AppState,
    workspace_id: &str,
) -> Result<Vec<crate::workspace_store::AgentDef>, ApiError> {
    let root = state
        .sessions
        .workspace_root(workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {workspace_id}")))?;
    if !root.join("workspace.wcl").is_file() {
        // Workspaces without a persistent store (tests, fallback mode).
        return Ok(Vec::new());
    }
    Ok(crate::workspace_store::read(&root)
        .map_err(|e| ApiError::internal(format!("read workspace.wcl: {e:#}")))?
        .agents)
}

pub(crate) fn script_defs(
    state: &AppState,
    workspace_id: &str,
) -> Result<Vec<crate::workspace_store::ScriptDef>, ApiError> {
    let root = state
        .sessions
        .workspace_root(workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {workspace_id}")))?;
    if !root.join("workspace.wcl").is_file() {
        return Ok(Vec::new());
    }
    Ok(crate::workspace_store::read(&root)
        .map_err(|e| ApiError::internal(format!("read workspace.wcl: {e:#}")))?
        .scripts)
}

pub(super) async fn workspace_agents(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<WorkspaceAgentsQuery>,
) -> Result<Json<Value>, ApiError> {
    let defs = agent_defs(&state, &query.workspace_id)?;
    let scripts = script_defs(&state, &query.workspace_id)?;
    let sessions = runner_sessions(&state, &query.workspace_id).await?;
    Ok(Json(
        json!({"defs": defs, "scripts": scripts, "sessions": sessions}),
    ))
}

#[derive(Deserialize)]
pub(super) struct AgentDefSaveReq {
    workspace_id: String,
    name: String,
    harness: String,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    prompt: Option<String>,
    #[serde(default)]
    system_prompt: Option<String>,
    #[serde(default)]
    system_prompt_mode: Option<crate::runner_defaults::SystemPromptMode>,
    #[serde(default)]
    subscription: Option<String>,
    #[serde(default)]
    vaults: Vec<crate::workspace_store::VaultGrant>,
    #[serde(default)]
    disabled_tools: Vec<String>,
    #[serde(default)]
    remotes: Vec<crate::workspace_store::RemoteGrant>,
    /// aciddog bridge-API grant. Absent = no API access.
    #[serde(default)]
    api: Option<crate::workspace_store::ApiGrant>,
    #[serde(default)]
    pinned: bool,
    #[serde(default = "default_task_worktree")]
    task_worktree: bool,
    #[serde(default = "default_task_worktree")]
    mailbox: bool,
    #[serde(default)]
    leader: bool,
    /// Present when renaming: the definition being replaced.
    #[serde(default)]
    prev_name: Option<String>,
}

fn default_task_worktree() -> bool {
    true
}

/// Reject an agent caller writing itself (or anyone else) a wider API grant
/// than it holds. Without this a workspace-scoped meta agent could save
/// `api { scope = "global" }` onto its own definition and re-spawn with
/// installation-wide rights — the whole scope would be advisory.
///
/// Editing definitions is otherwise allowed, and a globally-scoped agent may
/// set anything: it already has installation-wide rights.
fn check_api_escalation(
    caller: &crate::auth::Caller,
    requested: Option<crate::workspace_store::ApiGrant>,
) -> Result<(), ApiError> {
    use crate::workspace_store::ApiScope;
    let crate::auth::Caller::Agent(session) = caller else {
        return Ok(());
    };
    let Some(grant) = requested else {
        return Ok(()); // removing or omitting a grant is never an escalation
    };
    if session.scope == ApiScope::Global || grant.scope != ApiScope::Global {
        return Ok(());
    }
    Err(ApiError::forbidden(format!(
        "an agent scoped to workspace {} cannot grant api scope \"{}\"",
        session.workspace,
        grant.scope.as_str()
    )))
}

/// Which of a definition's three credential families a save must revoke.
///
/// Credentials are delivered exactly once, as env vars at spawn, so revoking
/// disarms every instance that is already running — and a pinned definition
/// has no next spawn to re-issue at, so it runs on a dead token for the
/// container's lifetime. That is t-2da26a892357: adding `api { scope = ... }`
/// to the leader took away the memory access it already had.
///
/// So a grant that did not change is left alone — the capabilities minted from
/// it are still exactly what the definition says. A grant that was removed or
/// narrowed is still revoked, because a live instance must not keep access the
/// definition no longer gives it. A *widened* grant revokes nothing: the
/// instance keeps its current, narrower access and picks the wider one up at
/// its next spawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Revocations {
    memory: bool,
    remote: bool,
    api: bool,
}

impl Revocations {
    /// Everything under this name goes — a delete, or a rename's old name.
    fn all() -> Self {
        Self {
            memory: true,
            remote: true,
            api: true,
        }
    }

    fn for_save(
        old: Option<&crate::workspace_store::AgentDef>,
        new: &crate::workspace_store::AgentDef,
        renamed: bool,
    ) -> Self {
        // A rename revokes under the old name unconditionally, and so does a
        // definition that did not exist before: a freed name can still have
        // capabilities registered against it, and nothing is running under a
        // definition that is only now being created, so there is nothing to
        // protect either way.
        let Some(old) = old.filter(|_| !renamed) else {
            return Self::all();
        };
        Self {
            memory: !vaults_keep(&old.vaults, &new.vaults),
            remote: !remotes_keep(&old.remotes, &new.remotes),
            api: !api_keeps(old.api, new.api),
        }
    }
}

/// Does `new` still carry every vault grant `old` had, at no less access?
///
/// Grant *order* in a `workspace.wcl` agent block is presentation, not
/// meaning, so this is a containment test rather than a sequence comparison.
/// Anything that is not provably still granted counts as narrowed and revokes
/// — a removal, a `write` demoted to `read`, and an access string this build
/// does not understand.
fn vaults_keep(
    old: &[crate::workspace_store::VaultGrant],
    new: &[crate::workspace_store::VaultGrant],
) -> bool {
    old.iter().all(|prev| {
        // Destructured so that a field added to `VaultGrant` fails the build
        // here rather than being quietly left out of the comparison. This
        // predicate fails *open*: a field it does not look at reads as
        // "unchanged", and the save then leaves a live instance holding access
        // the definition no longer gives it.
        let crate::workspace_store::VaultGrant { vault, access } = prev;
        new.iter().any(|next| {
            next.vault == *vault
                && (next.access == *access || (next.access == "write" && access.as_str() == "read"))
        })
    })
}

/// Same question for remote-machine grants. A machine still granted with the
/// same or more elevation and interactivity, and with none of its command
/// blocks added to, is unchanged-or-wider; anything else narrows.
fn remotes_keep(
    old: &[crate::workspace_store::RemoteGrant],
    new: &[crate::workspace_store::RemoteGrant],
) -> bool {
    old.iter().all(|prev| {
        // Destructured for the same reason as `vaults_keep`: a grant field this
        // predicate does not read counts as unchanged, which is the wrong way
        // to be wrong.
        let crate::workspace_store::RemoteGrant {
            machine,
            elevation,
            interactive,
            blocked_commands,
        } = prev;
        new.iter().any(|next| {
            next.machine == *machine
                && (!*elevation || next.elevation)
                && (!*interactive || next.interactive)
                // A blocked pattern that is new here is a *narrowing*, so the
                // new list may only shrink.
                && next
                    .blocked_commands
                    .iter()
                    .all(|pattern| blocked_commands.contains(pattern))
        })
    })
}

/// And for the single API grant. Going from none to some, or from `workspace`
/// to `global`, is a widening; dropping the grant or pulling `global` back to
/// `workspace` is not.
fn api_keeps(
    old: Option<crate::workspace_store::ApiGrant>,
    new: Option<crate::workspace_store::ApiGrant>,
) -> bool {
    use crate::workspace_store::{ApiGrant, ApiScope};
    match (old, new) {
        (None, _) => true,
        (Some(_), None) => false,
        // Destructured like the other two, so a second field on `ApiGrant`
        // cannot slip past this comparison unnoticed.
        (Some(ApiGrant { scope: prev }), Some(ApiGrant { scope: next })) => {
            next == prev || next == ApiScope::Global
        }
    }
}

/// The name a save's capabilities are filed under, and whether the save is a
/// rename.
///
/// `prev_name` is **not** a rename marker: the web UI sends it on every edit of
/// an existing definition (`AgentDefsSection.tsx` sets `prevName: def.name`),
/// and only the CLI's `--rename-from` makes it differ. Reading "renamed" as
/// "`prev_name` is present" would send `Revocations::all()` on every ordinary
/// save from the UI — which is t-2da26a892357 exactly, comparison or no
/// comparison.
fn save_target<'a>(previous_name: Option<&'a str>, name: &'a str) -> (&'a str, bool) {
    match previous_name {
        Some(previous) => (previous, previous != name),
        None => (name, false),
    }
}

/// Apply `def`, handing back the definition it replaced.
///
/// The old definition has to be taken **before** the upsert or it is what was
/// just written: the old grants are what decide which capabilities the save may
/// take away, and comparing a definition against itself would say "nothing
/// changed" for every save and revoke nothing, ever. That used to mean a `read`
/// of its own, a second inside `upsert_agent` and a third for the response —
/// three parses before `refresh_workspace_agents` made it four. The whole thing
/// is now one `mutate` closure, which sees the pre-edit list and the post-edit
/// list in the same parse (#39).
///
/// `prev_name` is the name to look the old definition up under, since a rename
/// files it under one name and stores it under another.
fn take_previous_agent(
    ws: &mut crate::workspace_store::StoredWorkspace,
    def: crate::workspace_store::AgentDef,
    prev_name: Option<&str>,
) -> anyhow::Result<Option<crate::workspace_store::AgentDef>> {
    let lookup = prev_name.unwrap_or(&def.name).to_string();
    let previous = ws.agents.iter().find(|a| a.name == lookup).cloned();
    crate::workspace_store::upsert_agent(ws, def, prev_name)?;
    Ok(previous)
}

/// Drop the credential families `families` names, saying in the log what a
/// live instance just lost. A revocation is invisible to the agent holding the
/// token — its next call fails with an error that names no cause — so it must
/// not also be invisible to whoever reads the bridge log (t-2da26a892357).
async fn revoke_agent_credentials(
    state: &AppState,
    workspace: &str,
    agent: &str,
    cause: &str,
    families: Revocations,
) {
    if families.memory {
        match crate::memory::revoke_agent(&state.cfg, workspace, agent).await {
            Ok(0) => {}
            Ok(count) => tracing::info!(%workspace, %agent, count, %cause,
                "revoked memory capabilities; live instances of this definition lose their token"),
            Err(error) => tracing::warn!(%workspace, %agent, error = ?error, %cause,
                "revoke memory capabilities failed; stale tokens may remain until expiry"),
        }
    }
    if families.remote {
        match crate::remote_control::revoke_agent(&state.cfg, workspace, agent).await {
            Ok(0) => {}
            Ok(count) => tracing::info!(%workspace, %agent, count, %cause,
                "revoked remote-control capabilities; live instances of this definition lose their token"),
            Err(error) => tracing::warn!(%workspace, %agent, error = ?error, %cause,
                "revoke remote-control capabilities failed"),
        }
    }
    if families.api {
        // Logs its own count on success (apigrant.rs).
        state.api_tokens.revoke_agent(workspace, agent);
    }
}

pub(super) async fn agent_def_save(
    auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AgentDefSaveReq>,
) -> Result<Json<Value>, ApiError> {
    check_api_escalation(&auth.0, req.api)?;
    crate::remote_control::validate_grants(&state.cfg, &req.remotes)
        .await
        .map_err(|e| ApiError::bad_request(format!("invalid remote grants: {e:#}")))?;
    for grant in &req.vaults {
        if !matches!(grant.access.as_str(), "read" | "write")
            || !grant.vault.split_once('/').is_some_and(|(scope, name)| {
                matches!(scope, "global" | "workspace") && crate::workspace_store::valid_slug(name)
            })
        {
            return Err(ApiError::bad_request(
                "vault grants require global/<name> or workspace/<name> and read|write access",
            ));
        }
    }
    if !req.vaults.is_empty() {
        // A memory daemon that is not installed must not read as a broken
        // bridge: this runs on every agent-definition save that names a vault,
        // and 503 is what tells the operator to start the daemon rather than
        // read the bridge's log.
        let vaults = crate::memory::list(&state.cfg)
            .await
            .map_err(|e| crate::memory::api_error("validate memory grants", e))?;
        for grant in &req.vaults {
            let exists = vaults.iter().any(|vault| {
                let selector = format!(
                    "{}/{}",
                    vault["scope"].as_str().unwrap_or(""),
                    vault["name"].as_str().unwrap_or("")
                );
                selector == grant.vault
                    && (vault["scope"] == "global"
                        || vault["workspace"].as_str() == Some(&req.workspace_id))
            });
            if !exists {
                return Err(ApiError::bad_request(format!(
                    "vault {} does not exist or is outside this workspace",
                    grant.vault
                )));
            }
        }
    }
    if !crate::workspace_store::valid_slug(&req.name) {
        return Err(ApiError::bad_request(
            "agent name must be a kebab-case slug (lowercase letters, digits, hyphens)",
        ));
    }
    if !crate::sessions::HARNESSES.contains(&req.harness.as_str()) {
        return Err(ApiError::bad_request(format!(
            "unknown harness (expected one of {})",
            crate::sessions::HARNESSES.join(", ")
        )));
    }
    let mut disabled_tools: Vec<String> = req
        .disabled_tools
        .iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    let mut seen = std::collections::HashSet::new();
    disabled_tools.retain(|t| seen.insert(t.clone()));
    if !disabled_tools.is_empty() {
        // Validate against the catalog when available; a missing aciddog-pkg
        // must not block saves (unknown ids are harmless downstream).
        match crate::pkg::harness_tools(&state.cfg).await {
            Ok(catalog) => {
                let known = catalog.get(&req.harness).cloned().unwrap_or_default();
                if let Some(bad) = disabled_tools.iter().find(|t| !known.contains(t)) {
                    return Err(ApiError::bad_request(format!(
                        "unknown tool '{bad}' for harness {} (known: {})",
                        req.harness,
                        known.join(", ")
                    )));
                }
            }
            Err(e) => tracing::warn!("tool catalog unavailable, skipping validation: {e:?}"),
        }
    }
    let subscription = req
        .subscription
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    if let Some(sub) = &subscription {
        let candidates = crate::subman::providers_for_harness(&req.harness);
        if candidates.is_empty() {
            return Err(ApiError::bad_request(format!(
                "harness '{}' does not use subscriptions",
                req.harness
            )));
        }
        let (qualified, name) = crate::subman::parse_subscription_ref(sub)?;
        // Qualified refs name their provider; bare names must match exactly
        // one candidate provider's account with this harness enabled.
        let probe: Vec<&str> = match qualified {
            Some(provider) => {
                if !candidates.contains(&provider) {
                    return Err(ApiError::bad_request(format!(
                        "'{provider}' subscriptions cannot run on harness '{}' (supported: {})",
                        req.harness,
                        candidates.join(", ")
                    )));
                }
                vec![provider]
            }
            None => candidates.clone(),
        };
        let mut enabled: Vec<&str> = Vec::new();
        let mut disabled: Vec<&str> = Vec::new();
        for provider in probe {
            match crate::subman::account_row(&state, provider, name).await {
                Ok(Some(row)) => {
                    if crate::subman::row_harnesses(provider, &row)
                        .iter()
                        .any(|h| h == &req.harness)
                    {
                        enabled.push(provider);
                    } else {
                        disabled.push(provider);
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    return Err(ApiError::bad_request(format!(
                        "cannot verify subscription '{sub}': {e:?}"
                    )));
                }
            }
        }
        match (enabled.len(), disabled.first()) {
            (1, _) => {}
            (0, Some(provider)) => {
                return Err(ApiError::bad_request(format!(
                    "{provider} account '{name}' exists but harness '{}' is not enabled for \
                     it — toggle it in Settings → Subscriptions",
                    req.harness
                )));
            }
            (0, None) => {
                return Err(ApiError::bad_request(format!(
                    "no account named '{name}' usable by harness '{}' (see Settings → Accounts)",
                    req.harness
                )));
            }
            _ => {
                return Err(ApiError::bad_request(format!(
                    "subscription name '{name}' is ambiguous for harness '{}'; qualify it: {}",
                    req.harness,
                    enabled
                        .iter()
                        .map(|p| format!("{p}/{name}"))
                        .collect::<Vec<_>>()
                        .join(" | ")
                )));
            }
        }
    }
    let agent_name = req.name.clone();
    let workspace_id = req.workspace_id.clone();
    let previous_name = req.prev_name.clone();
    let prev_for_write = previous_name.clone();
    let system_prompt = req
        .system_prompt
        .as_deref()
        .map(str::trim_end)
        .filter(|prompt| !prompt.is_empty())
        .map(str::to_owned);
    if system_prompt.is_some() && !crate::runner_defaults::supports(&req.harness) {
        return Err(ApiError::bad_request(format!(
            "harness '{}' does not support per-session system prompts",
            req.harness
        )));
    }
    let system_prompt_mode = system_prompt
        .as_ref()
        .map(|_| req.system_prompt_mode.unwrap_or_default());
    let def = crate::workspace_store::AgentDef {
        name: req.name,
        harness: req.harness,
        model: req
            .model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty()),
        prompt: req
            .prompt
            .map(|p| p.trim_end().to_string())
            .filter(|p| !p.is_empty()),
        system_prompt,
        system_prompt_mode,
        subscription,
        vaults: req.vaults,
        disabled_tools,
        remotes: req.remotes,
        api: req.api,
        pinned: req.pinned,
        task_worktree: req.task_worktree,
        mailbox: req.mailbox,
        leader: req.leader,
    };
    let saved = def.clone();
    let (stored, previous) = super::save_defs(&state, &workspace_id, "save agent", move |ws| {
        take_previous_agent(ws, def, prev_for_write.as_deref())
    })
    .await?;
    // Only what the save actually changed is revoked: an unchanged grant is
    // left alone, so a live instance keeps working. A *widened* grant is not
    // delivered to a running instance either — credentials are env vars fixed
    // at spawn — so it keeps its current, narrower access and picks the wider
    // one up at its next spawn. A removed or narrowed grant still goes at once.
    // Capabilities live under the *previous* name: on a rename the old name's
    // are stale and all go, so the comparison is skipped for one.
    let (revoke_name, renamed) = save_target(previous_name.as_deref(), &agent_name);
    revoke_agent_credentials(
        &state,
        &workspace_id,
        revoke_name,
        "agent definition save",
        Revocations::for_save(previous.as_ref(), &saved, renamed),
    )
    .await;
    // Effects last, and that ordering is this handler's one deviation from
    // `save_defs`'s: the notify wakes the supervisor, which may spawn a pinned
    // instance of the definition just saved — and a revocation running after
    // that would take the fresh instance's token away with the stale ones.
    super::apply_save_effects::<crate::workspace_store::AgentDef>(&state, &workspace_id, &stored);
    Ok(Json(json!({"defs": stored.agents})))
}

/// Drop API capabilities whose instance is gone. Unlike the memory and
/// remote-control grants these carry no TTL, so without this a stopped agent
/// would keep a working key forever. Costs nothing when nothing is granted,
/// which is the overwhelmingly common case.
async fn prune_api_tokens(state: &AppState) {
    if state.api_tokens.is_empty() {
        return;
    }
    let workspaces: Vec<String> = state
        .sessions
        .snapshot()
        .workspaces
        .into_iter()
        .map(|w| w.id)
        .collect();
    let mut live: std::collections::HashMap<String, std::collections::HashSet<u32>> =
        std::collections::HashMap::new();
    for workspace in &workspaces {
        // A failed listing leaves the workspace out of the map entirely — the
        // prune must never read "could not ask" as "nothing is running".
        if let Ok(sessions) = runner_sessions(state, workspace).await {
            live.insert(
                workspace.clone(),
                sessions.into_iter().map(|s| s.pid).collect(),
            );
        }
    }
    state.api_tokens.prune(&live, &workspaces);
}

/* --------------------- draining a mailbox: one machine -------------------- */

/// Agent definitions and mailbox scripts share **one** name-keyed mailbox
/// space, and this is the only place that says what happens when both claim a
/// name: the agent definition owns it and the script is skipped, loudly.
///
/// Before #22 the rule was stated twice over — once as the filter that drops a
/// colliding script, once as the name list handed to the daemon — and a rule
/// written down twice is one that can come to disagree with itself. Deriving
/// the survivors, the losers and the reconciled names together is the point.
///
/// The collision test is against **every** agent definition, not only the
/// mailbox-enabled ones: a definition with `mailbox = false` has retired its
/// mailbox rather than freed its name, and letting a script take the name back
/// would resurrect that mailbox's history under a different owner.
struct MailboxSpace<'a> {
    /// Every mailbox the daemon should keep active for this workspace, agent
    /// definitions first. Names missing from it are archived by the daemon.
    names: Vec<String>,
    /// The mailbox scripts that own the name they asked for.
    scripts: Vec<&'a crate::workspace_store::ScriptDef>,
    /// Script names an agent definition already owns; logged, never reconciled.
    collisions: Vec<&'a str>,
}

fn mailbox_space<'a>(
    defs: &[crate::workspace_store::AgentDef],
    scripts: &'a [crate::workspace_store::ScriptDef],
) -> MailboxSpace<'a> {
    let mut space = MailboxSpace {
        names: defs
            .iter()
            .filter(|def| def.mailbox)
            .map(|def| def.name.clone())
            .collect(),
        scripts: Vec::new(),
        collisions: Vec::new(),
    };
    for script in scripts.iter().filter(|script| script.mailbox) {
        if defs.iter().any(|def| def.name == script.name) {
            space.collisions.push(script.name.as_str());
        } else {
            space.names.push(script.name.clone());
            space.scripts.push(script);
        }
    }
    space
}

/// Whether a drain attempt actually emptied the mailbox — the one input the
/// backoff takes, and the only thing the two branches genuinely answer
/// differently.
///
/// A **mailbox script** runs to completion inside the tick, so its outcome is
/// known: every message acked is [`Emptied`](MailDrain::Emptied) and the
/// mailbox may be drained again at once. A **mail worker** is only *started*
/// here — whether it ever reads the mail is unknown when the tick ends — so a
/// spawn is always [`Pending`](MailDrain::Pending), successful or not. That
/// asymmetry is why the backoff cannot be "reset on success": a definition
/// whose harness dies on boot would then be respawned every supervisor tick,
/// forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MailDrain {
    Emptied,
    Pending,
}

/// The mailbox drain/backoff state machine (#22).
///
/// Both branches of the drain — spawn a mail worker for an agent definition,
/// run the script for a script definition — used to carry their own copy of
/// this, so a change to retry behaviour had to be made twice and could be made
/// inconsistently. It takes a `HashMap` and an explicit clock rather than an
/// `AppState` so the schedule can be driven straight from a test instead of
/// only through a live reconcile.
impl MailRetry {
    /// The retry entry for a mailbox that is due to be drained **now**, or
    /// `None` when this tick must leave it alone. Advances the entry as a side
    /// effect, so calling it is the tick.
    ///
    /// `already_draining` is the agent branch's extra condition: a pinned or
    /// ordinary definition-owned session runs the same idle mailbox driver
    /// itself, and a worker must never race it. It is checked *before* the
    /// entry is touched, which is load-bearing — advancing `last_unread` while
    /// somebody else drains would read that drain's progress as this backoff's
    /// progress and hand a failing worker a clean slate the moment the session
    /// went away. A mailbox script has no such owner and passes `false`.
    fn due<'a>(
        retries: &'a mut HashMap<String, MailRetry>,
        key: &str,
        unread: u64,
        already_draining: bool,
        now: Instant,
    ) -> Option<&'a mut MailRetry> {
        if unread == 0 {
            // An empty mailbox keeps no state at all: the next message starts
            // from a clean backoff rather than inheriting the last burst's.
            retries.remove(key);
            return None;
        }
        if already_draining {
            return None;
        }
        let retry = retries.entry(key.to_string()).or_insert(MailRetry {
            last_unread: unread,
            attempts: 0,
            next_spawn: now,
        });
        // The unread count *falling* is the only evidence either branch has
        // that the last attempt achieved anything — mail was read and acked —
        // so it, and not a spawn that returned Ok, is what clears the backoff.
        if unread < retry.last_unread {
            retry.attempts = 0;
            retry.next_spawn = now;
        }
        retry.last_unread = unread;
        (now >= retry.next_spawn).then_some(retry)
    }

    /// Fold a drain attempt's outcome back in, returning how long the mailbox
    /// is now left alone (zero when it may be drained again immediately).
    fn settle(&mut self, drain: MailDrain, now: Instant) -> Duration {
        let wait = match drain {
            MailDrain::Emptied => {
                self.attempts = 0;
                Duration::ZERO
            }
            // Two seconds, doubling per attempt, flat from the eighth. The
            // `min(300)` ceiling is what the shift is *allowed* to reach
            // rather than a bound it hits — 1 << 8 is 256 — and it stays
            // because it, not the shift, states how long a wedged mailbox may
            // go unattended.
            MailDrain::Pending => {
                self.attempts = self.attempts.saturating_add(1);
                Duration::from_secs((1u64 << self.attempts.min(8)).min(300))
            }
        };
        self.next_spawn = now + wait;
        wait
    }
}

/// Maintain exactly one live instance for every pinned definition. This is
/// deliberately level-triggered: startup, settings changes, crashes and
/// explicit stops all converge on the same desired state without special
/// exit-path bookkeeping.
pub(crate) async fn reconcile_agents(state: &AppState) {
    let mut supervisor = state.agent_supervisor.lock().await;
    for workspace in state.sessions.snapshot().workspaces {
        let root = std::path::Path::new(&workspace.root);
        if let Ok(stored) = crate::workspace_store::read(root) {
            if let Err(error) =
                crate::memory::reconcile_workspace(&state.cfg, &workspace.id, root, &stored.vaults)
                    .await
            {
                tracing::warn!(workspace = %workspace.id, error = ?error, "reconcile memory vaults");
            }
        }
    }
    prune_api_tokens(state).await;
    let unread = match crate::taskman::call(&state.cfg.taskd_sock, "mail.unread", json!({})).await {
        Ok(value) => value["counts"].as_object().cloned().unwrap_or_default(),
        Err(_) => return,
    };
    for workspace in state.sessions.snapshot().workspaces {
        let defs = match agent_defs(state, &workspace.id) {
            Ok(defs) => defs,
            Err(error) => {
                tracing::warn!(workspace = %workspace.id, error = ?error, "read pinned agents");
                continue;
            }
        };
        let scripts = match script_defs(state, &workspace.id) {
            Ok(scripts) => scripts,
            Err(error) => {
                tracing::warn!(workspace = %workspace.id, error = ?error, "read scripts");
                Vec::new()
            }
        };
        // Only mailbox-enabled definitions are reconciled into task-daemon
        // mailboxes; the daemon archives rows for names missing from the
        // list, so toggling a def's mailbox off retires it (history kept).
        // Who owns a contested name is `mailbox_space`'s to say, and only its.
        let MailboxSpace {
            names,
            scripts: mailbox_scripts,
            collisions,
        } = mailbox_space(&defs, &scripts);
        for script in collisions {
            tracing::warn!(workspace = %workspace.id, %script,
                "mailbox script shares a name with an agent definition; the agent owns the mailbox");
        }
        let mailboxes = match crate::taskman::call(
            &state.cfg.taskd_sock,
            "agent.definitions.reconcile",
            json!({"workspace": workspace.id, "definitions": names}),
        )
        .await
        {
            Ok(value) => value["agents"].as_array().cloned().unwrap_or_default(),
            Err(error) => {
                tracing::warn!(workspace = %workspace.id, error = ?error, "reconcile definition mailboxes");
                continue;
            }
        };
        let live = match runner_sessions(state, &workspace.id).await {
            Ok(sessions) => sessions,
            Err(error) => {
                tracing::warn!(workspace = %workspace.id, error = ?error, "list pinned agent sessions");
                continue;
            }
        };
        // (chat id, participant definition name) for every open chat.
        // Participants are definition names — chat has its own delivery
        // channel and needs no mailbox.
        let open_chats: Vec<(String, String)> = match crate::taskman::call(
            &state.cfg.taskd_sock,
            "chat.list",
            json!({"workspace": workspace.id, "open_only": true}),
        )
        .await
        {
            Ok(value) => value["chats"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|chat| {
                    let id = chat["id"].as_str()?.to_owned();
                    let names = chat["participants"].as_array()?.clone();
                    Some(
                        names
                            .into_iter()
                            .filter_map(move |name| Some((id.clone(), name.as_str()?.to_owned()))),
                    )
                })
                .flatten()
                .collect(),
            Err(error) => {
                tracing::warn!(workspace = %workspace.id, error = ?error, "list open chats");
                Vec::new()
            }
        };
        // Pinned participants answer from their standing instance, so they
        // get no dedicated one; every other participant gets exactly one
        // instance per chat, independent of its mail and ticket instances.
        let wanted_chats: Vec<&(String, String)> = open_chats
            .iter()
            .filter(|(_, name)| defs.iter().any(|def| def.name == *name && !def.pinned))
            .collect();
        for (chat_id, name) in &wanted_chats {
            let Some(def) = defs.iter().find(|def| def.name == *name) else {
                continue;
            };
            if live
                .iter()
                .any(|session| session.chat_id.as_deref() == Some(chat_id))
            {
                continue;
            }
            match spawn_agent_definition(
                state,
                &workspace.id,
                def,
                std::path::Path::new(&workspace.root),
                AgentSpawnPurpose::Chat { chat_id },
            )
            .await
            {
                Ok(ready) => {
                    tracing::info!(workspace = %workspace.id, agent = %def.name, chat = %chat_id, pid = ready["pid"].as_u64(), "started chat participant")
                }
                Err(error) => {
                    tracing::warn!(workspace = %workspace.id, agent = %def.name, chat = %chat_id, error = ?error, "start chat participant")
                }
            }
        }
        for def in defs {
            if def.pinned && !has_pinned_instance(&live, &def.name) {
                match spawn_agent_definition(
                    state,
                    &workspace.id,
                    &def,
                    std::path::Path::new(&workspace.root),
                    AgentSpawnPurpose::Pinned,
                )
                .await
                {
                    Ok(ready) => {
                        tracing::info!(workspace = %workspace.id, agent = %def.name, pid = ready["pid"].as_u64(), "started pinned agent")
                    }
                    Err(error) => {
                        tracing::warn!(workspace = %workspace.id, agent = %def.name, error = ?error, "start pinned agent")
                    }
                }
            }

            if !def.mailbox {
                continue;
            }
            let Some(mailbox) = mailboxes.iter().find(|agent| {
                agent["name"].as_str() == Some(&def.name)
                    && agent["mailbox_status"].as_str() == Some("active")
            }) else {
                continue;
            };
            let Some(agent_id) = mailbox["id"].as_str() else {
                continue;
            };
            let count = unread.get(agent_id).and_then(Value::as_u64).unwrap_or(0);
            let retry_key = format!("{}:{}", workspace.id, agent_id);
            // Pinned and ordinary definition-owned sessions already run the
            // same idle mailbox driver; never race them with a worker. Chat
            // instances are exempt — they hold no mailbox identity, so they
            // neither drain this mailbox nor block a worker for it.
            let already_draining = def.pinned
                || live.iter().any(|session| {
                    !session.chat && session.agent_name.as_deref() == Some(&def.name)
                });
            let now = Instant::now();
            let Some(retry) = MailRetry::due(
                &mut supervisor.mail_retries,
                &retry_key,
                count,
                already_draining,
                now,
            ) else {
                continue;
            };
            let result = spawn_agent_definition(
                state,
                &workspace.id,
                &def,
                std::path::Path::new(&workspace.root),
                AgentSpawnPurpose::MailWorker { agent_id },
            )
            .await;
            // `Pending` regardless of `result`: starting a worker is not
            // draining a mailbox, so the backoff advances either way and only
            // the unread count falling can clear it.
            let wait = retry.settle(MailDrain::Pending, now);
            if let Err(error) = result {
                tracing::warn!(workspace = %workspace.id, agent = %def.name, error = ?error, retry_seconds = wait.as_secs(), "start mail worker");
            }
        }

        // A chat instance has served its duration once its chat is no longer
        // one we want an instance for — closed, participant removed, or the
        // definition became pinned (and now answers from its standing
        // instance instead).
        for session in &live {
            if session.chat
                && !wanted_chats.iter().any(|(chat_id, name)| {
                    session.chat_id.as_deref() == Some(chat_id)
                        && session.agent_name.as_deref() == Some(name)
                })
            {
                match stop_runner_session(state, session.pid).await {
                    Ok(()) => {
                        tracing::info!(workspace = %workspace.id, agent = ?session.agent_name, pid = session.pid, "stopped chat participant")
                    }
                    Err(error) => {
                        tracing::warn!(workspace = %workspace.id, pid = session.pid, error = ?error, "stop chat participant")
                    }
                }
            }
        }

        // Mailbox scripts: unread mail runs the script once per message
        // (message in ACIDDOG_MAIL_* env), acked on exit 0. Failures leave
        // the message unread and back off like mail workers do.
        for script in mailbox_scripts {
            let Some(mailbox) = mailboxes.iter().find(|agent| {
                agent["name"].as_str() == Some(&script.name)
                    && agent["mailbox_status"].as_str() == Some("active")
            }) else {
                continue;
            };
            let Some(agent_id) = mailbox["id"].as_str() else {
                continue;
            };
            let count = unread.get(agent_id).and_then(Value::as_u64).unwrap_or(0);
            let retry_key = format!("{}:{}", workspace.id, agent_id);
            let now = Instant::now();
            // `false`: a mailbox script has no long-lived instance of its own
            // that could already be draining this mailbox — the tick *is* the
            // drain, and one workspace is reconciled at a time.
            let Some(retry) =
                MailRetry::due(&mut supervisor.mail_retries, &retry_key, count, false, now)
            else {
                continue;
            };
            let drained = run_script_mailbox(state, &workspace.id, script, agent_id).await;
            // Unlike a spawn, this ran to completion, so its outcome is known.
            retry.settle(
                if drained {
                    MailDrain::Emptied
                } else {
                    MailDrain::Pending
                },
                now,
            );
        }
    }
}

/// Assemble one delivery's child. Returns the still-unsealed
/// [`workspace_spawn::Child`] rather than a `Command`, so the git-config guard
/// stays where the module puts it — on the way out — and so the assembly is
/// reachable from a test without starting a process. Before #23 it was not:
/// the command was built inline in the delivery loop, between two daemon
/// round-trips.
///
/// `taskd_sock` is a parameter rather than something [`WorkspaceEnv`] applies.
/// `ACIDDOG_TASK_SOCKET` is not a property of a workspace — it is one
/// installation-wide path, set by the sites whose children are *expected to
/// drive the daemon* (this one, the column script, cron). The agent spawn
/// deliberately does not set it, so folding it into the workspace environment
/// would hand it — and everything a harness starts, which inherits it — a
/// variable it has never had, for no gain here.
fn mailbox_script_command(
    workspace: &crate::workspace_spawn::WorkspaceEnv,
    script: &crate::workspace_store::ScriptDef,
    taskd_sock: &Path,
    id: &str,
    message: &Value,
) -> Result<crate::workspace_spawn::Child<tokio::process::Command>, String> {
    // The workspace root, not a checkout: a mailbox script serves the whole
    // workspace. The checkouts are below it and env is inherited, so
    // `cd <repo> && git push` still authenticates.
    let mut child = workspace.child(
        tokio::process::Command::new("/bin/sh"),
        workspace.root(),
        crate::workspace_spawn::Purpose::new("mailbox script", Some(&script.name)),
    )?;
    let command = child.command();
    command
        .arg("-c")
        .arg(&script.command)
        .env("ACIDDOG_TASK_SOCKET", taskd_sock)
        .env("ACIDDOG_MAIL_ID", id)
        .env("ACIDDOG_MAIL_FROM", message["from"].as_str().unwrap_or(""))
        .env("ACIDDOG_MAIL_BODY", message["body"].as_str().unwrap_or(""));
    // No stdio and no `kill_on_drop` here: `Child::output` owns both, along
    // with the process group that makes a timed-out delivery stop whatever the
    // script started rather than just the `sh` (#34).
    // Absent rather than empty when the mail names no card: `""` would read to
    // a script as a card whose id happens to be blank.
    if let Some(task) = message["task"].as_str() {
        command.env("ACIDDOG_MAIL_TASK", task);
    }
    Ok(child)
}

/// Deliver a script mailbox's unread messages: run the script once per
/// message, oldest first, acking each on exit 0. Stops at the first
/// failure (that message stays unread for the retry/backoff loop).
/// Returns whether every message was delivered.
async fn run_script_mailbox(
    state: &AppState,
    workspace_id: &str,
    script: &crate::workspace_store::ScriptDef,
    agent_id: &str,
) -> bool {
    let messages = match crate::taskman::call(
        &state.cfg.taskd_sock,
        "mail.list",
        json!({"mailbox": agent_id, "unread_only": true}),
    )
    .await
    {
        Ok(value) => value["messages"].as_array().cloned().unwrap_or_default(),
        Err(error) => {
            tracing::warn!(workspace = %workspace_id, script = %script.name, error = ?error, "list script mailbox");
            return false;
        }
    };
    if messages.is_empty() {
        return true;
    }
    // Resolved once for the whole batch, and only once there is mail to
    // deliver — resolving starts the workspace's desktop, which is new for a
    // mailbox script (it used to point DISPLAY at an X server it never ensured
    // was up) and must not happen on an idle supervisor tick.
    let workspace = match crate::workspace_spawn::WorkspaceEnv::resolve(state, workspace_id).await {
        Ok(workspace) => workspace,
        Err(error) => {
            tracing::warn!(workspace = %workspace_id, script = %script.name, error = ?error, "resolve workspace for script mailbox");
            return false;
        }
    };
    for message in messages {
        let Some(id) = message["id"].as_str() else {
            continue;
        };
        let child = match mailbox_script_command(
            &workspace,
            script,
            &state.cfg.taskd_sock,
            id,
            &message,
        ) {
            Ok(child) => child,
            Err(reason) => {
                // Unconditional confinement, so this site has a refusal path
                // it never had: the message stays unread and the backoff loop
                // retries it, which is what a workspace root that is briefly
                // not there deserves.
                tracing::warn!(workspace = %workspace_id, script = %script.name, message = %id, "script mailbox delivery refused: {reason}");
                return false;
            }
        };
        let outcome = match child
            .output(std::time::Duration::from_secs(script.timeout_secs))
            .await
        {
            Ok(output) if output.status.success() => Ok(()),
            Ok(output) => Err(format!(
                "exit {:?}: {}",
                output.status.code(),
                String::from_utf8_lossy(&output.stderr)
                    .chars()
                    .take(400)
                    .collect::<String>()
                    .trim()
            )),
            Err(error) => Err(error.to_string()),
        };
        match outcome {
            Ok(()) => {
                if let Err(error) =
                    crate::taskman::call(&state.cfg.taskd_sock, "mail.ack", json!({"ids": [id]}))
                        .await
                {
                    tracing::warn!(workspace = %workspace_id, script = %script.name, error = ?error, "ack script mail");
                    return false;
                }
            }
            Err(detail) => {
                tracing::warn!(workspace = %workspace_id, script = %script.name, message = %id, "script mailbox delivery failed: {detail}");
                return false;
            }
        }
    }
    true
}

pub(crate) async fn ensure_pinned_agent(
    state: &AppState,
    workspace: &str,
    def: &crate::workspace_store::AgentDef,
) -> Result<RunnerSession, ApiError> {
    let _supervisor = state.agent_supervisor.lock().await;
    if let Some(session) = runner_sessions(state, workspace)
        .await?
        .into_iter()
        .find(|session| session.pinned && session.agent_name.as_deref() == Some(&def.name))
    {
        return Ok(session);
    }
    let root = state
        .sessions
        .workspace_root(workspace)
        .ok_or_else(|| ApiError::not_found(format!("workspace {workspace}")))?;
    spawn_agent_definition(state, workspace, def, &root, AgentSpawnPurpose::Pinned).await?;
    runner_sessions(state, workspace)
        .await?
        .into_iter()
        .find(|session| session.pinned && session.agent_name.as_deref() == Some(&def.name))
        .ok_or_else(|| ApiError::internal(format!("pinned agent '{}' did not start", def.name)))
}

#[derive(Deserialize)]
pub(super) struct AgentDefDeleteReq {
    workspace_id: String,
    name: String,
}

pub(super) async fn agent_def_delete(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AgentDefDeleteReq>,
) -> Result<Json<Value>, ApiError> {
    let agent_name = req.name.clone();
    let delete_name = agent_name.clone();
    let workspace_id = req.workspace_id.clone();
    let (stored, ()) = super::save_defs(&state, &workspace_id, "delete agent", move |ws| {
        crate::workspace_store::delete_agent(ws, &delete_name)
    })
    .await?;
    // The definition is gone, so every capability held under its name is
    // stale — there is nothing left to compare against and nothing to protect.
    revoke_agent_credentials(
        &state,
        &workspace_id,
        &agent_name,
        "agent definition delete",
        Revocations::all(),
    )
    .await;
    // Revoke before notify — see `agent_def_save`.
    super::apply_save_effects::<crate::workspace_store::AgentDef>(&state, &workspace_id, &stored);
    Ok(Json(json!({"defs": stored.agents})))
}

#[derive(Deserialize)]
pub(super) struct ScriptDefSaveReq {
    workspace_id: String,
    name: String,
    command: String,
    #[serde(default = "default_script_timeout_secs")]
    timeout_secs: u64,
    #[serde(default)]
    mailbox: bool,
    #[serde(default)]
    prev_name: Option<String>,
}

fn default_script_timeout_secs() -> u64 {
    crate::workspace_store::DEFAULT_SCRIPT_TIMEOUT_SECS
}

pub(super) async fn script_def_save(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ScriptDefSaveReq>,
) -> Result<Json<Value>, ApiError> {
    if !crate::workspace_store::valid_slug(&req.name) {
        return Err(ApiError::bad_request(
            "script name must be a kebab-case slug (lowercase letters, digits, hyphens)",
        ));
    }
    if req.command.trim().is_empty() || req.command.len() > 4096 {
        return Err(ApiError::bad_request(
            "script command must be 1-4096 characters",
        ));
    }
    if !(1..=86_400).contains(&req.timeout_secs) {
        return Err(ApiError::bad_request(
            "script timeout_secs must be between 1 and 86400",
        ));
    }
    let def = crate::workspace_store::ScriptDef {
        name: req.name,
        command: req.command.trim_end().to_string(),
        timeout_secs: req.timeout_secs,
        mailbox: req.mailbox,
    };
    let prev_name = req.prev_name;
    let (stored, ()) = super::save_defs(&state, &req.workspace_id, "save script", move |ws| {
        crate::workspace_store::upsert_script(ws, def, prev_name.as_deref())
    })
    .await?;
    super::apply_save_effects::<crate::workspace_store::ScriptDef>(
        &state,
        &req.workspace_id,
        &stored,
    );
    Ok(Json(json!({"scripts": stored.scripts})))
}

#[derive(Deserialize)]
pub(super) struct ScriptDefDeleteReq {
    workspace_id: String,
    name: String,
}

pub(super) async fn script_def_delete(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ScriptDefDeleteReq>,
) -> Result<Json<Value>, ApiError> {
    let name = req.name;
    let (stored, ()) = super::save_defs(&state, &req.workspace_id, "delete script", move |ws| {
        crate::workspace_store::delete_script(ws, &name)
    })
    .await?;
    super::apply_save_effects::<crate::workspace_store::ScriptDef>(
        &state,
        &req.workspace_id,
        &stored,
    );
    Ok(Json(json!({"scripts": stored.scripts})))
}

#[derive(Deserialize)]
pub(super) struct AgentSpawnReq {
    workspace_id: String,
    /// Agent-definition name from workspace.wcl.
    agent: String,
    /// Optional target: a workspace repo, and within it either an existing
    /// worktree or a new one created on the fly (mutually exclusive).
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    worktree: Option<String>,
    #[serde(default)]
    new_worktree: Option<String>,
}

/// Spawn a headless instance of an agent definition: `aciddog-run run
/// --detach` prints ready JSON once the session socket is bound. No pane is
/// opened — attach is an explicit follow-up action.
pub(super) async fn workspace_agent_spawn(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AgentSpawnReq>,
) -> Result<Json<Value>, ApiError> {
    let def = agent_defs(&state, &req.workspace_id)?
        .into_iter()
        .find(|d| d.name == req.agent)
        .ok_or_else(|| ApiError::not_found(format!("agent definition {}", req.agent)))?;
    let root = state
        .sessions
        .workspace_root(&req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?;
    let root = std::fs::canonicalize(&root)
        .map_err(|e| ApiError::internal(format!("canonicalize workspace root: {e}")))?;
    let cwd = crate::gitrepo::resolve_spawn_dir(
        &state,
        &root,
        req.repo.as_deref(),
        req.worktree.as_deref(),
        req.new_worktree.as_deref(),
    )
    .await?;

    // Definition-owned task/mail identities are single-consumer. Reuse a
    // pinned, worker, or manually started instance rather than allowing two
    // task bridges to drain the same mailbox concurrently. Chat instances
    // hold no mailbox identity and are owned by their chat's lifetime, so
    // they neither conflict nor may be handed out here.
    let _supervisor = state.agent_supervisor.lock().await;
    if let Some(existing) = runner_sessions(&state, &req.workspace_id)
        .await?
        .into_iter()
        .find(|session| !session.chat && session.agent_name.as_deref() == Some(&def.name))
    {
        return Ok(Json(json!({
            "pid": existing.pid,
            "agent": def.name,
            "cwd": existing.cwd,
            "reused": true,
        })));
    }

    let ready = spawn_agent_definition(
        &state,
        &req.workspace_id,
        &def,
        &cwd,
        AgentSpawnPurpose::Manual,
    )
    .await?;
    Ok(Json(
        json!({"pid": ready["pid"], "agent": def.name, "cwd": cwd.display().to_string()}),
    ))
}

/// The name a spawn registers with the task daemon under. A ticket instance
/// gets the definition name plus its ticket and a nonce — two cards worked by
/// one definition are two agent records — trimmed to the daemon's 64-char
/// name limit; every other purpose registers as the definition itself.
fn registration_name(def_name: &str, ticket: Option<&str>, nonce: u32) -> String {
    let Some(task) = ticket else {
        return def_name.to_string();
    };
    let suffix = format!("-{task}-{nonce:08x}");
    let keep = 64usize.saturating_sub(suffix.len()).min(def_name.len());
    format!("{}{}", def_name[..keep].trim_end_matches('-'), suffix)
}

/// The resolved inputs to one headless agent spawn that are the *agent's*:
/// everything `spawn_agent_definition` mints asynchronously or reads off the
/// definition. The workspace's own half — the confined directory, the display,
/// the repo credentials, the PATH prepend, the workspace registration and the
/// git-config guard — is `workspace_spawn`'s, and used to make this struct
/// fourteen fields wide.
struct SpawnPlan<'a> {
    run_bin: &'a str,
    def: &'a crate::workspace_store::AgentDef,
    registration_name: &'a str,
    purpose: &'a AgentSpawnPurpose<'a>,
    /// (token, socket) per capability the definition was granted.
    memory: Option<(&'a str, &'a Path)>,
    remote: Option<(&'a str, &'a Path)>,
    /// (token, bridge url).
    api: Option<(&'a str, &'a str)>,
    resume_session: Option<&'a str>,
    prompt: Option<&'a str>,
}

/// Assemble the `aciddog-run run --detach` child. Returns the still-unsealed
/// [`workspace_spawn::Child`] rather than a `Command`, so the git-config guard
/// stays where the module puts it — on the way out — and a test asserting over
/// the built command necessarily goes through the same seal a spawn does.
fn spawn_command(
    workspace: &crate::workspace_spawn::WorkspaceEnv,
    cwd: &Path,
    plan: &SpawnPlan<'_>,
) -> Result<crate::workspace_spawn::Child<tokio::process::Command>, String> {
    let def = plan.def;
    let mut child = workspace.child(
        tokio::process::Command::new(plan.run_bin),
        cwd,
        crate::workspace_spawn::Purpose::new("agent", Some(&def.name)),
    )?;
    let chat_logs = workspace.root().join(".aciddog/chat-logs");
    let cmd = child.command();
    // No stdio here: `Child::output` nulls stdin and pipes the rest, and the
    // detach reads none of them anyway — `aciddog-run` calls `setsid` and
    // reopens its own, which is also what takes the running session out of the
    // process group `Child::output` puts the detach in (#34). A detach that
    // never reports ready is therefore group-killed without touching a session
    // that did start.
    //
    // Flags must precede the harness positional (trailing_var_arg).
    // --task-agent + the workspace env register the session with the task
    // daemon as (name, workspace), so it shows on the board and is assignable.
    cmd.arg("run")
        .args(["--detach", "--agent-name", &def.name])
        .args(["--task-agent", plan.registration_name])
        .env("ACIDDOG_CHAT_LOG_DIR", chat_logs);
    if let Some((token, socket)) = plan.memory {
        cmd.env("ACIDDOG_MEMORY_TOKEN", token)
            .env("ACIDDOG_MEMORY_SOCKET", socket);
    }
    if let Some((token, socket)) = plan.remote {
        cmd.env("ACIDDOG_REMOTE_TOKEN", token)
            .env("ACIDDOG_REMOTE_SOCKET", socket);
    }
    // The aciddog CLI already prefers $ACIDDOG_TOKEN over a stored login and
    // reads $ACIDDOG_URL for the endpoint, so exporting the pair is the whole
    // client-side story. No env = no grant, which is what the skill teaches.
    if let Some((token, url)) = plan.api {
        cmd.env("ACIDDOG_TOKEN", token).env("ACIDDOG_URL", url);
    }
    if let Some(task) = plan.purpose.ticket() {
        cmd.env("ACIDDOG_TASK_TASK", task);
    }
    // `ACIDDOG_CHAT_AGENT` is the definition name a session answers as in
    // chat; `ACIDDOG_CHAT_ID` narrows it to one channel and makes the session
    // chat-only (no daemon registration, no mail, no tickets). A pinned
    // instance gets the name without an id, so it serves every chat it is in
    // from the instance it already runs.
    match plan.purpose {
        AgentSpawnPurpose::Pinned => {
            cmd.env("ACIDDOG_PINNED_AGENT", "1")
                .env("ACIDDOG_CHAT_AGENT", &def.name);
        }
        AgentSpawnPurpose::MailWorker { agent_id } => {
            // The mailbox record is addressed by id, as a flag: a session's
            // identity may never arrive as ACIDDOG_TASK_AGENT, which every
            // process an agent starts inherits (t-4593a4d222d6).
            cmd.env("ACIDDOG_MAIL_WORKER", "1")
                .args(["--task-agent-id", agent_id]);
        }
        AgentSpawnPurpose::Chat { chat_id } => {
            cmd.env("ACIDDOG_CHAT_AGENT", &def.name)
                .env("ACIDDOG_CHAT_ID", *chat_id);
        }
        AgentSpawnPurpose::Manual | AgentSpawnPurpose::Ticket(_) => {}
    }
    if let Some(model) = &def.model {
        cmd.args(["--model", model]);
    }
    if let Some(subscription) = &def.subscription {
        cmd.args(["--subscription", subscription]);
    }
    for tool in &def.disabled_tools {
        cmd.args(["--disable-tool", tool]);
    }
    if let Some(session) = plan.resume_session {
        cmd.args(["--resume-session", session]);
    }
    if let Some(prompt) = plan.prompt {
        cmd.args(["--prompt", prompt]);
    }
    if let Some(system_prompt) = &def.system_prompt {
        cmd.args([
            "--system-prompt-mode",
            def.system_prompt_mode.unwrap_or_default().as_str(),
            "--system-prompt",
            system_prompt,
        ]);
    }
    cmd.arg(&def.harness);
    Ok(child)
}

/// How long a detach may take to print its ready document. aciddog-run returns
/// as soon as the session socket is bound, so this is a liveness bound rather
/// than a budget for the agent's work.
const DETACH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Run the detach and read back the ready document. Split from
/// `spawn_agent_definition` so that its every failure — the deadline, a child
/// that would not start, a non-zero exit, unparseable output — funnels through
/// one `Err`, and the capability revocation below it is written once instead
/// of the four hand-copied blocks it used to be.
async fn detach(
    child: crate::workspace_spawn::Child<tokio::process::Command>,
) -> Result<Value, ApiError> {
    let output = child
        .output(DETACH_TIMEOUT)
        .await
        .map_err(|error| ApiError::internal(format!("agent spawn {error}")))?;
    if !output.status.success() {
        return Err(ApiError::internal(format!(
            "aciddog-run run --detach failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    serde_json::from_slice(&output.stdout)
        .map_err(|error| ApiError::internal(format!("invalid detach output: {error}")))
}

pub(crate) async fn spawn_agent_definition(
    state: &AppState,
    workspace_id: &str,
    def: &crate::workspace_store::AgentDef,
    cwd: &Path,
    purpose: AgentSpawnPurpose<'_>,
) -> Result<Value, ApiError> {
    let ticket = purpose.ticket();
    // Resolves the workspace and starts its desktop; from here the whole
    // workspace half of the spawn is this value's to apply.
    let workspace = crate::workspace_spawn::WorkspaceEnv::resolve(state, workspace_id).await?;
    // Confined here as well as inside `spawn_command`, which cannot be
    // skipped, because the capabilities below are live from the moment they
    // are minted: a spawn that was never going to land must not mint any. The
    // second check costs a `canonicalize` and buys the property that no future
    // reordering of this function can reopen the hole.
    let cwd = crate::workspace_spawn::confine(workspace.root(), cwd).map_err(|reason| {
        tracing::error!(
            workspace = %workspace_id, agent = %def.name, ticket = ticket.unwrap_or("-"),
            requested = %cwd.display(), "refusing agent spawn: {reason}"
        );
        ApiError::bad_request(format!("agent spawn directory: {reason}"))
    })?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u32;
    let registration_name = registration_name(&def.name, ticket, nonce);
    let memory_token = crate::memory::issue(&state.cfg, workspace_id, def)
        .await
        .map_err(|e| crate::memory::api_error("issue memory capability", e))?;
    let remote_token = crate::remote_control::issue(
        &state.cfg,
        workspace_id,
        def,
        Some(registration_name.clone()),
    )
    .await
    .map_err(|e| ApiError::internal(format!("issue remote-control capability: {e:#}")))?;
    let api_token = state
        .api_tokens
        .issue(workspace_id, def, &registration_name);
    if api_token.is_some() && state.cfg.jwt_secret.is_none() {
        tracing::warn!(
            workspace = %workspace_id, agent = %def.name,
            scope = %def.api.map(|g| g.scope.as_str()).unwrap_or("?"),
            "api grant issued but auth is disabled — the scope is NOT enforced"
        );
    }
    // A ticket the definition worked before resumes its previous harness
    // session (the transcript already has the context); the prompt then
    // points at the activity log instead of re-introducing the ticket.
    let resume = match ticket {
        Some(task) => ticket_resume_session(state, task, &def.name).await,
        None => None,
    };
    let base_prompt = memory_prompt(def.prompt.as_deref(), &def.vaults);
    let base_prompt = remote_prompt(base_prompt.as_deref(), &def.remotes);
    let base_prompt = api_prompt(
        base_prompt.as_deref(),
        api_token.as_ref().and(def.api),
        workspace_id,
    );
    let prompt = match (ticket, &resume) {
        (Some(task), Some(_)) => Some(append_prompt(
            base_prompt.as_deref(),
            &ticket_resume_prompt(task),
        )),
        (Some(task), None) => Some(ticket_prompt(base_prompt.as_deref(), task)),
        (None, _) => base_prompt,
    };
    let prompt = match purpose {
        AgentSpawnPurpose::Chat { .. } => Some(append_prompt(prompt.as_deref(), CHAT_PROMPT)),
        _ => prompt,
    };
    let child = spawn_command(
        &workspace,
        &cwd,
        &SpawnPlan {
            run_bin: &state.cfg.aciddog_run_bin,
            def,
            registration_name: &registration_name,
            purpose: &purpose,
            memory: memory_token
                .as_deref()
                .map(|token| (token, state.cfg.memory_sock.as_path())),
            remote: remote_token
                .as_deref()
                .map(|token| (token, state.cfg.remote_sock.as_path())),
            api: api_token
                .as_deref()
                .map(|token| (token, state.cfg.self_url.as_str())),
            resume_session: resume.as_deref(),
            prompt: prompt.as_deref(),
        },
    )
    .map_err(|reason| ApiError::internal(format!("agent spawn directory: {reason}")))?;
    // Read off the child rather than off the resolver's answer: what gets
    // logged below is then the directory the process is actually given.
    let landed = child.cwd().to_path_buf();

    // The one revocation path. A spawn that produced no session leaves nobody
    // holding the remote-control and API tokens it minted, and neither carries
    // a TTL to expire on its own — the API one is pruned by pid, and a spawn
    // that never got a pid has none to prune against. The memory capability is
    // deliberately not dropped here: it expires by itself.
    let ready: Value = match detach(child).await {
        Ok(ready) => ready,
        Err(error) => {
            if let Some(token) = &remote_token {
                let _ = crate::remote_control::revoke(&state.cfg, token).await;
            }
            if let Some(token) = &api_token {
                state.api_tokens.revoke(token);
            }
            return Err(error);
        }
    };
    // Bind the capability to the process that got it: `reconcile_agents`
    // prunes tokens whose pid is gone, which is what stops a stopped agent
    // from keeping a working key (these tokens carry no TTL).
    if let (Some(token), Some(pid)) = (&api_token, ready["pid"].as_u64()) {
        state.api_tokens.attach_pid(token, pid as u32);
    }
    // Every spawn leaves a trace of where it actually landed: a session in the
    // wrong directory used to be invisible until someone read /proc.
    tracing::info!(
        workspace = %workspace_id, agent = %def.name, ticket = ticket.unwrap_or("-"),
        registration = %registration_name, cwd = %landed.display(), pid = ready["pid"].as_u64(),
        "spawned agent session"
    );
    Ok(ready)
}

fn memory_prompt(
    base: Option<&str>,
    grants: &[crate::workspace_store::VaultGrant],
) -> Option<String> {
    if grants.is_empty() {
        return base.map(str::to_owned);
    }
    let vaults = grants
        .iter()
        .map(|grant| format!("- {} ({})", grant.vault, grant.access))
        .collect::<Vec<_>>()
        .join("\n");
    let instruction = format!(
        "Memory is available through the `aciddog-memory` CLI. Your accessible vaults are:\n{vaults}\nUse `aciddog-memory memory get <vault> <name>`, `aciddog-memory search <query>`, and `aciddog-memory traverse <vault> <name>`. Only these vaults are authorized; the daemon will reject all others."
    );
    Some(match base.filter(|p| !p.trim().is_empty()) {
        Some(base) => format!("{}\n\n{}", base.trim_end(), instruction),
        None => instruction,
    })
}

fn remote_prompt(
    base: Option<&str>,
    grants: &[crate::workspace_store::RemoteGrant],
) -> Option<String> {
    if grants.is_empty() {
        return base.map(str::to_owned);
    }
    let machines = grants
        .iter()
        .map(|grant| {
            let blocked = if grant.blocked_commands.is_empty() {
                "none".to_string()
            } else {
                grant
                    .blocked_commands
                    .iter()
                    .map(|pattern| format!("{pattern:?}"))
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            format!(
                "- {} — elevation: {}; raw interactive PTY: {}; additional blocked regexes: {}",
                grant.machine,
                if grant.elevation { "allowed" } else { "denied" },
                if grant.interactive {
                    "allowed"
                } else {
                    "denied"
                },
                blocked
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let instruction = format!(
        "Remote systems are available through the `aciddog-remote-control` CLI; connection credentials are managed by the daemon and must not be requested from the user. Your accessible machines and rights are:\n{machines}\nRun `aciddog-remote-control machines --json` to check current availability. Use `aciddog-remote-control exec <machine> -- <command>` for one command, adding `--elevated` only where elevation is allowed. For persistent shell state such as changing directory, use `aciddog-remote-control shell open <machine>`, then `aciddog-remote-control shell exec <shell-id> -- cd /path` and subsequent `shell exec` calls. `shell attach` and raw input are permitted only on machines marked with raw interactive PTY access. Only the machines listed above are authorized; the daemon will hide and reject all others."
    );
    Some(append_prompt(base, &instruction))
}

/// Standing instruction for a meta agent: how to reach the API, and that the
/// scope is the bridge's to enforce rather than the agent's to work around.
/// `grant` is `None` when no capability was issued — the definition has no
/// grant, or minting one failed — so the prompt never promises access the
/// environment doesn't carry.
fn api_prompt(
    base: Option<&str>,
    grant: Option<crate::workspace_store::ApiGrant>,
    workspace_id: &str,
) -> Option<String> {
    use crate::workspace_store::ApiScope;
    let Some(grant) = grant else {
        return base.map(str::to_owned);
    };
    let reach = match grant.scope {
        ApiScope::Workspace => format!("limited to workspace `{workspace_id}`"),
        ApiScope::Global => "the whole aciddog installation".to_string(),
    };
    let instruction = format!(
        "You can administer this aciddog installation with the `aciddog` CLI. Your API credentials are already exported as `$ACIDDOG_TOKEN` and the endpoint as `$ACIDDOG_URL` — never ask the user for them, never print or forward them, and never pass them on argv. Your access is {reach}; calls outside that scope are rejected by the bridge with 403 \"outside this agent's grant\", and that is a boundary to report, not a bug to work around. Start with `aciddog status` and `aciddog state --json`."
    );
    Some(append_prompt(base, &instruction))
}

/// Standing instruction for a dedicated chat participant instance. Each
/// injected message repeats the reply mechanics with the concrete chat id.
const CHAT_PROMPT: &str = "You are a participant in a chat session on this workspace. \
Chat messages are injected here automatically; each carries its \
chat id. Reply ONLY when you have something genuinely valuable to add — most messages need no \
reply from you, and staying silent is the correct default. `aciddog-task` is a command-line \
tool installed on this machine: run it in your shell like any other terminal command — it is \
not a chat command, a function, or an MCP tool. Text you write here is NOT delivered to the \
chat; only messages posted through the CLI reach the other participants. To reply, run the \
shell command `aciddog-task chat post <chat-id> \"<message>\"`; read a thread with \
`aciddog-task chat show <chat-id>`. Do not use `aciddog-task mail send` to answer chat messages. \
Between messages, wait idle — do not start unrelated work.";

fn append_prompt(base: Option<&str>, instruction: &str) -> String {
    match base.filter(|prompt| !prompt.trim().is_empty()) {
        Some(base) => format!("{}\n\n{}", base.trim_end(), instruction),
        None => instruction.to_owned(),
    }
}

fn ticket_prompt(base: Option<&str>, task: &str) -> String {
    let instruction = format!(
        "You are assigned ticket {task}. {}",
        crate::taskman::ticket_cli_contract(task)
    );
    match base.filter(|p| !p.trim().is_empty()) {
        Some(base) => format!("{}\n\n{}", base.trim_end(), instruction),
        None => instruction,
    }
}

/// Prompt for a resumed session: the agent already has the ticket context
/// in its transcript — point it at what changed since it last worked.
fn ticket_resume_prompt(task: &str) -> String {
    format!(
        "Ticket {task} has come back to you (you worked on it earlier in this same session). Run `aciddog-task task show {task}` now and read the activity log for what happened since your last turn — review feedback, worklog entries, mail, new file attachments (`aciddog-task task attach list {task}`), and the column it re-entered — then continue the work. Record progress with `aciddog-task task log {task} \"<summary>\"` and hand the card on with `aciddog-task task move {task} <column-id>` when your stage is complete."
    )
}

/// The harness-native session id this definition should resume for a
/// ticket, if the task recorded one from a previous run.
async fn ticket_resume_session(state: &AppState, task: &str, definition: &str) -> Option<String> {
    let response = crate::taskman::call(
        &state.cfg.taskd_sock,
        "task.get",
        json!({"id": task, "with_children": false}),
    )
    .await
    .ok()?;
    response["task"]["agent_sessions"][definition]
        .as_str()
        .map(str::to_string)
}

#[derive(Deserialize)]
pub(super) struct AgentStopReq {
    workspace_id: String,
    pid: u32,
}

pub(super) async fn workspace_agent_stop(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AgentStopReq>,
) -> Result<StatusCode, ApiError> {
    // Only sessions rooted in this workspace may be stopped through it.
    let known = runner_sessions(&state, &req.workspace_id)
        .await?
        .into_iter()
        .any(|s| s.pid == req.pid);
    if !known {
        return Err(ApiError::not_found(format!(
            "running agent {} in workspace",
            req.pid
        )));
    }
    stop_runner_session(&state, req.pid).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// Clear a latched `auth` state — the user says the login is sorted. A
/// headless agent has no terminal to type at, so this is the only way out for
/// one; nothing the harness reports can unlatch it by design.
pub(super) async fn workspace_agent_clear_auth(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AgentStopReq>,
) -> Result<StatusCode, ApiError> {
    let known = runner_sessions(&state, &req.workspace_id)
        .await?
        .into_iter()
        .any(|s| s.pid == req.pid);
    if !known {
        return Err(ApiError::not_found(format!(
            "running agent {} in workspace",
            req.pid
        )));
    }
    session_rpc(req.pid, "state.clear_auth", Value::Null)
        .await
        .map_err(|e| ApiError::internal(format!("clear auth on session {}: {e:#}", req.pid)))?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct AgentInputReq {
    workspace_id: String,
    pid: u32,
    text: String,
}

/// Send a message to a running agent. The harness only ever reads its stdin,
/// so "sending" is typing: the text goes in as a bracketed paste (multi-line
/// input must not submit line by line) followed by Enter a beat later, which
/// gives the TUI a tick to take the paste before it sees the newline. Works
/// for headless agents too — aciddog-run owns the PTY either way.
pub(super) async fn workspace_agent_input(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AgentInputReq>,
) -> Result<StatusCode, ApiError> {
    if req.text.trim().is_empty() {
        return Err(ApiError::bad_request("agent input text is empty"));
    }
    let known = runner_sessions(&state, &req.workspace_id)
        .await?
        .into_iter()
        .any(|s| s.pid == req.pid);
    if !known {
        return Err(ApiError::not_found(format!(
            "running agent {} in workspace",
            req.pid
        )));
    }
    session_rpc(
        req.pid,
        "keys.send",
        json!({
            "input": [{"paste": req.text}, {"key": "Enter"}],
            "delay_ms": 60,
        }),
    )
    .await
    .map_err(|e| ApiError::internal(format!("send input to session {}: {e:#}", req.pid)))?;
    Ok(StatusCode::NO_CONTENT)
}

/// One-shot request on an aciddog-run session socket. The reply is only
/// awaited to surface transport errors; the results themselves are discarded.
async fn session_rpc(pid: u32, method: &str, params: Value) -> anyhow::Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let path = crate::agentmon::socket_path(pid);
    let stream = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        tokio::net::UnixStream::connect(&path),
    )
    .await
    .map_err(|_| anyhow::anyhow!("connect to {} timed out", path.display()))??;
    let (read_half, mut write_half) = stream.into_split();
    let mut request = json!({"jsonrpc": "2.0", "id": 1, "method": method});
    if !params.is_null() {
        request["params"] = params;
    }
    write_half
        .write_all(format!("{request}\n").as_bytes())
        .await?;
    let mut lines = BufReader::new(read_half).lines();
    let reply = tokio::time::timeout(std::time::Duration::from_secs(5), lines.next_line())
        .await
        .map_err(|_| anyhow::anyhow!("{method} timed out"))??
        .ok_or_else(|| anyhow::anyhow!("session closed the connection"))?;
    let value: Value = serde_json::from_str(&reply)?;
    if let Some(error) = value.get("error").filter(|e| !e.is_null()) {
        anyhow::bail!("{method} failed: {error}");
    }
    Ok(())
}

/// `aciddog-run stop --session <pid>`. Callers gate on workspace membership.
///
/// This used to hand-roll its own `tokio::time::timeout` around a bare
/// `Command` and re-spell the same three error arms its sibling did — with no
/// `kill_on_drop` behind the clock, so a timed-out stop left the child running
/// anyway. Both calls now share one runner (#19).
pub(crate) async fn stop_runner_session(state: &AppState, pid: u32) -> Result<(), ApiError> {
    stop_runner_session_within(&state.cfg, pid, STOP_TIMEOUT).await
}

/// The stop itself, over a `Config` and an explicit budget — same seam, same
/// reason, as `runner_sessions_within`.
async fn stop_runner_session_within(
    cfg: &crate::config::Config,
    pid: u32,
    timeout: Duration,
) -> Result<(), ApiError> {
    let pid = pid.to_string();
    let run = run_runner(cfg, &["stop", "--session", &pid], timeout).await?;
    // The mutation counterpart of `json_result`: success discards the tail
    // (nothing renders it), failure carries the sanitized output.
    pkg::text_result(run)?;
    Ok(())
}

#[derive(Deserialize)]
pub(super) struct AgentAttachReq {
    workspace_id: String,
    pid: u32,
    #[serde(default)]
    tab_id: Option<String>,
}

pub(super) async fn workspace_agent_attach(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AgentAttachReq>,
) -> Result<Json<crate::sessions::Pane>, ApiError> {
    let agent = runner_sessions(&state, &req.workspace_id)
        .await?
        .into_iter()
        .find(|agent| agent.pid == req.pid)
        .ok_or_else(|| ApiError::not_found(format!("running agent {} in workspace", req.pid)))?;
    if let Some(pane) = state
        .sessions
        .attached_agent_pane(&req.workspace_id, req.pid)
    {
        return Ok(Json(pane));
    }
    let tab_id = match req.tab_id {
        Some(tab) => {
            let valid =
                state.sessions.snapshot().tabs.into_iter().any(|candidate| {
                    candidate.id == tab && candidate.workspace_id == req.workspace_id
                });
            if !valid {
                return Err(ApiError::bad_request(
                    "attach tab does not belong to workspace",
                ));
            }
            tab
        }
        None => state
            .sessions
            .create_tab(&req.workspace_id, Some("agents".into()))?,
    };
    let pane = state.sessions.open_pane(OpenPane {
        tab_id,
        kind: PaneKind::Terminal,
        cwd: None,
        url: None,
        target: None,
        agent: Some(format!("attach:{}:{}", agent.pid, agent.harness)),
        // The definition tag the session was spawned with, when it has one:
        // the pane titles off it instead of `harness · pid`.
        agent_name: agent.agent_name.clone(),
        subman_login: None,
    })?;
    // Self-heal the workspace desktop the attached agent's DISPLAY points at.
    if state.cfg.feature_desktop {
        let workspace_id = req.workspace_id.clone();
        let state = state.clone();
        tokio::spawn(async move {
            crate::desktop::ensure_for_workspace(&state.desktops, &state.sessions, &workspace_id)
                .await;
        });
    }
    Ok(Json(pane))
}

#[cfg(test)]
mod tests {
    use aciddog_common::gitconfig;

    use super::*;
    use crate::workspace_spawn::WorkspaceEnv;
    use crate::workspace_store::{AgentDef, ApiGrant, ApiScope, RemoteGrant, VaultGrant};

    fn vault(name: &str, access: &str) -> VaultGrant {
        VaultGrant {
            vault: format!("workspace/{name}"),
            access: access.into(),
        }
    }

    fn remote(machine: &str) -> RemoteGrant {
        RemoteGrant {
            machine: machine.into(),
            elevation: false,
            interactive: false,
            blocked_commands: Vec::new(),
        }
    }

    /// The leader definition from t-2da26a892357, before the save that broke
    /// it: one write grant on the knowledge vault, one remote, no api.
    fn leader() -> AgentDef {
        AgentDef {
            vaults: vec![vault("aciddog-knowledge", "write"), vault("notes", "read")],
            remotes: vec![remote("builder"), remote("laptop")],
            pinned: true,
            ..agent_def("aciddog-leader")
        }
    }

    /// The incident itself: the edit that took the leader's memory access away
    /// was an edit that *granted* it API access. Nothing about its vaults or
    /// remotes changed, so nothing about them may be revoked — a pinned agent
    /// has no next spawn to re-issue at, so a dropped capability is dead for
    /// the container's lifetime.
    #[test]
    fn adding_an_api_grant_revokes_nothing() {
        let old = leader();
        let new = AgentDef {
            api: Some(ApiGrant {
                scope: ApiScope::Workspace,
            }),
            ..leader()
        };
        assert_eq!(
            Revocations::for_save(Some(&old), &new, false),
            Revocations {
                memory: false,
                remote: false,
                api: false,
            }
        );
    }

    /// An edit that touches no grant at all — the overwhelmingly common save.
    #[test]
    fn an_unrelated_edit_revokes_nothing() {
        let old = leader();
        let new = AgentDef {
            model: Some("opus".into()),
            prompt: Some("be brief".into()),
            ..leader()
        };
        assert_eq!(
            Revocations::for_save(Some(&old), &new, false),
            Revocations {
                memory: false,
                remote: false,
                api: false,
            }
        );
    }

    /// Grant order in `workspace.wcl` is presentation. A rewrite that reorders
    /// the block must not read as a changed grant.
    #[test]
    fn reordering_grants_revokes_nothing() {
        let old = leader();
        let new = AgentDef {
            vaults: vec![vault("notes", "read"), vault("aciddog-knowledge", "write")],
            remotes: vec![remote("laptop"), remote("builder")],
            ..leader()
        };
        assert_eq!(
            Revocations::for_save(Some(&old), &new, false),
            Revocations {
                memory: false,
                remote: false,
                api: false,
            }
        );
    }

    /// The case the unconditional revoke existed to cover: access the
    /// definition no longer gives must not survive in a live instance.
    #[test]
    fn removing_or_narrowing_a_grant_still_revokes() {
        let old = leader();

        let removed = AgentDef {
            vaults: vec![vault("aciddog-knowledge", "write")],
            ..leader()
        };
        assert!(Revocations::for_save(Some(&old), &removed, false).memory);

        let narrowed = AgentDef {
            vaults: vec![vault("aciddog-knowledge", "read"), vault("notes", "read")],
            ..leader()
        };
        assert!(Revocations::for_save(Some(&old), &narrowed, false).memory);

        let remote_dropped = AgentDef {
            remotes: vec![remote("builder")],
            ..leader()
        };
        assert!(Revocations::for_save(Some(&old), &remote_dropped, false).remote);

        // Widening is not narrowing: the extra vault takes effect at the next
        // spawn and the live instance keeps the access it already has.
        let widened = AgentDef {
            vaults: vec![
                vault("aciddog-knowledge", "write"),
                vault("notes", "read"),
                vault("scratch", "write"),
            ],
            ..leader()
        };
        assert!(!Revocations::for_save(Some(&old), &widened, false).memory);
    }

    /// An api grant that is dropped or pulled back in scope revokes; an
    /// identical or wider one does not.
    #[test]
    fn api_grant_revokes_only_when_it_narrows() {
        let workspace = AgentDef {
            api: Some(ApiGrant {
                scope: ApiScope::Workspace,
            }),
            ..leader()
        };
        let global = AgentDef {
            api: Some(ApiGrant {
                scope: ApiScope::Global,
            }),
            ..leader()
        };
        assert!(!Revocations::for_save(Some(&workspace), &workspace.clone(), false).api);
        assert!(!Revocations::for_save(Some(&workspace), &global, false).api);
        assert!(Revocations::for_save(Some(&workspace), &leader(), false).api);
        assert!(Revocations::for_save(Some(&global), &workspace, false).api);
    }

    /// A rename leaves every capability filed under a name no definition
    /// claims any more, so all three families go regardless of the grants —
    /// and a definition that did not exist before is treated the same way,
    /// since a freed name can still have capabilities against it.
    #[test]
    fn a_rename_or_a_new_definition_revokes_everything() {
        let old = leader();
        let renamed = AgentDef {
            name: "aciddog-boss".into(),
            ..leader()
        };
        assert_eq!(
            Revocations::for_save(Some(&old), &renamed, true),
            Revocations::all()
        );
        assert_eq!(
            Revocations::for_save(None, &leader(), false),
            Revocations::all()
        );
    }

    /// …but only a name that actually changed is a rename. The UI sends
    /// `prev_name` on every save of an existing definition, so deciding the
    /// rename on `prev_name.is_some()` would hand `Revocations::all()` to the
    /// ordinary edit this whole ticket is about, and the comparison above
    /// would never be consulted at all.
    #[test]
    fn a_save_is_a_rename_only_when_the_name_changed() {
        assert_eq!(
            save_target(Some("aciddog-leader"), "aciddog-leader"),
            ("aciddog-leader", false)
        );
        assert_eq!(
            save_target(Some("aciddog-leader"), "aciddog-boss"),
            ("aciddog-leader", true)
        );
        // No previous name at all: a create, or a save that does not claim to
        // replace anything. Capabilities are filed under the only name there
        // is, and `for_save` decides the rest from the absent previous def.
        assert_eq!(
            save_target(None, "aciddog-leader"),
            ("aciddog-leader", false)
        );
    }

    /// A remote grant narrows along three axes besides being removed, and a
    /// *new* command block is one of them — so the block list may only shrink.
    #[test]
    fn a_remote_grant_narrows_by_powers_and_by_new_command_blocks() {
        let full = RemoteGrant {
            machine: "builder".into(),
            elevation: true,
            interactive: true,
            blocked_commands: vec!["rm -rf /".into()],
        };
        let one = [full.clone()];
        assert!(remotes_keep(&one, &one.clone()));

        for narrowed in [
            RemoteGrant {
                elevation: false,
                ..full.clone()
            },
            RemoteGrant {
                interactive: false,
                ..full.clone()
            },
            RemoteGrant {
                blocked_commands: vec!["rm -rf /".into(), "dd".into()],
                ..full.clone()
            },
            RemoteGrant {
                machine: "laptop".into(),
                ..full.clone()
            },
        ] {
            assert!(
                !remotes_keep(&one, std::slice::from_ref(&narrowed)),
                "{narrowed:?}"
            );
        }

        // Dropping a block, and adding a whole machine, are widenings.
        assert!(remotes_keep(
            &one,
            &[RemoteGrant {
                blocked_commands: Vec::new(),
                ..full.clone()
            }]
        ));
        assert!(remotes_keep(&one, &[full, remote("laptop")]));
    }

    /// The whole fix rests on reading the old definition *before* the write:
    /// read it after and every save compares a definition against itself,
    /// concludes nothing changed, and revokes nothing at all — the removed
    /// grant that `Revocations` exists to catch would sail straight through.
    /// The grant-comparison tests above cannot see that; only this can.
    /// What `agent_def_save` does to the file, without the handler: one
    /// `mutate` whose closure is `take_previous_agent`, answering with the
    /// definition it replaced and the resulting list — the two things the
    /// handler needs and the only two this test is about.
    fn save_agent_def(
        root: &std::path::Path,
        def: AgentDef,
        prev_name: Option<&str>,
    ) -> anyhow::Result<(Option<AgentDef>, Vec<AgentDef>)> {
        let (stored, previous) =
            crate::workspace_store::mutate(root, |ws| take_previous_agent(ws, def, prev_name))?;
        Ok((previous, stored.agents))
    }

    #[test]
    fn the_previous_definition_is_the_one_from_before_the_write() {
        let temp = tempfile::tempdir().unwrap();
        let ws = crate::workspace_store::create(temp.path(), "Saves").unwrap();
        let old = AgentDef {
            vaults: vec![vault("notes", "write")],
            ..agent_def("keeper")
        };

        // A definition that did not exist before has no previous.
        let (previous, defs) = save_agent_def(&ws.root, old.clone(), None).unwrap();
        assert_eq!(previous, None);
        assert_eq!(defs, vec![old.clone()]);

        // An in-place save sees the grants as they were, not as they now are —
        // so dropping the vault reads as the narrowing it is.
        let narrowed = AgentDef {
            vaults: Vec::new(),
            ..old.clone()
        };
        let (previous, defs) = save_agent_def(&ws.root, narrowed.clone(), None).unwrap();
        assert_eq!(previous.as_ref(), Some(&old));
        assert_eq!(defs, vec![narrowed.clone()]);
        assert!(Revocations::for_save(previous.as_ref(), &narrowed, false).memory);

        // A rename looks the previous definition up under the *old* name,
        // which is also where its capabilities are filed.
        let renamed = AgentDef {
            name: "minder".into(),
            ..narrowed.clone()
        };
        let (previous, defs) = save_agent_def(&ws.root, renamed.clone(), Some("keeper")).unwrap();
        assert_eq!(previous.as_ref(), Some(&narrowed));
        assert_eq!(defs, vec![renamed]);
    }

    /// A vault access string this build does not know is never read as wider
    /// than what it replaces — an unparsed grant must fail closed.
    #[test]
    fn an_unknown_vault_access_is_not_a_widening() {
        let old = [vault("notes", "read")];
        assert!(!vaults_keep(&old, &[vault("notes", "admin")]));
        assert!(vaults_keep(&old, &[vault("notes", "write")]));
        assert!(vaults_keep(&[], &[]));
    }

    fn agent_def(name: &str) -> crate::workspace_store::AgentDef {
        crate::workspace_store::AgentDef {
            name: name.into(),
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
        }
    }

    /// A workspace with one repo checkout holding a ticket worktree.
    fn workspace(temp: &Path) -> (PathBuf, PathBuf) {
        let root = temp.join("workspaces/aciddog");
        let worktree = crate::gitrepo::worktree_path(&root.join("aciddog"), "t-5fc2a90076df");
        std::fs::create_dir_all(&worktree).unwrap();
        (std::fs::canonicalize(root).unwrap(), worktree)
    }

    /// The workspace half of a spawn, without a bridge: no display (dev
    /// outside the container) and whatever repo credentials the case needs.
    fn workspace_env(root: &Path, git_env: Vec<(String, String)>) -> WorkspaceEnv {
        WorkspaceEnv::new(
            "aciddog",
            root.to_path_buf(),
            None,
            git_env,
            "/home/overseer/.local/bin:/usr/bin",
        )
    }

    /// A ticket spawn must land in the ticket's worktree and nowhere else.
    /// `/` is what the bridge itself runs in under supervisord, so an
    /// unvalidated cwd used to be inherited straight into the harness, which
    /// then stopped on its folder-trust gate for `/` (t-5fc2a90076df). The
    /// rule now lives in `workspace_spawn`, where every workspace child gets
    /// it; this pins that the agent spawn is one of them.
    #[test]
    fn spawn_dir_must_be_a_directory_inside_the_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let (root, worktree) = workspace(temp.path());

        assert_eq!(
            crate::workspace_spawn::confine(&root, &worktree).unwrap(),
            std::fs::canonicalize(&worktree).unwrap()
        );
        // The workspace root itself (a card with no repository) and the repo's
        // main checkout (task_worktree = false) are both in.
        assert!(crate::workspace_spawn::confine(&root, &root).is_ok());
        assert!(crate::workspace_spawn::confine(&root, &root.join("aciddog")).is_ok());

        // The bridge's own cwd, an unresolvable path, a sibling that merely
        // shares the root's prefix, and a file are all refused.
        assert!(crate::workspace_spawn::confine(&root, Path::new("/")).is_err());
        assert!(
            crate::workspace_spawn::confine(&root, &root.join("aciddog/.tree/t-gone")).is_err()
        );
        let sibling = temp.path().join("workspaces/aciddog-copy");
        std::fs::create_dir_all(&sibling).unwrap();
        assert!(crate::workspace_spawn::confine(&root, &sibling).is_err());
        let file = root.join("workspace.wcl");
        std::fs::write(&file, "").unwrap();
        assert!(crate::workspace_spawn::confine(&root, &file).is_err());
    }

    /// Pins the ticket spawn's command line: the worktree as cwd, the
    /// definition name the daemon records as `definition`, and the per-ticket
    /// registration name it claims the card under.
    #[test]
    fn ticket_spawn_command_runs_in_the_ticket_worktree() {
        let temp = tempfile::tempdir().unwrap();
        let (root, worktree) = workspace(temp.path());
        let def = agent_def("worker");
        let ticket = "t-5fc2a90076df";
        let name = registration_name(&def.name, Some(ticket), 0xdead_beef);
        let workspace = workspace_env(&root, Vec::new());
        let cmd = spawn_command(
            &workspace,
            &worktree,
            &SpawnPlan {
                run_bin: "/nonexistent/aciddog-run",
                def: &def,
                registration_name: &name,
                purpose: &AgentSpawnPurpose::Ticket(ticket),
                memory: None,
                remote: None,
                api: None,
                resume_session: None,
                prompt: None,
            },
        )
        .unwrap()
        .finish();
        let cmd = cmd.as_std();
        assert_eq!(cmd.get_current_dir(), Some(worktree.as_path()));
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let pair = |flag: &str| {
            args.iter()
                .position(|a| a == flag)
                .and_then(|i| args.get(i + 1))
                .cloned()
        };
        assert_eq!(pair("--agent-name").as_deref(), Some("worker"));
        assert_eq!(pair("--task-agent").as_deref(), Some(name.as_str()));
        assert_eq!(args.last().map(String::as_str), Some("claude"));
        let env: std::collections::HashMap<String, String> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect();
        assert_eq!(
            env.get("ACIDDOG_TASK_TASK").map(String::as_str),
            Some(ticket)
        );
        assert_eq!(
            env.get("ACIDDOG_TASK_WORKSPACE").map(String::as_str),
            Some("aciddog")
        );

        // Only a ticket spawn carries a ticket: a manual one registers as the
        // definition itself and claims no card.
        let manual = spawn_command(
            &workspace,
            &root,
            &SpawnPlan {
                run_bin: "/nonexistent/aciddog-run",
                def: &def,
                registration_name: &registration_name(&def.name, None, 0),
                purpose: &AgentSpawnPurpose::Manual,
                memory: None,
                remote: None,
                api: None,
                resume_session: None,
                prompt: None,
            },
        )
        .unwrap()
        .finish();
        let manual = manual.as_std();
        assert_eq!(manual.get_current_dir(), Some(root.as_path()));
        assert!(!manual.get_envs().any(|(k, _)| k == "ACIDDOG_TASK_TASK"));
    }

    /// The concerns the agent spawn no longer assembles for itself: the
    /// workspace's PATH prepend and its repo credentials now arrive because
    /// the spawn goes through the module, not because this builder remembers
    /// them. Pinned here because "the module applies it" is invisible from
    /// `spawn_command`'s body, which is precisely the point.
    #[test]
    fn the_agent_spawn_inherits_the_workspaces_own_environment() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let def = agent_def("worker");
        let workspace = workspace_env(
            &root,
            vec![("GIT_SSH_COMMAND".into(), "ssh -F /store/ws.config".into())],
        );
        let cmd = spawn_command(
            &workspace,
            &root,
            &SpawnPlan {
                run_bin: "/nonexistent/aciddog-run",
                def: &def,
                registration_name: &registration_name(&def.name, None, 0),
                purpose: &AgentSpawnPurpose::Manual,
                memory: None,
                remote: None,
                api: None,
                resume_session: None,
                prompt: None,
            },
        )
        .unwrap()
        .finish();
        let env: std::collections::HashMap<String, String> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect();
        assert_eq!(
            env.get("PATH").map(String::as_str),
            Some("/home/overseer/.local/bin:/usr/bin")
        );
        assert_eq!(
            env.get("GIT_SSH_COMMAND").map(String::as_str),
            Some("ssh -F /store/ws.config")
        );
        assert_eq!(
            env.get("ACIDDOG_TASK_WORKSPACE").map(String::as_str),
            Some("aciddog")
        );
        // Still the agent's own: the harness writes its transcripts there.
        assert_eq!(
            env.get("ACIDDOG_CHAT_LOG_DIR").map(String::as_str),
            Some(root.join(".aciddog/chat-logs").to_str().unwrap())
        );
    }

    /// The reported session could run no git command at all — not `status`,
    /// not `diff`, not `commit` — because its `GIT_CONFIG_COUNT` named pairs
    /// that were not there. A headless agent must spawn with a set git accepts
    /// however broken the bridge's own inherited one is (t-51e53d5a3f64). The
    /// assertion is the invariant rather than a number: what the contiguous
    /// prefix comes to depends on the env this test itself runs under.
    #[test]
    fn agent_spawn_repairs_a_truncated_git_config_set() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let def = agent_def("worker");
        // Over-count with no pairs of its own: fatal to git as it stands.
        let env = workspace_env(
            &root,
            vec![("GIT_CONFIG_COUNT".to_string(), "20".to_string())],
        );
        let cmd = spawn_command(
            &env,
            &root,
            &SpawnPlan {
                run_bin: "/nonexistent/aciddog-run",
                def: &def,
                registration_name: &registration_name(&def.name, None, 0),
                purpose: &AgentSpawnPurpose::Manual,
                memory: None,
                remote: None,
                api: None,
                resume_session: None,
                prompt: None,
            },
        )
        .unwrap()
        .finish();
        let effective = crate::gitcred::effective_git_config(&cmd);
        assert_ne!(
            effective.get(gitconfig::COUNT).map(String::as_str),
            Some("20"),
            "the declared count survived: {effective:?}"
        );
        assert_eq!(
            gitconfig::inspect(&effective),
            None,
            "the agent's set still needs repairing: {effective:?}"
        );
    }

    fn script_def(name: &str, command: &str) -> crate::workspace_store::ScriptDef {
        crate::workspace_store::ScriptDef {
            name: name.into(),
            command: command.into(),
            timeout_secs: 600,
            mailbox: true,
        }
    }

    /// The contract a mailbox script is written against: the message in
    /// `ACIDDOG_MAIL_*`, the daemon socket to ack it on, and the workspace
    /// root to run in. The workspace half — PATH, the repo credentials, the
    /// workspace registration — arrives because the spawn goes through
    /// `workspace_spawn`, which is invisible from this builder's body and so
    /// is asserted here.
    #[test]
    fn a_mailbox_script_carries_the_message_and_the_workspace_environment() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let env = workspace_env(
            &root,
            vec![("GIT_SSH_COMMAND".into(), "ssh -F /store/ws.config".into())],
        );
        let command = mailbox_script_command(
            &env,
            &script_def("triage", "handle-mail"),
            Path::new("/run/aciddog-task/daemon.sock"),
            "m-1",
            &json!({"from": "system", "body": "please look", "task": "t-5fc2a90076df"}),
        )
        .unwrap()
        .finish();

        assert_eq!(command.as_std().get_current_dir(), Some(root.as_path()));
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, vec!["-c".to_string(), "handle-mail".to_string()]);

        let env: std::collections::HashMap<String, String> = command
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect();
        let get = |key: &str| env.get(key).map(String::as_str);
        assert_eq!(get("ACIDDOG_MAIL_ID"), Some("m-1"));
        assert_eq!(get("ACIDDOG_MAIL_FROM"), Some("system"));
        assert_eq!(get("ACIDDOG_MAIL_BODY"), Some("please look"));
        assert_eq!(get("ACIDDOG_MAIL_TASK"), Some("t-5fc2a90076df"));
        assert_eq!(
            get("ACIDDOG_TASK_SOCKET"),
            Some("/run/aciddog-task/daemon.sock")
        );
        assert_eq!(get("ACIDDOG_TASK_WORKSPACE"), Some("aciddog"));
        assert_eq!(get("PATH"), Some("/home/overseer/.local/bin:/usr/bin"));
        assert_eq!(get("GIT_SSH_COMMAND"), Some("ssh -F /store/ws.config"));

        // A message with no card carries no `ACIDDOG_MAIL_TASK` — an empty
        // one would read to a script as a card called "".
        let plain = mailbox_script_command(
            &workspace_env(&root, Vec::new()),
            &script_def("triage", "handle-mail"),
            Path::new("/run/daemon.sock"),
            "m-2",
            &json!({"from": "user"}),
        )
        .unwrap()
        .finish();
        assert!(!plain
            .as_std()
            .get_envs()
            .any(|(k, _)| k == "ACIDDOG_MAIL_TASK"));
    }

    /// The confinement this site did not have before #23: the cwd was the
    /// snapshot's raw workspace-root string, passed to the child unresolved.
    /// It is now proven to be a directory that exists, and the child is
    /// refused — naming the directory — rather than assembled against one that
    /// is not there.
    #[test]
    fn a_mailbox_script_is_confined_to_the_workspace_root() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let build = |env: &WorkspaceEnv| {
            mailbox_script_command(
                env,
                &script_def("triage", "handle-mail"),
                Path::new("/run/daemon.sock"),
                "m-1",
                &json!({}),
            )
            .map(|child| child.cwd().to_path_buf())
        };

        // An unresolved spelling of the root — what the snapshot holds — still
        // lands the script in the canonical one.
        let spelled = root.join("aciddog/..");
        assert_eq!(build(&workspace_env(&spelled, Vec::new())).unwrap(), root);

        std::fs::remove_dir_all(&root).unwrap();
        assert!(build(&workspace_env(&root, Vec::new())).is_err());
    }

    /// A mail worker addresses its definition's mailbox record *by id*, and
    /// that id must ride on a flag. As `ACIDDOG_TASK_AGENT` it would also be
    /// inherited by everything the worker's harness starts, and any of those
    /// reaching `aciddog-run` used to come up as the same agent
    /// (t-4593a4d222d6).
    #[test]
    fn mail_worker_spawn_carries_its_id_as_a_flag_not_an_env() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let def = agent_def("worker");
        let env = workspace_env(&root, Vec::new());
        let cmd = spawn_command(
            &env,
            &root,
            &SpawnPlan {
                run_bin: "/nonexistent/aciddog-run",
                def: &def,
                registration_name: &registration_name(&def.name, None, 0),
                purpose: &AgentSpawnPurpose::MailWorker {
                    agent_id: "a-4593a4d222d6",
                },
                memory: None,
                remote: None,
                api: None,
                resume_session: None,
                prompt: None,
            },
        )
        .unwrap()
        .finish();
        let cmd = cmd.as_std();
        let args: Vec<String> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let flag = args
            .iter()
            .position(|a| a == "--task-agent-id")
            .and_then(|i| args.get(i + 1));
        assert_eq!(flag.map(String::as_str), Some("a-4593a4d222d6"), "{args:?}");
        // Flags must precede the harness positional (trailing_var_arg).
        assert_eq!(args.last().map(String::as_str), Some("claude"));
        assert!(!cmd.get_envs().any(|(k, _)| k == "ACIDDOG_TASK_AGENT"));
        assert!(cmd
            .get_envs()
            .any(|(k, v)| k == "ACIDDOG_MAIL_WORKER" && v.map(|v| v == "1").unwrap_or(false)));
    }

    #[test]
    fn ticket_registration_names_stay_unique_and_within_the_name_limit() {
        assert_eq!(registration_name("worker", None, 1), "worker");
        assert_eq!(
            registration_name("worker", Some("t-abc123"), 0x0000_002a),
            "worker-t-abc123-0000002a"
        );
        // Two spawns for one card differ, and a long definition name is cut
        // back to fit the daemon's 64-character limit.
        let long = "a".repeat(80);
        let name = registration_name(&long, Some("t-abc123"), 7);
        assert_eq!(name.len(), 64);
        assert!(name.ends_with("-t-abc123-00000007"));
        assert_ne!(name, registration_name(&long, Some("t-abc123"), 8));
    }

    #[test]
    fn agent_cwd_matching_accepts_descendants_not_sibling_prefixes() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("project");
        let child = root.join("crates/app");
        let sibling = temp.path().join("project-copy");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let root = std::fs::canonicalize(root).unwrap();
        assert!(cwd_belongs_to_workspace(&root, &root));
        assert!(cwd_belongs_to_workspace(&root, &child));
        assert!(!cwd_belongs_to_workspace(&root, &sibling));
    }

    #[test]
    fn ticket_prompt_appends_definition_prompt_and_cli_contract() {
        let prompt = ticket_prompt(Some("You are the backend specialist.\n"), "t-abc123");
        assert!(prompt.starts_with("You are the backend specialist.\n\n"));
        assert!(prompt.contains("aciddog-task task show t-abc123"));
        assert!(prompt.contains("aciddog-task task move t-abc123"));
        assert!(prompt.contains("aciddog-task task block t-abc123"));
        assert!(prompt.contains("aciddog-task task ask t-abc123"));
        assert!(prompt.contains("aciddog-task task attach list t-abc123"));
        assert!(prompt.contains("aciddog-task task attach add t-abc123"));

        // The question guidance is the structured, one-per-call form — the
        // freetext-only phrasing that produced walls of text is gone.
        assert!(prompt.contains("--kind single|multi|bool"));
        assert!(prompt.contains("--option \"<choice>\""));
        assert!(prompt.contains("Ask one question per call"));
        assert!(!prompt.contains("ask questions with"));

        // Both web bridge sites emit the one shared contract verbatim.
        assert!(prompt.contains(&crate::taskman::ticket_cli_contract("t-abc123")));

        let resume = ticket_resume_prompt("t-abc123");
        assert!(resume.contains("aciddog-task task attach list t-abc123"));
    }

    #[test]
    fn memory_prompt_lists_only_granted_vaults_and_cli() {
        let prompt = memory_prompt(
            Some("You are the backend specialist."),
            &[
                crate::workspace_store::VaultGrant {
                    vault: "global/shared".into(),
                    access: "read".into(),
                },
                crate::workspace_store::VaultGrant {
                    vault: "workspace/project".into(),
                    access: "write".into(),
                },
            ],
        )
        .unwrap();
        assert!(prompt.starts_with("You are the backend specialist.\n\n"));
        assert!(prompt.contains("global/shared (read)"));
        assert!(prompt.contains("workspace/project (write)"));
        assert!(prompt.contains("aciddog-memory search"));
        assert!(prompt.contains("daemon will reject all others"));
    }

    #[test]
    fn remote_prompt_lists_granted_hosts_rights_and_cli() {
        let prompt = remote_prompt(
            Some("You are the deployment specialist."),
            &[
                crate::workspace_store::RemoteGrant {
                    machine: "compose-linux".into(),
                    elevation: true,
                    interactive: false,
                    blocked_commands: vec!["(?i)shutdown".into()],
                },
                crate::workspace_store::RemoteGrant {
                    machine: "router".into(),
                    elevation: false,
                    interactive: true,
                    blocked_commands: Vec::new(),
                },
            ],
        )
        .unwrap();
        assert!(prompt.starts_with("You are the deployment specialist.\n\n"));
        assert!(prompt.contains("compose-linux — elevation: allowed"));
        assert!(prompt.contains("router — elevation: denied"));
        assert!(prompt.contains("raw interactive PTY: denied"));
        assert!(prompt.contains("\"(?i)shutdown\""));
        assert!(prompt.contains("aciddog-remote-control machines --json"));
        assert!(prompt.contains("aciddog-remote-control exec <machine>"));
        assert!(prompt.contains("shell exec <shell-id> -- cd /path"));
        assert!(prompt.contains("daemon will hide and reject all others"));
    }

    #[test]
    fn api_prompt_names_the_scope_the_env_vars_and_the_403_contract() {
        use crate::workspace_store::{ApiGrant, ApiScope};

        let scoped = api_prompt(
            Some("You are the platform specialist."),
            Some(ApiGrant {
                scope: ApiScope::Workspace,
            }),
            "ws7",
        )
        .unwrap();
        assert!(scoped.starts_with("You are the platform specialist.\n\n"));
        assert!(scoped.contains("`aciddog` CLI"));
        assert!(scoped.contains("$ACIDDOG_TOKEN"));
        assert!(scoped.contains("$ACIDDOG_URL"));
        assert!(scoped.contains("limited to workspace `ws7`"));
        assert!(scoped.contains("403"));
        assert!(scoped.contains("aciddog state --json"));

        let global = api_prompt(
            None,
            Some(ApiGrant {
                scope: ApiScope::Global,
            }),
            "ws7",
        )
        .unwrap();
        assert!(global.contains("the whole aciddog installation"));
        assert!(!global.contains("ws7"));

        // No grant (or a capability that could not be minted) promises
        // nothing — the prompt must never claim access the env lacks.
        assert_eq!(
            api_prompt(Some("Base."), None, "ws7"),
            Some("Base.".to_string())
        );
        assert_eq!(api_prompt(None, None, "ws7"), None);
    }

    #[test]
    fn agent_callers_cannot_widen_an_api_grant_beyond_their_own_scope() {
        use crate::apigrant::ApiSession;
        use crate::auth::Caller;
        use crate::workspace_store::{ApiGrant, ApiScope};

        let caller = |scope| {
            Caller::Agent(ApiSession {
                token: "aciddog_agt_x".into(),
                agent: "meta".into(),
                instance: "meta".into(),
                workspace: "ws1".into(),
                scope,
                issued_at: 0,
                pid: None,
            })
        };
        let workspace_grant = Some(ApiGrant {
            scope: ApiScope::Workspace,
        });
        let global_grant = Some(ApiGrant {
            scope: ApiScope::Global,
        });

        // A workspace-scoped agent may edit definitions and even hand out a
        // grant as wide as its own, but not a wider one.
        assert!(check_api_escalation(&caller(ApiScope::Workspace), None).is_ok());
        assert!(check_api_escalation(&caller(ApiScope::Workspace), workspace_grant).is_ok());
        assert!(check_api_escalation(&caller(ApiScope::Workspace), global_grant).is_err());

        // A global agent already has installation-wide rights.
        assert!(check_api_escalation(&caller(ApiScope::Global), global_grant).is_ok());

        // Humans are unrestricted.
        assert!(check_api_escalation(&Caller::User, global_grant).is_ok());
    }

    #[test]
    fn only_supervised_instance_satisfies_a_pin() {
        let session = |name: &str, pinned| RunnerSession {
            pid: 1,
            harness: "claude".into(),
            cwd: "/workspace".into(),
            started_at: "now".into(),
            model: None,
            subscription: None,
            agent_name: Some(name.into()),
            pinned,
            mail_worker: false,
            chat: false,
            chat_id: None,
            state: None,
            attachments: None,
        };
        assert!(!has_pinned_instance(
            &[session("organizer", false)],
            "organizer"
        ));
        assert!(!has_pinned_instance(&[session("other", true)], "organizer"));
        assert!(has_pinned_instance(
            &[session("organizer", true)],
            "organizer"
        ));
    }

    /* ------------- draining a mailbox: one machine (#22) ----------------- */

    const MAILBOX: &str = "aciddog:a-7f3c";

    /// The schedule both branches carried a copy of before #22, written out as
    /// a table rather than re-derived, and then checked a second time against
    /// the expression the old code actually ran. Either check alone is weaker
    /// than it looks: a table can be regenerated from a changed formula, and a
    /// formula compared with itself proves nothing about the numbers.
    #[test]
    fn the_backoff_doubles_from_two_seconds_and_flattens_at_256() {
        let mut retries = HashMap::new();
        let mut clock = Instant::now();
        let mut seen = Vec::new();
        for _ in 0..12 {
            // A constant unread count: nothing is being read, so nothing
            // resets, and each tick is due exactly at the previous deadline.
            let retry = MailRetry::due(&mut retries, MAILBOX, 3, false, clock)
                .expect("a mailbox at its deadline is due");
            let wait = retry.settle(MailDrain::Pending, clock);
            seen.push(wait.as_secs());
            clock += wait;
        }
        assert_eq!(
            seen,
            vec![2, 4, 8, 16, 32, 64, 128, 256, 256, 256, 256, 256]
        );
        for (index, seconds) in seen.iter().enumerate() {
            // The pre-#22 expression, from both copies of it verbatim.
            let attempts = index as u32 + 1;
            assert_eq!(*seconds, (1u64 << attempts.min(8)).min(300));
        }
    }

    /// A mailbox in backoff is left alone until its deadline, and is due the
    /// instant it arrives — the comparison is `>=`, so a tick landing exactly
    /// on the deadline drains rather than waiting a whole further round.
    #[test]
    fn a_backed_off_mailbox_is_left_alone_until_its_deadline() {
        let mut retries = HashMap::new();
        let start = Instant::now();
        let retry = MailRetry::due(&mut retries, MAILBOX, 1, false, start)
            .expect("a mailbox seen for the first time drains at once");
        assert_eq!(
            retry.settle(MailDrain::Pending, start),
            Duration::from_secs(2)
        );

        assert!(MailRetry::due(
            &mut retries,
            MAILBOX,
            1,
            false,
            start + Duration::from_secs(1)
        )
        .is_none());
        assert!(MailRetry::due(
            &mut retries,
            MAILBOX,
            1,
            false,
            start + Duration::from_secs(2)
        )
        .is_some());
    }

    /// The only progress signal either branch has. A spawn that returned `Ok`
    /// says nothing — the worker may never read a thing — so what clears the
    /// backoff is the unread count going down, wherever that came from.
    #[test]
    fn the_unread_count_falling_clears_the_backoff() {
        let mut retries = HashMap::new();
        let mut clock = Instant::now();
        for _ in 0..4 {
            let retry = MailRetry::due(&mut retries, MAILBOX, 9, false, clock).expect("due");
            clock += retry.settle(MailDrain::Pending, clock);
        }
        // Four failures in, the mailbox is 16 s from its next attempt — but
        // one message was read, so it is due now and starts again at two.
        assert!(MailRetry::due(
            &mut retries,
            MAILBOX,
            9,
            false,
            clock - Duration::from_secs(1)
        )
        .is_none());
        let retry = MailRetry::due(
            &mut retries,
            MAILBOX,
            8,
            false,
            clock - Duration::from_secs(1),
        )
        .expect("progress makes a backed-off mailbox due at once");
        assert_eq!(
            retry.settle(MailDrain::Pending, clock),
            Duration::from_secs(2)
        );
    }

    /// The script branch's own outcome. A script that acked every message has
    /// emptied the mailbox, so the next tick may run it again immediately —
    /// this is the one case a *successful* attempt resets the backoff, and it
    /// is available only because the script ran to completion inside the tick.
    #[test]
    fn an_emptied_mailbox_may_be_drained_again_at_once() {
        let mut retries = HashMap::new();
        let start = Instant::now();
        let retry = MailRetry::due(&mut retries, MAILBOX, 5, false, start).expect("due");
        retry.settle(MailDrain::Pending, start);

        let later = start + Duration::from_secs(2);
        let retry = MailRetry::due(&mut retries, MAILBOX, 5, false, later).expect("due");
        assert_eq!(retry.settle(MailDrain::Emptied, later), Duration::ZERO);
        // Same clock, same unread count: only the reset makes this due.
        assert!(MailRetry::due(&mut retries, MAILBOX, 5, false, later).is_some());
    }

    /// An empty mailbox keeps no state, so a fresh burst of mail never
    /// inherits the backoff a previous one earned.
    #[test]
    fn an_empty_mailbox_forgets_its_backoff() {
        let mut retries = HashMap::new();
        let mut clock = Instant::now();
        for _ in 0..8 {
            let retry = MailRetry::due(&mut retries, MAILBOX, 2, false, clock).expect("due");
            clock += retry.settle(MailDrain::Pending, clock);
        }
        assert!(MailRetry::due(&mut retries, MAILBOX, 0, false, clock).is_none());
        assert!(retries.is_empty(), "an empty mailbox left state behind");

        let retry = MailRetry::due(&mut retries, MAILBOX, 1, false, clock)
            .expect("new mail after a quiet mailbox drains at once");
        assert_eq!(
            retry.settle(MailDrain::Pending, clock),
            Duration::from_secs(2)
        );
    }

    /// The agent branch's extra condition, and why it is checked before the
    /// entry rather than after: a definition-owned session drains its own
    /// mailbox, and letting that drain's progress advance `last_unread` here
    /// would clear a failing worker's backoff the moment the session went
    /// away. So a suppressed tick advances nothing at all — and a mailbox no
    /// worker has ever been spawned for gets no entry in the first place.
    #[test]
    fn a_mailbox_someone_else_drains_advances_nothing() {
        let mut retries = HashMap::new();
        let start = Instant::now();
        assert!(MailRetry::due(&mut retries, MAILBOX, 4, true, start).is_none());
        assert!(retries.is_empty());

        // An entry that already exists is frozen, not advanced: the worker's
        // 2 s backoff is still owed after the live session's own reads.
        let retry = MailRetry::due(&mut retries, MAILBOX, 4, false, start).expect("due");
        retry.settle(MailDrain::Pending, start);
        assert!(MailRetry::due(&mut retries, MAILBOX, 1, true, start).is_none());
        assert!(MailRetry::due(&mut retries, MAILBOX, 4, false, start).is_none());
        assert!(MailRetry::due(
            &mut retries,
            MAILBOX,
            4,
            false,
            start + Duration::from_secs(2)
        )
        .is_some());
    }

    /// Zero unread still forgets the mailbox even while somebody else drains
    /// it: the order is what the pre-#22 code did, and it is what keeps a
    /// definition's entry from outliving the burst that created it.
    #[test]
    fn an_empty_mailbox_is_forgotten_before_the_ownership_check() {
        let mut retries = HashMap::new();
        let start = Instant::now();
        let retry = MailRetry::due(&mut retries, MAILBOX, 4, false, start).expect("due");
        retry.settle(MailDrain::Pending, start);
        assert!(MailRetry::due(&mut retries, MAILBOX, 0, true, start).is_none());
        assert!(retries.is_empty());
    }

    /// The collision rule, stated once and read here once. A script may not
    /// take a name any agent definition claims — including a definition whose
    /// own mailbox is switched off, which has retired its mailbox rather than
    /// freed its name.
    #[test]
    fn an_agent_definition_owns_a_contested_mailbox_name() {
        let defs = vec![
            AgentDef {
                mailbox: true,
                ..agent_def("reviewer")
            },
            AgentDef {
                mailbox: false,
                ..agent_def("retired")
            },
        ];
        let scripts = vec![
            script_def("reviewer", "true"),
            script_def("retired", "true"),
            script_def("nightly", "true"),
        ];
        let space = mailbox_space(&defs, &scripts);

        assert_eq!(space.collisions, vec!["reviewer", "retired"]);
        assert_eq!(
            space
                .scripts
                .iter()
                .map(|s| s.name.as_str())
                .collect::<Vec<_>>(),
            vec!["nightly"]
        );
        // What the daemon is told: the agent definitions that still want a
        // mailbox, then the scripts that won their name. A colliding script
        // never reaches the list, so it cannot resurrect a retired mailbox.
        assert_eq!(space.names, vec!["reviewer", "nightly"]);
    }

    /// A script that never asked for a mailbox is not a collision and is not
    /// a mailbox — it is simply absent from all three lists.
    #[test]
    fn a_script_without_a_mailbox_is_not_in_the_mailbox_space() {
        let defs = vec![agent_def("reviewer")];
        let scripts = vec![crate::workspace_store::ScriptDef {
            mailbox: false,
            ..script_def("reviewer", "true")
        }];
        let space = mailbox_space(&defs, &scripts);
        assert!(space.collisions.is_empty());
        assert!(space.scripts.is_empty());
        assert_eq!(space.names, vec!["reviewer"]);
    }

    /* ------------------- the agent-runner calls (#19) -------------------- */

    /// A stand-in `aciddog-run` inside the test's own tempdir, running the
    /// given `sh` body. The real binary answers about the *live machine* and
    /// `stop` is a mutating call on it, so no test here may reach PATH —
    /// `Config::for_tests` points at a nonexistent absolute path for exactly
    /// that reason (t-baa63c101d9f), and this is `routes/policy.rs`'s
    /// `recording_run_bin` seam with a scriptable body instead of a fixed one.
    ///
    /// The write goes through `config::testing::write_executable` rather than
    /// `fs::write`, and its header is the whole reason: a fake binary written
    /// in-process cannot be exec'd reliably from a test binary that also
    /// spawns children, and these three tests are where that showed.
    fn fake_runner(dir: &Path, body: &str) -> PathBuf {
        let bin = dir.join("aciddog-run");
        crate::config::testing::write_executable(&bin, &format!("#!/bin/sh\n{body}\n"));
        bin
    }

    fn runner_cfg(root: &Path, bin: &Path) -> crate::config::Config {
        let mut cfg = crate::config::Config::for_tests(root, None);
        cfg.aciddog_run_bin = bin.to_string_lossy().into_owned();
        cfg
    }

    /// `ApiError` keeps its status private, so read it the way a client does.
    fn status_of(e: ApiError) -> StatusCode {
        use axum::response::IntoResponse;
        e.into_response().status()
    }

    /// The happy path first, so the failure tests below are known to be
    /// failing for their own reason and not because the seam never worked.
    #[tokio::test]
    async fn the_session_list_parses_what_the_runner_prints() {
        let temp = tempfile::tempdir().unwrap();
        let bin = fake_runner(
            temp.path(),
            r#"echo '{"sessions":[{"pid":42,"harness":"claude","cwd":"/w","started_at":"now"}]}'"#,
        );
        let cfg = runner_cfg(temp.path(), &bin);
        let sessions = runner_sessions_within(&cfg, Duration::from_secs(30))
            .await
            .expect("list sessions");
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].pid, 42);
        assert_eq!(sessions[0].harness, "claude");
    }

    /// The classification #19 exists for. An aciddog-web installed without the
    /// runner is *incomplete*, and saying so is a 404 — reporting it as a 500
    /// (which is what a bare `Command::spawn` ENOENT came back as) tells the
    /// operator the server is broken and sends them to the logs instead of to
    /// the install.
    #[tokio::test]
    async fn a_missing_runner_is_not_installed_rather_than_an_internal_error() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("aciddog-run");
        let cfg = runner_cfg(temp.path(), &missing);
        assert!(!missing.exists());

        for call in [
            runner_sessions_within(&cfg, Duration::from_secs(30))
                .await
                .map(|_| ()),
            stop_runner_session_within(&cfg, 4242, Duration::from_secs(30)).await,
        ] {
            let e = call.expect_err("a missing binary must not look like success");
            assert!(
                e.message().contains("aciddog-run") && e.message().contains("not installed"),
                "did not say what is missing: {}",
                e.message()
            );
            assert_eq!(status_of(e), StatusCode::NOT_FOUND);
        }
    }

    /// The other half: a runner that never returns must not hold the request.
    /// The session list is on the path of `GET /api/overview`, so before #19 —
    /// no timeout at all — a wedged child stalled the one page that is
    /// supposed to render when things are down. A timeout is a 504, not a 500:
    /// nothing failed, the deadline did.
    #[tokio::test]
    async fn a_hung_runner_times_out_instead_of_holding_the_request() {
        let temp = tempfile::tempdir().unwrap();
        let bin = fake_runner(temp.path(), "sleep 60");
        let cfg = runner_cfg(temp.path(), &bin);

        for call in [
            runner_sessions_within(&cfg, Duration::from_millis(150))
                .await
                .map(|_| ()),
            stop_runner_session_within(&cfg, 4242, Duration::from_millis(150)).await,
        ] {
            let e = call.expect_err("a hung child must not look like success");
            assert!(
                e.message().contains("timed out"),
                "a deadline miss did not read as one: {}",
                e.message()
            );
            assert_eq!(status_of(e), StatusCode::GATEWAY_TIMEOUT);
        }
        // `run_bin_env` sets `kill_on_drop`, so the abandoned `sleep 60` goes
        // with the timed-out future rather than outliving it. The hand-rolled
        // timeout on `stop` had none, and that is the half a bare
        // `tokio::time::timeout` cannot supply.
    }

    /// Output reaching a user-facing message goes through the package CLI's
    /// own sanitiser: ANSI stripped and credentials redacted. These two calls
    /// pasted raw `stderr` into the error before #19, and `aciddog-run`
    /// forwards a harness's own coloured output and runs git of its own — so
    /// both an escape sequence and a credentialled remote URL are things it
    /// can genuinely print.
    #[tokio::test]
    async fn a_failing_runner_reports_sanitised_output() {
        let temp = tempfile::tempdir().unwrap();
        let bin = fake_runner(
            temp.path(),
            "printf '\\033[31mfatal\\033[0m: https://user:pw@example.com/x denied\\n' >&2\nexit 3",
        );
        let cfg = runner_cfg(temp.path(), &bin);

        for call in [
            runner_sessions_within(&cfg, Duration::from_secs(30))
                .await
                .map(|_| ()),
            stop_runner_session_within(&cfg, 4242, Duration::from_secs(30)).await,
        ] {
            let e = call.expect_err("a nonzero exit must not look like success");
            let message = e.message();
            assert!(
                !message.contains('\u{1b}'),
                "raw ANSI reached the message: {message:?}"
            );
            assert!(
                !message.contains("user:pw@"),
                "a credential reached the message: {message:?}"
            );
            assert!(message.contains("://***@"), "{message:?}");
            // The child's own name and status travel with its output.
            assert!(message.starts_with("aciddog-run"), "{message:?}");
            assert!(message.contains('3'), "{message:?}");
        }
    }

    /// A runner that exits 0 and prints something that is not a session list
    /// is the bridge's contract with it breaking, not the child failing —
    /// there is no exit status to report and nothing an operator installs to
    /// fix it, so it stays a 500.
    #[tokio::test]
    async fn output_that_is_not_a_session_list_is_the_bridges_own_failure() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = runner_cfg(
            temp.path(),
            &fake_runner(temp.path(), "echo 'not json at all'"),
        );
        let e = runner_sessions_within(&cfg, Duration::from_secs(30))
            .await
            .expect_err("garbage must not parse");
        assert_eq!(status_of(e), StatusCode::INTERNAL_SERVER_ERROR);

        // Valid JSON of the wrong shape is the same event, one layer in.
        let cfg = runner_cfg(
            temp.path(),
            &fake_runner(temp.path(), "echo '{\"other\":1}'"),
        );
        let e = runner_sessions_within(&cfg, Duration::from_secs(30))
            .await
            .expect_err("the wrong shape must not parse");
        assert!(e.message().contains("aciddog-run"), "{}", e.message());
    }

    /// The runner runs git of its own, so it needs the same guard every
    /// pkg/subman/playwright child gets: a `GIT_CONFIG_COUNT` naming pairs
    /// that are not there makes git refuse *every* command, before doing any
    /// work (t-51e53d5a3f64). These two calls never had it — they spawned a
    /// bare `Command` — and routing them through `pkg::run_bin_env` is what
    /// supplies it. This asserts it arrives through *this* entry point rather
    /// than trusting the fold.
    ///
    /// The hazard can only be inherited here (`run_runner` injects no
    /// `GIT_CONFIG_*` of its own, so there is no argument to stage it on), and
    /// poisoning this process's env would redden every other test that spawns
    /// git — so the check re-runs this one test as a child under a
    /// deliberately truncated set. Same shape and same reasoning as
    /// `subman::tests::subman_children_get_the_git_config_guard`.
    ///
    /// `aciddog_run_bin` points at `/bin/sh`: `run_runner` is a binary
    /// resolution over the shared runner, and which binary it resolves is not
    /// what is under test.
    #[tokio::test]
    async fn runner_children_get_the_git_config_guard() {
        const MARKER: &str = "ACIDDOG_TEST_POISONED_GIT_CONFIG";
        const DECLARED: &str = "20";

        if std::env::var(MARKER).is_err() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "routes::agents::tests::runner_children_get_the_git_config_guard",
                    "--exact",
                    "--nocapture",
                ])
                .env(MARKER, "1")
                // Declares twenty pairs and supplies none: the shape git
                // refuses, before doing any work.
                .env(gitconfig::COUNT, DECLARED)
                .status()
                .unwrap();
            assert!(
                status.success(),
                "an inherited truncated set reached an aciddog-run child unrepaired"
            );
            return;
        }

        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let cfg = runner_cfg(&root, Path::new("/bin/sh"));

        let out = run_runner(
            &cfg,
            &["-c", &crate::pkg::tests::git_config_probe(&root)],
            Duration::from_secs(30),
        )
        .await
        .expect("run sh");
        assert!(
            out.output.status.success(),
            "git failed in the child: {}",
            String::from_utf8_lossy(&out.output.stderr)
        );
        crate::pkg::tests::assert_the_child_set_was_repaired(&root);
    }
}
