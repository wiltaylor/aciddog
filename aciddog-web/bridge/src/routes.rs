//! The bridge's HTTP surface, merged into forge-server's router: health, the
//! session/state API, per-pane terminal WebSockets, files/git, plugins, the
//! preview-cookie gate, and desktop lifecycle. Login, JWT issuance, the event
//! stream (`/api/events` + `/api/ws`) and the VNC widget are forge-server's.
//! Everything here requires a valid forge JWT (via [`AuthUser`]) except health.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, FromRef, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::config::Config;
use crate::desktop::{self, Desktops};
use crate::error::ApiError;
use crate::files;
use crate::pkg;
use crate::sessions::{OpenPane, PaneKind, Sessions, SplitTarget, SubmanLogin};
use crate::subman;
use crate::taskman;
use crate::term;

/// Shared axum state for the bridge's own routes: config, the live
/// per-workspace desktops, and the session store.
#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub desktops: Desktops,
    pub sessions: Arc<Sessions>,
    pub pkg_lock: pkg::PkgLock,
    pub subman_lock: subman::SubmanLock,
    /// Per-repo git mutation locks + the workspace.wcl rewrite lock.
    pub git_locks: crate::gitrepo::GitLocks,
    /// Whether the aciddog-task daemon connection is currently up.
    pub taskd_available: tokio::sync::watch::Receiver<bool>,
    pub agent_supervisor: Arc<tokio::sync::Mutex<AgentSupervisorState>>,
    pub agent_supervisor_notify: Arc<tokio::sync::Notify>,
    /// Task+column keys with a column script currently running.
    pub script_runs: Arc<tokio::sync::Mutex<HashSet<String>>>,
    /// Serializes UI-owned aciddog-run harness-default writes.
    pub runner_config_lock: Arc<tokio::sync::Mutex<()>>,
}

#[derive(Default)]
pub struct AgentSupervisorState {
    mail_retries: HashMap<String, MailRetry>,
}

struct MailRetry {
    last_unread: u64,
    attempts: u32,
    next_spawn: std::time::Instant,
}

impl FromRef<AppState> for Arc<Config> {
    fn from_ref(state: &AppState) -> Arc<Config> {
        state.cfg.clone()
    }
}

/// Pasted screenshots can be large; axum's default 2 MB Json limit is too tight.
const IMAGE_BODY_LIMIT: usize = 32 * 1024 * 1024;

pub fn router(state: AppState) -> Router {
    Router::new()
        // forge-server owns `/api/health` (liveness + auth_enabled); this is the
        // bridge's own info surface (features, preview default, tunnel URL).
        .route("/api/bridge/info", get(bridge_info))
        // Session state + mutations (the bridge owns the model).
        .route("/api/state", get(state_snapshot))
        .route("/api/workspace/create", post(workspace_create))
        .route("/api/workspace/close", post(workspace_close))
        .route("/api/workspace/rename", post(workspace_rename))
        .route("/api/workspace/agents", get(workspace_agents))
        .route("/api/workspace/agent/attach", post(workspace_agent_attach))
        .route("/api/workspace/agent/spawn", post(workspace_agent_spawn))
        .route("/api/workspace/agent/stop", post(workspace_agent_stop))
        .route("/api/chatlogs", get(crate::chatlogs::list_handler))
        .route("/api/chatlogs/read", get(crate::chatlogs::read_handler))
        .route("/api/chatlogs/asset", get(crate::chatlogs::asset_handler))
        .route(
            "/api/chatlogs/delete",
            post(crate::chatlogs::delete_handler),
        )
        .route("/api/workspace/agent_def/save", post(agent_def_save))
        .route("/api/workspace/agent_def/delete", post(agent_def_delete))
        .route(
            "/api/runner/harness-defaults",
            get(crate::runner_defaults::list_handler),
        )
        .route(
            "/api/runner/harness-default",
            post(crate::runner_defaults::save_handler),
        )
        .route("/api/workspace/script_def/save", post(script_def_save))
        .route("/api/workspace/script_def/delete", post(script_def_delete))
        .route(
            "/api/workspace/package/add",
            post(crate::pkg_sync::package_add_handler),
        )
        .route(
            "/api/workspace/package/remove",
            post(crate::pkg_sync::package_remove_handler),
        )
        .route(
            "/api/workspace/packages/sync",
            post(crate::pkg_sync::packages_sync_handler),
        )
        .route("/api/memory/vaults", get(memory_vaults))
        .route("/api/memory/vault/create", post(memory_vault_create))
        .route("/api/memory/vault/delete", post(memory_vault_delete))
        .route("/api/tab/create", post(tab_create))
        .route("/api/tab/close", post(tab_close))
        .route("/api/tab/rename", post(tab_rename))
        .route("/api/pane/open", post(pane_open))
        .route("/api/pane/close", post(pane_close))
        .route("/api/pane/rename", post(pane_rename))
        .route("/api/pane/focus", post(pane_focus))
        .route("/api/pane/move", post(pane_move))
        .route("/api/pane/set_url", post(pane_set_url))
        .route("/api/layout/ratio", post(layout_ratio))
        // Terminal byte stream (auth handled inside: WS needs close codes).
        .route("/api/term/{pane_id}", get(term::term_ws))
        // Mint the path-scoped preview cookie after a forge login (iframe
        // subresources can't carry a Bearer header).
        .route("/api/preview/session", post(preview_session))
        .route(
            "/api/agent/image",
            post(agent_image).layer(DefaultBodyLimit::max(IMAGE_BODY_LIMIT)),
        )
        .route("/api/desktop/ensure", post(desktop_ensure))
        .route("/api/fs/list", get(files::list_handler))
        .route("/api/fs/read", get(files::read_handler))
        .route("/api/fs/write", post(files::write_handler))
        .route("/api/git/status", get(files::status_handler))
        .route("/api/git/diff", get(files::diff_handler))
        .route("/api/git/branch_status", get(files::branch_status_handler))
        .route("/api/git/branch_diff", get(files::branch_diff_handler))
        // Settings: git credential store (named creds referenced by repos).
        .route("/api/gitcred/list", get(crate::gitcred::list_handler))
        .route("/api/gitcred/save", post(crate::gitcred::save_handler))
        .route("/api/gitcred/delete", post(crate::gitcred::delete_handler))
        // Workspace git repos + worktrees.
        .route("/api/repo/list", get(crate::gitrepo::list_handler))
        .route("/api/repo/add", post(crate::gitrepo::add_handler))
        .route("/api/repo/remove", post(crate::gitrepo::remove_handler))
        .route("/api/repo/info", get(crate::gitrepo::info_handler))
        .route("/api/repo/fetch", post(crate::gitrepo::fetch_handler))
        .route("/api/repo/pull", post(crate::gitrepo::pull_handler))
        .route(
            "/api/repo/worktree/create",
            post(crate::gitrepo::worktree_create_handler),
        )
        .route(
            "/api/repo/worktree/delete",
            post(crate::gitrepo::worktree_delete_handler),
        )
        // Settings: package/harness manager (shells out to aciddog-pkg).
        .route("/api/pkg/harnesses", get(pkg::harnesses_handler))
        .route(
            "/api/pkg/harness/install",
            post(pkg::harness_install_handler),
        )
        .route("/api/pkg/harness/update", post(pkg::harness_update_handler))
        .route(
            "/api/pkg/harness/discover_tools",
            post(pkg::discover_tools_handler),
        )
        .route("/api/pkg/repos", get(pkg::repos_handler))
        .route("/api/pkg/repo/add", post(pkg::repo_add_handler))
        .route("/api/pkg/repo/remove", post(pkg::repo_remove_handler))
        .route("/api/pkg/repo/refresh", post(pkg::repo_refresh_handler))
        .route("/api/pkg/packages", get(pkg::packages_handler))
        .route("/api/pkg/subs", get(pkg::subs_handler))
        .route("/api/pkg/status", get(pkg::status_handler))
        .route("/api/pkg/promote", post(pkg::promote_handler))
        .route("/api/pkg/draft/repos", get(crate::pkgdraft::repos_handler))
        .route(
            "/api/pkg/draft/github/owners",
            get(crate::pkgdraft::github_owners_handler),
        )
        .route(
            "/api/pkg/draft/repo",
            post(crate::pkgdraft::repo_connect_handler),
        )
        .route(
            "/api/pkg/draft/ensure",
            post(crate::pkgdraft::ensure_handler),
        )
        .route("/api/pkg/draft/reset", post(crate::pkgdraft::reset_handler))
        .route("/api/pkg/draft/tree", get(crate::pkgdraft::tree_handler))
        .route(
            "/api/pkg/draft/file",
            get(crate::pkgdraft::file_get_handler),
        )
        .route(
            "/api/pkg/draft/file",
            post(crate::pkgdraft::file_write_handler),
        )
        .route(
            "/api/pkg/draft/delete",
            post(crate::pkgdraft::delete_handler),
        )
        .route(
            "/api/pkg/draft/package/new",
            post(crate::pkgdraft::package_new_handler),
        )
        .route(
            "/api/pkg/draft/package",
            post(crate::pkgdraft::package_save_handler),
        )
        .route(
            "/api/pkg/draft/package/delete",
            post(crate::pkgdraft::package_delete_handler),
        )
        .route(
            "/api/pkg/draft/item/add",
            post(crate::pkgdraft::item_add_handler),
        )
        .route(
            "/api/pkg/draft/item",
            get(crate::pkgdraft::item_get_handler),
        )
        .route(
            "/api/pkg/draft/item",
            post(crate::pkgdraft::item_save_handler),
        )
        .route(
            "/api/pkg/draft/item/delete",
            post(crate::pkgdraft::item_delete_handler),
        )
        .route(
            "/api/pkg/draft/skill/tree",
            get(crate::pkgdraft::skill_tree_handler),
        )
        .route(
            "/api/pkg/draft/skill/file",
            get(crate::pkgdraft::skill_file_get_handler),
        )
        .route(
            "/api/pkg/draft/skill/file",
            post(crate::pkgdraft::skill_file_save_handler),
        )
        .route(
            "/api/pkg/draft/skill/folder",
            post(crate::pkgdraft::skill_folder_create_handler),
        )
        .route(
            "/api/pkg/draft/skill/delete",
            post(crate::pkgdraft::skill_path_delete_handler),
        )
        .route("/api/pkg/draft/push", post(crate::pkgdraft::push_handler))
        .route("/api/pkg/available", get(pkg::available_handler))
        .route("/api/pkg/info", get(pkg::info_handler))
        .route("/api/pkg/install", post(pkg::install_handler))
        .route("/api/pkg/remove", post(pkg::remove_handler))
        .route("/api/pkg/update", post(pkg::update_handler))
        .route("/api/pkg/deploy", post(pkg::deploy_handler))
        .route("/api/pkg/undeploy", post(pkg::undeploy_handler))
        // Settings: subscription manager (shells out to aciddog-subman).
        .route("/api/subman/accounts", get(subman::accounts_handler))
        .route("/api/subman/usage", get(subman::usage_handler))
        .route("/api/subman/switch", post(subman::switch_handler))
        .route("/api/subman/import", post(subman::import_handler))
        .route("/api/subman/remove", post(subman::remove_handler))
        .route("/api/subman/login_key", post(subman::login_key_handler))
        .route("/api/subman/models", post(subman::models_handler))
        .route(
            "/api/subman/discover_models",
            post(subman::discover_models_handler),
        )
        // Task manager (proxies the aciddog-task daemon's unix socket).
        .route("/api/task/info", get(taskman::info_handler))
        .route("/api/task/board", get(taskman::board_handler))
        .route("/api/task/boards", get(taskman::boards_handler))
        .route(
            "/api/task/board/create",
            post(taskman::board_create_handler),
        )
        .route(
            "/api/task/board/rename",
            post(taskman::board_rename_handler),
        )
        .route(
            "/api/task/board/delete",
            post(taskman::board_delete_handler),
        )
        .route("/api/task/task", get(taskman::task_get_handler))
        .route("/api/task/agents", get(taskman::agents_handler))
        .route(
            "/api/task/defaults",
            get(taskman::defaults_get_handler).post(taskman::defaults_set_handler),
        )
        .route("/api/task/mailboxes", get(taskman::mailboxes_handler))
        .route("/api/task/mailbox", get(taskman::mailbox_handler))
        .route("/api/task/create", post(taskman::task_create_handler))
        .route("/api/task/update", post(taskman::task_update_handler))
        .route("/api/task/delete", post(taskman::task_delete_handler))
        .route("/api/task/move", post(taskman::task_move_handler))
        .route("/api/task/assign", post(taskman::task_assign_handler))
        .route("/api/task/unassign", post(taskman::task_unassign_handler))
        .route("/api/task/reassign", post(taskman::task_reassign_handler))
        .route("/api/task/block", post(taskman::task_block_handler))
        .route("/api/task/unblock", post(taskman::task_unblock_handler))
        .route(
            "/api/task/questions/answer",
            post(taskman::task_answer_handler),
        )
        .route("/api/task/worklog", post(taskman::worklog_handler))
        .route(
            "/api/task/column/create",
            post(taskman::column_create_handler),
        )
        .route(
            "/api/task/column/update",
            post(taskman::column_update_handler),
        )
        .route(
            "/api/task/column/delete",
            post(taskman::column_delete_handler),
        )
        .route("/api/task/tag/create", post(taskman::tag_create_handler))
        .route("/api/task/tag/update", post(taskman::tag_update_handler))
        .route("/api/task/tag/delete", post(taskman::tag_delete_handler))
        .route(
            "/api/task/tag/add_defaults",
            post(taskman::tag_add_defaults_handler),
        )
        .route(
            "/api/task/agent/deregister",
            post(taskman::agent_deregister_handler),
        )
        .route(
            "/api/task/agent/remove",
            post(taskman::agent_remove_handler),
        )
        .route("/api/task/mailbox/send", post(taskman::mail_send_handler))
        .route("/api/task/mailbox/ack", post(taskman::mail_ack_handler))
        // Web-pane preview proxy (all methods; gated on the preview cookie).
        .route(
            "/preview/{*target}",
            axum::routing::any(crate::preview::handle),
        )
        .with_state(state)
}

/* ----------------------------- bridge info ------------------------------ */

async fn bridge_info(State(state): State<AppState>) -> Json<Value> {
    let cfg = &state.cfg;
    let snap = state.sessions.snapshot();
    // Public tunnel URL, written by the cloudflared launcher. Read per request
    // (health isn't polled — login + SSE reconnects only) so a restarted quick
    // tunnel's fresh URL shows up. Not a secret: it's the address visitors use
    // to reach the login page in the first place. Require an http(s) prefix
    // since the UI renders it as a link.
    let tunnel_url = tokio::fs::read_to_string(&cfg.tunnel_url_file)
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"));
    Json(json!({
        "status": "ok",
        "workspaces": snap.workspaces.len(),
        "panes": snap.panes.len(),
        "features": { "desktop": cfg.feature_desktop, "preview": cfg.feature_preview },
        "previewDefaultUrl": cfg.preview_default_url,
        "tunnelUrl": tunnel_url,
    }))
}

/* ---------------------------- preview cookie ---------------------------- */

/// Cookie carrying the JWT for `/preview/` (iframe subresources can't send a
/// Bearer header; a path-scoped HttpOnly cookie flows automatically). The
/// preview proxy validates it in-handler.
pub const PREVIEW_COOKIE: &str = "herdr_preview";

/// Set the path-scoped preview cookie from the caller's (already-validated)
/// forge JWT. The frontend calls this right after `POST /api/auth/login`.
async fn preview_session(
    _auth: AuthUser,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let token = bearer_from(&headers).ok_or_else(ApiError::unauthorized)?;
    let mut resp = StatusCode::NO_CONTENT.into_response();
    // No `Secure` flag: the demo serves plaintext HTTP; a fronting TLS proxy is
    // the documented deployment for anything beyond a trusted network.
    let cookie = format!(
        "{PREVIEW_COOKIE}={token}; Max-Age={}; Path=/preview; HttpOnly; SameSite=Strict",
        state.cfg.token_ttl_secs
    );
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    Ok(resp)
}

fn bearer_from(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))
        .map(|s| s.trim().to_string())
}

/* ---------------------------- session state ------------------------------ */

async fn state_snapshot(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Json<crate::sessions::StateSnapshot> {
    Json(state.sessions.snapshot())
}

#[derive(Deserialize)]
struct WorkspaceCreateReq {
    #[serde(default)]
    name: Option<String>,
}

async fn workspace_create(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<WorkspaceCreateReq>,
) -> Result<Json<Value>, ApiError> {
    let id = state.sessions.create_workspace(req.name, None)?;
    Ok(Json(json!({ "workspace_id": id })))
}

#[derive(Deserialize)]
struct WorkspaceIdReq {
    workspace_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    confirm: bool,
}

async fn workspace_close(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<WorkspaceIdReq>,
) -> Result<StatusCode, ApiError> {
    if !req.confirm {
        return Err(ApiError::bad_request(
            "workspace deletion requires confirmation",
        ));
    }
    state.sessions.close_workspace(&req.workspace_id)?;
    // Cascade: all the workspace's task boards (columns + tasks) go with it.
    // Best-effort — the daemon may be down or never have seen this workspace.
    // Legacy in-memory workspaces closed internally (sessions/mod.rs
    // last-tab close) bypass this handler by design.
    let _ = crate::taskman::call(
        &state.cfg.taskd_sock,
        "workspace.delete",
        serde_json::json!({"workspace": req.workspace_id}),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Debug, Deserialize)]
struct WorkspaceAgentsQuery {
    workspace_id: String,
}

#[derive(Debug, Deserialize)]
struct RunnerSessionsOutput {
    sessions: Vec<RunnerSession>,
}

#[derive(Debug, Clone, Deserialize, serde::Serialize)]
pub(crate) struct RunnerSession {
    pub(crate) pid: u32,
    harness: String,
    pub(crate) cwd: String,
    started_at: String,
    /// `run --model` value; absent = the harness default.
    #[serde(default)]
    model: Option<String>,
    /// subman account from `run --subscription`; absent = the active login.
    #[serde(default)]
    subscription: Option<String>,
    /// Workspace agent-definition tag from `run --agent-name`.
    #[serde(default)]
    pub(crate) agent_name: Option<String>,
    #[serde(default)]
    pub(crate) pinned: bool,
    #[serde(default)]
    mail_worker: bool,
    state: Option<String>,
    attachments: Option<u64>,
}

pub(crate) enum AgentSpawnPurpose<'a> {
    Manual,
    Ticket(&'a str),
    Pinned,
    MailWorker { agent_id: &'a str },
}

fn has_pinned_instance(sessions: &[RunnerSession], name: &str) -> bool {
    sessions
        .iter()
        .any(|session| session.pinned && session.agent_name.as_deref() == Some(name))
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
    let output = tokio::process::Command::new(&state.cfg.aciddog_run_bin)
        .args(["sessions", "--json"])
        .output()
        .await
        .map_err(|e| ApiError::internal(format!("run aciddog-run sessions: {e}")))?;
    if !output.status.success() {
        return Err(ApiError::internal(format!(
            "aciddog-run sessions failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let parsed: RunnerSessionsOutput = serde_json::from_slice(&output.stdout)
        .map_err(|e| ApiError::internal(format!("invalid aciddog-run session output: {e}")))?;
    Ok(parsed
        .sessions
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

async fn workspace_agents(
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
struct AgentDefSaveReq {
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
    pinned: bool,
    #[serde(default = "default_task_worktree")]
    task_worktree: bool,
    /// Present when renaming: the definition being replaced.
    #[serde(default)]
    prev_name: Option<String>,
}

fn default_task_worktree() -> bool {
    true
}

async fn agent_def_save(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AgentDefSaveReq>,
) -> Result<Json<Value>, ApiError> {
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
        let vaults = crate::memory::list(&state.cfg)
            .await
            .map_err(|e| ApiError::internal(format!("validate memory grants: {e:#}")))?;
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
        let Some(provider) = crate::subman::provider_for_harness(&req.harness) else {
            return Err(ApiError::bad_request(format!(
                "harness '{}' does not use subscriptions",
                req.harness
            )));
        };
        crate::pkg::validate_name(sub)?;
        match crate::subman::account_exists(&state, provider, sub).await {
            Ok(true) => {}
            Ok(false) => {
                return Err(ApiError::bad_request(format!(
                    "no {provider} account named '{sub}' (see Settings → Accounts)"
                )));
            }
            Err(e) => {
                return Err(ApiError::bad_request(format!(
                    "cannot verify subscription '{sub}': {e:?}"
                )));
            }
        }
    }
    let root = state
        .sessions
        .workspace_root(&req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?;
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
    if system_prompt.is_some()
        && !matches!(
            req.harness.as_str(),
            "claude" | "codex" | "opencode" | "pi" | "omp"
        )
    {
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
        pinned: req.pinned,
        task_worktree: req.task_worktree,
    };
    let defs = tokio::task::spawn_blocking(move || {
        crate::workspace_store::upsert_agent(&root, def, prev_for_write.as_deref())?;
        Ok::<_, anyhow::Error>(crate::workspace_store::read(&root)?.agents)
    })
    .await
    .map_err(|e| ApiError::internal(format!("save agent: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("save agent: {e:#}")))?;
    let _ = crate::memory::revoke_agent(
        &state.cfg,
        &workspace_id,
        previous_name.as_deref().unwrap_or(&agent_name),
    )
    .await;
    state.agent_supervisor_notify.notify_one();
    Ok(Json(json!({"defs": defs})))
}

#[derive(Deserialize)]
struct MemoryVaultQuery {
    #[serde(default)]
    workspace_id: Option<String>,
}

async fn memory_vaults(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<MemoryVaultQuery>,
) -> Result<Json<Value>, ApiError> {
    let values = crate::memory::list(&state.cfg)
        .await
        .map_err(|e| ApiError::internal(format!("memory vaults: {e:#}")))?;
    let filtered = values
        .into_iter()
        .filter(|vault| {
            vault["scope"] == "global"
                || query
                    .workspace_id
                    .as_deref()
                    .is_some_and(|id| vault["workspace"].as_str() == Some(id))
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"vaults": filtered})))
}

#[derive(Deserialize)]
struct MemoryVaultReq {
    name: String,
    scope: String,
    #[serde(default)]
    workspace_id: Option<String>,
}

async fn memory_vault_create(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<MemoryVaultReq>,
) -> Result<Json<Value>, ApiError> {
    if !crate::workspace_store::valid_slug(&req.name) {
        return Err(ApiError::bad_request(
            "vault name must be a kebab-case slug",
        ));
    }
    let value = match req.scope.as_str() {
        "global" => crate::memory::create_global(&state.cfg, &req.name).await,
        "workspace" => {
            let workspace = req
                .workspace_id
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("workspace_id is required"))?;
            let root = state
                .sessions
                .workspace_root(workspace)
                .ok_or_else(|| ApiError::not_found(format!("workspace {workspace}")))?;
            let value =
                crate::memory::create_workspace(&state.cfg, workspace, &root, &req.name).await;
            if value.is_ok() {
                crate::workspace_store::add_vault(&root, &req.name)
                    .map_err(|e| ApiError::internal(format!("save workspace vault: {e:#}")))?;
            }
            value
        }
        _ => return Err(ApiError::bad_request("scope must be global or workspace")),
    }
    .map_err(|e| ApiError::internal(format!("create vault: {e:#}")))?;
    Ok(Json(value))
}

async fn memory_vault_delete(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<MemoryVaultReq>,
) -> Result<Json<Value>, ApiError> {
    let value = match req.scope.as_str() {
        "global" => {
            let value = crate::memory::remove_global(&state.cfg, &req.name).await;
            if value.is_ok() {
                let selector = format!("global/{}", req.name);
                for workspace in state.sessions.snapshot().workspaces {
                    let _ = crate::workspace_store::remove_vault_grants(
                        std::path::Path::new(&workspace.root),
                        &selector,
                    );
                }
            }
            value
        }
        "workspace" => {
            let workspace = req
                .workspace_id
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("workspace_id is required"))?;
            let root = state
                .sessions
                .workspace_root(workspace)
                .ok_or_else(|| ApiError::not_found(format!("workspace {workspace}")))?;
            let value = crate::memory::remove_workspace(&state.cfg, workspace, &req.name).await;
            if value.is_ok() {
                crate::workspace_store::delete_vault(&root, &req.name)
                    .map_err(|e| ApiError::internal(format!("save workspace vault: {e:#}")))?;
            }
            value
        }
        _ => return Err(ApiError::bad_request("scope must be global or workspace")),
    }
    .map_err(|e| ApiError::internal(format!("delete vault: {e:#}")))?;
    state.agent_supervisor_notify.notify_one();
    Ok(Json(value))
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
        let names = defs.iter().map(|def| def.name.clone()).collect::<Vec<_>>();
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
            if count == 0 {
                supervisor.mail_retries.remove(&retry_key);
                continue;
            }
            // Pinned and ordinary definition-owned sessions already run the
            // same idle mailbox driver; never race them with a worker.
            if def.pinned
                || live
                    .iter()
                    .any(|session| session.agent_name.as_deref() == Some(&def.name))
            {
                continue;
            }
            let now = std::time::Instant::now();
            let retry = supervisor
                .mail_retries
                .entry(retry_key)
                .or_insert(MailRetry {
                    last_unread: count,
                    attempts: 0,
                    next_spawn: now,
                });
            if count < retry.last_unread {
                retry.attempts = 0;
                retry.next_spawn = now;
            }
            retry.last_unread = count;
            if now < retry.next_spawn {
                continue;
            }
            let result = spawn_agent_definition(
                state,
                &workspace.id,
                &def,
                std::path::Path::new(&workspace.root),
                AgentSpawnPurpose::MailWorker { agent_id },
            )
            .await;
            retry.attempts = retry.attempts.saturating_add(1);
            let seconds = (1u64 << retry.attempts.min(8)).min(300);
            retry.next_spawn = now + std::time::Duration::from_secs(seconds);
            if let Err(error) = result {
                tracing::warn!(workspace = %workspace.id, agent = %def.name, error = ?error, retry_seconds = seconds, "start mail worker");
            }
        }
    }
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
struct AgentDefDeleteReq {
    workspace_id: String,
    name: String,
}

async fn agent_def_delete(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AgentDefDeleteReq>,
) -> Result<Json<Value>, ApiError> {
    let agent_name = req.name.clone();
    let delete_name = agent_name.clone();
    let workspace_id = req.workspace_id.clone();
    let root = state
        .sessions
        .workspace_root(&req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?;
    let defs = tokio::task::spawn_blocking(move || {
        crate::workspace_store::delete_agent(&root, &delete_name)?;
        Ok::<_, anyhow::Error>(crate::workspace_store::read(&root)?.agents)
    })
    .await
    .map_err(|e| ApiError::internal(format!("delete agent: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("delete agent: {e:#}")))?;
    let _ = crate::memory::revoke_agent(&state.cfg, &workspace_id, &agent_name).await;
    state.agent_supervisor_notify.notify_one();
    Ok(Json(json!({"defs": defs})))
}

#[derive(Deserialize)]
struct ScriptDefSaveReq {
    workspace_id: String,
    name: String,
    command: String,
    #[serde(default = "default_script_timeout_secs")]
    timeout_secs: u64,
    #[serde(default)]
    prev_name: Option<String>,
}

fn default_script_timeout_secs() -> u64 {
    crate::workspace_store::DEFAULT_SCRIPT_TIMEOUT_SECS
}

async fn script_def_save(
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
    let root = state
        .sessions
        .workspace_root(&req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?;
    let def = crate::workspace_store::ScriptDef {
        name: req.name,
        command: req.command.trim_end().to_string(),
        timeout_secs: req.timeout_secs,
    };
    let prev_name = req.prev_name;
    let scripts = tokio::task::spawn_blocking(move || {
        crate::workspace_store::upsert_script(&root, def, prev_name.as_deref())?;
        Ok::<_, anyhow::Error>(crate::workspace_store::read(&root)?.scripts)
    })
    .await
    .map_err(|e| ApiError::internal(format!("save script: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("save script: {e:#}")))?;
    Ok(Json(json!({"scripts": scripts})))
}

#[derive(Deserialize)]
struct ScriptDefDeleteReq {
    workspace_id: String,
    name: String,
}

async fn script_def_delete(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ScriptDefDeleteReq>,
) -> Result<Json<Value>, ApiError> {
    let root = state
        .sessions
        .workspace_root(&req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?;
    let name = req.name;
    let scripts = tokio::task::spawn_blocking(move || {
        crate::workspace_store::delete_script(&root, &name)?;
        Ok::<_, anyhow::Error>(crate::workspace_store::read(&root)?.scripts)
    })
    .await
    .map_err(|e| ApiError::internal(format!("delete script: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("delete script: {e:#}")))?;
    Ok(Json(json!({"scripts": scripts})))
}

#[derive(Deserialize)]
struct AgentSpawnReq {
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
async fn workspace_agent_spawn(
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
        &req.workspace_id,
        &root,
        req.repo.as_deref(),
        req.worktree.as_deref(),
        req.new_worktree.as_deref(),
    )
    .await?;

    // Definition-owned task/mail identities are single-consumer. Reuse a
    // pinned, worker, or manually started instance rather than allowing two
    // task bridges to drain the same mailbox concurrently.
    let _supervisor = state.agent_supervisor.lock().await;
    if let Some(existing) = runner_sessions(&state, &req.workspace_id)
        .await?
        .into_iter()
        .find(|session| session.agent_name.as_deref() == Some(&def.name))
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

pub(crate) async fn spawn_agent_definition(
    state: &AppState,
    workspace_id: &str,
    def: &crate::workspace_store::AgentDef,
    cwd: &std::path::Path,
    purpose: AgentSpawnPurpose<'_>,
) -> Result<Value, ApiError> {
    // Flags must precede the harness positional (trailing_var_arg).
    // --task-agent + the workspace env register the session with the task
    // daemon as (name, workspace), so it shows on the board and is assignable.
    let ticket = match purpose {
        AgentSpawnPurpose::Ticket(task) => Some(task),
        _ => None,
    };
    let registration_name = ticket.map_or_else(
        || def.name.clone(),
        |task| {
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let suffix = format!("-{task}-{:08x}", nonce as u32);
            let keep = 64usize.saturating_sub(suffix.len()).min(def.name.len());
            format!("{}{}", def.name[..keep].trim_end_matches('-'), suffix)
        },
    );
    let mut cmd = tokio::process::Command::new(&state.cfg.aciddog_run_bin);
    let workspace_root = state
        .sessions
        .workspace_root(workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace '{workspace_id}'")))?;
    cmd.arg("run")
        .args(["--detach", "--agent-name", &def.name])
        .args(["--task-agent", &registration_name])
        .env("ACIDDOG_TASK_WORKSPACE", workspace_id)
        .env(
            "ACIDDOG_CHAT_LOG_DIR",
            workspace_root.join(".aciddog/chat-logs"),
        )
        .current_dir(cwd)
        .stdin(std::process::Stdio::null());
    let memory_token = crate::memory::issue(&state.cfg, workspace_id, def)
        .await
        .map_err(|e| ApiError::internal(format!("issue memory capability: {e:#}")))?;
    if let Some(token) = memory_token {
        cmd.env("ACIDDOG_MEMORY_TOKEN", token)
            .env("ACIDDOG_MEMORY_SOCKET", &state.cfg.memory_sock);
    }
    if let Some(task) = ticket {
        cmd.env("ACIDDOG_TASK_TASK", task);
    }
    match purpose {
        AgentSpawnPurpose::Pinned => {
            cmd.env("ACIDDOG_PINNED_AGENT", "1");
        }
        AgentSpawnPurpose::MailWorker { agent_id } => {
            cmd.env("ACIDDOG_MAIL_WORKER", "1")
                .env("ACIDDOG_TASK_AGENT", agent_id);
        }
        AgentSpawnPurpose::Manual | AgentSpawnPurpose::Ticket(_) => {}
    }
    // Harness CLIs install into ~/.local/bin (the persistent volume), but the
    // bridge's own PATH under supervisord is the minimal system one. Pane
    // spawns fix this up in pty.rs; the headless spawn needs the same.
    if let Ok(home) = std::env::var("HOME") {
        let local_bin = format!("{home}/.local/bin");
        let path = std::env::var("PATH").unwrap_or_default();
        if !path.split(':').any(|p| p == local_bin) {
            cmd.env("PATH", format!("{local_bin}:{path}"));
        }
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
    let base_prompt = memory_prompt(def.prompt.as_deref(), &def.vaults);
    let prompt = ticket
        .map(|task| ticket_prompt(base_prompt.as_deref(), task))
        .or(base_prompt);
    if let Some(prompt) = &prompt {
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

    let output = tokio::time::timeout(std::time::Duration::from_secs(30), cmd.output())
        .await
        .map_err(|_| ApiError::internal("agent spawn timed out"))?
        .map_err(|e| ApiError::internal(format!("run aciddog-run: {e}")))?;
    if !output.status.success() {
        return Err(ApiError::internal(format!(
            "aciddog-run run --detach failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    let ready: Value = serde_json::from_slice(&output.stdout)
        .map_err(|e| ApiError::internal(format!("invalid detach output: {e}")))?;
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
    let instruction = format!("Memory is available through the `aciddog-memory` CLI. Your accessible vaults are:\n{vaults}\nUse `aciddog-memory memory get <vault> <name>`, `aciddog-memory search <query>`, and `aciddog-memory traverse <vault> <name>`. Only these vaults are authorized; the daemon will reject all others.");
    Some(match base.filter(|p| !p.trim().is_empty()) {
        Some(base) => format!("{}\n\n{}", base.trim_end(), instruction),
        None => instruction,
    })
}

fn ticket_prompt(base: Option<&str>, task: &str) -> String {
    let instruction = format!(
        "You are assigned ticket {task}. Run `aciddog-task task show {task}` now to read the full ticket (it lists the columns the card can move to and what each stage means). Work only on this ticket and record useful progress with `aciddog-task task log {task} \"<summary>\"`. When your stage is complete, hand the card on with `aciddog-task task move {task} <column-id>` (the board's rightmost column completes it). If you are stuck and need a human, run `aciddog-task task block {task} --reason \"<why>\"` or ask questions with `aciddog-task task ask {task} \"<question>\"` — asking blocks the card until the user answers."
    );
    match base.filter(|p| !p.trim().is_empty()) {
        Some(base) => format!("{}\n\n{}", base.trim_end(), instruction),
        None => instruction,
    }
}

#[derive(Deserialize)]
struct AgentStopReq {
    workspace_id: String,
    pid: u32,
}

async fn workspace_agent_stop(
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
    let output = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        tokio::process::Command::new(&state.cfg.aciddog_run_bin)
            .args(["stop", "--session", &req.pid.to_string()])
            .output(),
    )
    .await
    .map_err(|_| ApiError::internal("agent stop timed out"))?
    .map_err(|e| ApiError::internal(format!("run aciddog-run stop: {e}")))?;
    if !output.status.success() {
        return Err(ApiError::internal(format!(
            "aciddog-run stop failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct AgentAttachReq {
    workspace_id: String,
    pid: u32,
    #[serde(default)]
    tab_id: Option<String>,
}

async fn workspace_agent_attach(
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
        subman_login: None,
    })?;
    Ok(Json(pane))
}

async fn workspace_rename(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<WorkspaceIdReq>,
) -> Result<StatusCode, ApiError> {
    let name = req
        .name
        .ok_or_else(|| ApiError::bad_request("missing 'name'"))?;
    state.sessions.rename_workspace(&req.workspace_id, name)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct TabCreateReq {
    workspace_id: String,
    #[serde(default)]
    name: Option<String>,
}

async fn tab_create(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TabCreateReq>,
) -> Result<Json<Value>, ApiError> {
    let id = state.sessions.create_tab(&req.workspace_id, req.name)?;
    Ok(Json(json!({ "tab_id": id })))
}

#[derive(Deserialize)]
struct TabIdReq {
    tab_id: String,
    #[serde(default)]
    name: Option<String>,
}

async fn tab_close(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TabIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.close_tab(&req.tab_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn tab_rename(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TabIdReq>,
) -> Result<StatusCode, ApiError> {
    let name = req
        .name
        .ok_or_else(|| ApiError::bad_request("missing 'name'"))?;
    state.sessions.rename_tab(&req.tab_id, name)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct PaneOpenReq {
    tab_id: String,
    kind: PaneKind,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    target: Option<SplitTarget>,
    /// Launch `aciddog-run run <harness>` in the pane instead of the shell.
    #[serde(default)]
    agent: Option<String>,
    /// Launch `aciddog-subman login <provider> --name <name>` in the pane
    /// (interactive subscription login). Mutually exclusive with `agent`.
    #[serde(default)]
    subman_login: Option<SubmanLogin>,
}

async fn pane_open(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneOpenReq>,
) -> Result<Json<crate::sessions::Pane>, ApiError> {
    let pane = state.sessions.open_pane(OpenPane {
        tab_id: req.tab_id,
        kind: req.kind,
        cwd: req.cwd.map(PathBuf::from),
        url: req.url,
        target: req.target,
        agent: req.agent,
        subman_login: req.subman_login,
    })?;
    Ok(Json(pane))
}

#[derive(Deserialize)]
struct PaneIdReq {
    pane_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

async fn pane_close(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.close_pane(&req.pane_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn pane_rename(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    let title = req
        .title
        .ok_or_else(|| ApiError::bad_request("missing 'title'"))?;
    state.sessions.rename_pane(&req.pane_id, title)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn pane_focus(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.focus_pane(&req.pane_id)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct PaneMoveReq {
    pane_id: String,
    /// Destination tab; omitted → a new tab in the pane's workspace.
    #[serde(default)]
    to_tab_id: Option<String>,
    /// Where in the destination tree; omitted → focused/first leaf, row-after.
    #[serde(default)]
    target: Option<SplitTarget>,
}

/// Returns the destination tab id so the client can select the (possibly
/// newly created) tab without guessing.
async fn pane_move(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneMoveReq>,
) -> Result<Json<Value>, ApiError> {
    let tab_id = state
        .sessions
        .move_pane(&req.pane_id, req.to_tab_id.as_deref(), req.target)?;
    Ok(Json(json!({ "tab_id": tab_id })))
}

async fn pane_set_url(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    let url = req
        .url
        .ok_or_else(|| ApiError::bad_request("missing 'url'"))?;
    state.sessions.set_pane_url(&req.pane_id, url)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct RatioReq {
    tab_id: String,
    split_id: u64,
    ratio: f32,
}

async fn layout_ratio(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RatioReq>,
) -> Result<StatusCode, ApiError> {
    state
        .sessions
        .set_ratio(&req.tab_id, req.split_id, req.ratio)?;
    Ok(StatusCode::NO_CONTENT)
}

/* ---------------------------- agent: image ------------------------------ */

#[derive(Deserialize)]
struct ImageReq {
    pane_id: String,
    #[serde(default)]
    filename: Option<String>,
    data_base64: String,
}

/// Accept a pasted image from the browser, write it to the pastes dir, and
/// type its path into the pane's shell (agents attach an image by path).
async fn agent_image(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ImageReq>,
) -> Result<Json<Value>, ApiError> {
    // Accept a bare base64 string or a full `data:...;base64,...` URL.
    let b64 = req
        .data_base64
        .rsplit_once(",")
        .map(|(_, d)| d)
        .unwrap_or(&req.data_base64);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| ApiError::bad_request(format!("bad image data: {e}")))?;

    let name = sanitize_filename(req.filename.as_deref());
    tokio::fs::create_dir_all(&state.cfg.pastes_dir)
        .await
        .map_err(|e| ApiError::internal(format!("pastes dir: {e}")))?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = state.cfg.pastes_dir.join(format!("{ms}-{name}"));
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| ApiError::internal(format!("write image: {e}")))?;

    let path_str = path.display().to_string();
    state
        .sessions
        .write_to_pane(&req.pane_id, format!("{path_str} ").as_bytes())?;

    Ok(Json(json!({ "path": path_str })))
}

/* --------------------------- desktop: ensure ---------------------------- */

#[derive(Deserialize)]
struct EnsureReq {
    workspace_id: String,
}

/// Ensure the isolated desktop for a workspace is running; returns the display
/// number the browser uses as the websockify `?token`.
async fn desktop_ensure(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<EnsureReq>,
) -> Result<Json<Value>, ApiError> {
    match desktop::ensure_for_workspace(&state.desktops, &state.sessions, &req.workspace_id).await {
        Some(n) => Ok(Json(json!({ "number": n }))),
        None => Err(ApiError::not_found("workspace not found")),
    }
}

fn sanitize_filename(name: Option<&str>) -> String {
    let base = name
        .and_then(|n| n.rsplit(['/', '\\']).next())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("paste.png");
    base.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_defaults_and_strips_paths() {
        assert_eq!(sanitize_filename(None), "paste.png");
        assert_eq!(sanitize_filename(Some("")), "paste.png");
        assert_eq!(sanitize_filename(Some("   ")), "paste.png");
        assert_eq!(sanitize_filename(Some("shot.png")), "shot.png");
        assert_eq!(sanitize_filename(Some("/etc/passwd")), "passwd");
        assert_eq!(
            sanitize_filename(Some("..\\..\\evil sh.png")),
            "evil_sh.png"
        );
        assert_eq!(sanitize_filename(Some("a/b/c.jpg")), "c.jpg");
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
}
