//! The bridge's HTTP surface, merged into forge-server's router: health, the
//! session/state API, per-pane terminal WebSockets, files/git, plugins, the
//! preview-cookie gate, and desktop lifecycle. Login, JWT issuance, the event
//! stream (`/api/events` + `/api/ws`) and the VNC widget are forge-server's.
//! Everything here requires a valid forge JWT (via [`AuthUser`]) except health.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, FromRef};
use axum::routing::{get, post};
use axum::Router;

use crate::config::Config;
use crate::desktop::Desktops;
use crate::files;
use crate::pkg;
use crate::sessions::Sessions;
use crate::subman;
use crate::taskman;
use crate::term;

mod agents;
mod misc;
mod panes;
pub(crate) mod policy;
mod vaults;
mod workspace;

pub(crate) use agents::{
    agent_defs, ensure_pinned_agent, reconcile_agents, runner_sessions, runner_sessions_all,
    script_defs, spawn_agent_definition, stop_runner_session, AgentSpawnPurpose,
};
pub use misc::PREVIEW_COOKIE;

/// Shared axum state for the bridge's own routes: config, the live
/// per-workspace desktops, and the session store.
#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub desktops: Desktops,
    pub sessions: Arc<Sessions>,
    pub pkg_lock: pkg::PkgLock,
    pub subman_lock: subman::SubmanLock,
    /// Per-repo git mutation locks. The workspace.wcl rewrite lock that used
    /// to live beside them is `workspace_store::mutate`'s now (#39), per root
    /// and held by every writer rather than by three handlers.
    pub git_locks: crate::gitrepo::GitLocks,
    /// Whether the aciddog-task daemon connection is currently up.
    pub taskd_available: tokio::sync::watch::Receiver<bool>,
    pub agent_supervisor: Arc<tokio::sync::Mutex<AgentSupervisorState>>,
    pub agent_supervisor_notify: Arc<tokio::sync::Notify>,
    /// Task+column keys with a column script currently running.
    pub script_runs: Arc<tokio::sync::Mutex<HashSet<String>>>,
    /// Workspace test runs: live buffers + persisted history.
    pub tests: crate::testrunner::TestRuns,
    /// Cron scheduler bookkeeping (running flags + fire anchors).
    pub crons: crate::cron::CronRuntime,
    /// Serializes UI-owned aciddog-run harness-default writes.
    pub runner_config_lock: Arc<tokio::sync::Mutex<()>>,
    /// Capability tokens issued to agent definitions granted API access.
    pub api_tokens: crate::apigrant::ApiTokens,
    /// Self-update runs: binary hot-swaps and container swaps.
    pub updates: crate::selfupdate::UpdateRuns,
    /// The previous CPU counter reading, for the dashboard's Resources card.
    /// A percentage is a delta, and one request cannot take two samples
    /// without sleeping in the handler — so the predecessor lives here.
    pub cpu_sampler: crate::overview::CpuTracker,
}

/// **The definition-save shape, once** (#39).
///
/// Six modules held a copy of it — `routes::agents` twice over, `cron`,
/// `testrunner`, `gitrepo` and `pkg_sync` — and each copy was: resolve the
/// workspace root, `spawn_blocking` the store call, map the join failure to a
/// 500 and the store failure to a 400, re-read the file for the response, then
/// choose (or forget) a snapshot refresh and a supervisor notify. The copying
/// is what let the last of those drift; see [`apply_save_effects`].
///
/// `edit` runs on the blocking pool with the workspace already parsed and the
/// file locked, so a save costs **one** parse: the returned
/// [`crate::workspace_store::StoredWorkspace`] is what the handler answers
/// with and what
/// [`apply_save_effects`] publishes.
///
/// `what` is the operator-facing verb phrase both error arms are prefixed with
/// — "save cron", "delete repo" — kept as a parameter because it is the one
/// thing in here that is genuinely the *handler's* and not the kind's.
///
/// **The effects are deliberately not applied here.** They are a separate
/// call because one handler needs work between the write and them:
/// `agent_def_save` revokes the capabilities the save narrowed *before*
/// notifying, or the supervisor can spawn a pinned instance whose brand-new
/// token the revocation then takes away.
pub(crate) async fn save_defs<T>(
    state: &AppState,
    workspace_id: &str,
    what: &'static str,
    edit: impl FnOnce(&mut crate::workspace_store::StoredWorkspace) -> anyhow::Result<T>
        + Send
        + 'static,
) -> Result<(crate::workspace_store::StoredWorkspace, T), crate::error::ApiError>
where
    T: Send + 'static,
{
    use crate::error::ApiError;
    let root = state
        .sessions
        .workspace_root(workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {workspace_id}")))?;
    tokio::task::spawn_blocking(move || crate::workspace_store::mutate(&root, edit))
        .await
        .map_err(|e| ApiError::internal(format!("{what}: {e}")))?
        .map_err(|e| ApiError::bad_request(format!("{what}: {e:#}")))
}

/// Wake whatever the saved kind is read by — and nothing else, and never by
/// the handler's choice.
///
/// The kind answers both halves through `BlockKind::EFFECTS`; the handler
/// supplies only which kind it saved, as a turbofish. Read [`Effects`] for
/// what the two consumers are and which kinds each has.
///
/// [`Effects`]: crate::workspace_store::blockkind::Effects
pub(crate) fn apply_save_effects<K: crate::workspace_store::blockkind::BlockKind>(
    state: &AppState,
    workspace_id: &str,
    stored: &crate::workspace_store::StoredWorkspace,
) {
    if let Some(reason) = K::EFFECTS.snapshot {
        state
            .sessions
            .publish_workspace_defs(workspace_id, stored, reason);
    }
    if K::EFFECTS.supervisor {
        state.agent_supervisor_notify.notify_one();
    }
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
    // The policy layer wraps every bridge route: it resolves agent API
    // capabilities and refuses anything outside a workspace-scoped grant.
    // forge's own routes (login, /api/ws, /api/events, /api/desktop/vnc,
    // /api/health) sit outside it and reject agent tokens through forge's
    // middleware — `aciddog events` is therefore user-only.
    let policy = axum::middleware::from_fn_with_state(state.clone(), policy::enforce);
    Router::new()
        // forge-server owns `/api/health` (liveness + auth_enabled); this is the
        // bridge's own info surface (features, preview default, tunnel URL).
        .route("/api/bridge/info", get(misc::bridge_info))
        .route(
            "/api/remote-control/call",
            post(crate::remote_control::admin_call),
        )
        .route(
            "/api/remote-control/connect",
            get(crate::remote_control::reverse_ws),
        )
        .route(
            "/api/remote-control/endpoint/install-ssh",
            post(crate::remote_control::install_ssh),
        )
        // The container-global dashboard snapshot (every workspace at once).
        .route("/api/overview", get(crate::overview::overview_handler))
        // Session state + mutations (the bridge owns the model).
        .route("/api/state", get(workspace::state_snapshot))
        .route("/api/workspace/create", post(workspace::workspace_create))
        .route("/api/workspace/close", post(workspace::workspace_close))
        .route("/api/workspace/rename", post(workspace::workspace_rename))
        .route("/api/workspace/agents", get(agents::workspace_agents))
        .route(
            "/api/workspace/agent/attach",
            post(agents::workspace_agent_attach),
        )
        .route(
            "/api/workspace/agent/spawn",
            post(agents::workspace_agent_spawn),
        )
        .route(
            "/api/workspace/agent/stop",
            post(agents::workspace_agent_stop),
        )
        .route(
            "/api/workspace/agent/clear_auth",
            post(agents::workspace_agent_clear_auth),
        )
        .route(
            "/api/workspace/agent/input",
            post(agents::workspace_agent_input),
        )
        .route("/api/chatlogs", get(crate::chatlogs::list_handler))
        .route("/api/chatlogs/read", get(crate::chatlogs::read_handler))
        .route("/api/chatlogs/asset", get(crate::chatlogs::asset_handler))
        .route(
            "/api/chatlogs/delete",
            post(crate::chatlogs::delete_handler),
        )
        .route(
            "/api/workspace/agent_def/save",
            post(agents::agent_def_save),
        )
        .route(
            "/api/workspace/agent_def/delete",
            post(agents::agent_def_delete),
        )
        .route(
            "/api/runner/harness-defaults",
            get(crate::runner_defaults::list_handler),
        )
        .route(
            "/api/runner/harness-default",
            post(crate::runner_defaults::save_handler),
        )
        .route(
            "/api/workspace/script_def/save",
            post(agents::script_def_save),
        )
        .route(
            "/api/workspace/script_def/delete",
            post(agents::script_def_delete),
        )
        .route(
            "/api/workspace/test_def/save",
            post(crate::testrunner::def_save_handler),
        )
        .route(
            "/api/workspace/test_def/delete",
            post(crate::testrunner::def_delete_handler),
        )
        .route(
            "/api/workspace/cron_def/save",
            post(crate::cron::def_save_handler),
        )
        .route(
            "/api/workspace/cron_def/delete",
            post(crate::cron::def_delete_handler),
        )
        .route("/api/cron/run", post(crate::cron::run_handler))
        .route("/api/test/run", post(crate::testrunner::run_handler))
        .route("/api/test/cancel", post(crate::testrunner::cancel_handler))
        .route("/api/test/runs", get(crate::testrunner::runs_handler))
        .route("/api/test/output", get(crate::testrunner::output_handler))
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
        // Self-update: binary hot-swap (Phase 1) and container swap (Phase 2).
        // Installation-wide by definition — see the `policy.rs` rule table.
        .route("/api/update/status", get(crate::selfupdate::status_handler))
        .route("/api/update/runs", get(crate::selfupdate::runs_handler))
        .route("/api/update/output", get(crate::selfupdate::output_handler))
        .route("/api/update/run", post(crate::selfupdate::run_handler))
        .route("/api/update/stage", post(crate::selfupdate::stage_handler))
        .route(
            "/api/update/confirm",
            post(crate::selfupdate::confirm_handler),
        )
        .route(
            "/api/update/rollback",
            post(crate::selfupdate::rollback_handler),
        )
        .route("/api/memory/vaults", get(vaults::memory_vaults))
        .route(
            "/api/memory/vault/create",
            post(vaults::memory_vault_create),
        )
        .route(
            "/api/memory/vault/delete",
            post(vaults::memory_vault_delete),
        )
        // Vault contents, for the graph viewer (Settings → Global vaults and
        // Workspace Settings → Vaults). Installation-wide in policy.rs.
        .route("/api/memory/graph", get(vaults::memory_graph))
        .route("/api/memory/node", get(vaults::memory_node))
        .route("/api/memory/node/save", post(vaults::memory_node_save))
        .route("/api/memory/node/delete", post(vaults::memory_node_delete))
        .route("/api/memory/link/add", post(vaults::memory_link_add))
        .route("/api/memory/link/delete", post(vaults::memory_link_delete))
        .route("/api/memory/search", get(vaults::memory_search))
        .route("/api/tab/create", post(panes::tab_create))
        .route("/api/tab/close", post(panes::tab_close))
        .route("/api/tab/rename", post(panes::tab_rename))
        .route("/api/pane/open", post(panes::pane_open))
        .route("/api/pane/close", post(panes::pane_close))
        .route("/api/pane/rename", post(panes::pane_rename))
        .route("/api/pane/focus", post(panes::pane_focus))
        .route("/api/pane/move", post(panes::pane_move))
        .route("/api/pane/set_url", post(panes::pane_set_url))
        .route("/api/layout/ratio", post(panes::layout_ratio))
        // Terminal byte stream (auth handled inside: WS needs close codes).
        .route("/api/term/{pane_id}", get(term::term_ws))
        // Mint the path-scoped preview cookie after a forge login (iframe
        // subresources can't carry a Bearer header).
        .route("/api/preview/session", post(misc::preview_session))
        .route(
            "/api/agent/image",
            post(misc::agent_image).layer(DefaultBodyLimit::max(IMAGE_BODY_LIMIT)),
        )
        .route("/api/desktop/ensure", post(misc::desktop_ensure))
        // Inbound webhooks (workspace.wcl `webhook` blocks → task-daemon
        // mail). Deliberately no AuthUser: external senders can't carry a
        // forge JWT — each hook is authenticated by its own HMAC/token
        // secret, enforced even in open mode (see webhook.rs).
        .route(
            "/api/webhook/{workspace}/{hook}",
            post(crate::webhook::deliver_handler)
                .layer(DefaultBodyLimit::max(crate::webhook::WEBHOOK_BODY_LIMIT)),
        )
        // Endpoint-binary download for machines being onboarded. Deliberately
        // no AuthUser (webhook precedent): the caller is `curl` on a fresh
        // machine that can't hold a forge JWT. Access is gated on a valid,
        // unexpired pairing code instead, checked (without consuming it)
        // against the remote-control daemon (see remote_control.rs).
        .route(
            "/api/remote-control/endpoint-binary/{arch}",
            get(crate::remote_control::endpoint_binary),
        )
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
        .route(
            "/api/repo/worktree/sweep",
            post(crate::gitrepo::worktree_sweep_handler),
        )
        // Settings: package/harness manager (shells out to aciddog-pkg).
        .route("/api/pkg/harnesses", get(pkg::harnesses_handler))
        .route(
            "/api/pkg/harness/install",
            post(pkg::harness_install_handler),
        )
        .route("/api/pkg/harness/update", post(pkg::harness_update_handler))
        .route("/api/pkg/harness/job", get(pkg::job_handler))
        // Playwright CLI + browser manager (Settings → Playwright).
        .route(
            "/api/playwright/status",
            get(crate::playwright::status_handler),
        )
        .route(
            "/api/playwright/cli/install",
            post(crate::playwright::cli_install_handler),
        )
        .route(
            "/api/playwright/browser/install",
            post(crate::playwright::browser_install_handler),
        )
        .route(
            "/api/playwright/browser/remove",
            post(crate::playwright::browser_remove_handler),
        )
        .route("/api/playwright/job", get(pkg::job_handler))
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
            "/api/pkg/draft/github/repos",
            get(crate::pkgdraft::github_repos_handler),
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
        .route("/api/subman/harnesses", post(subman::harnesses_handler))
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
        .route("/api/task/archived", get(taskman::archived_handler))
        .route(
            "/api/task/archive_column",
            post(taskman::task_archive_column_handler),
        )
        .route("/api/task/unarchive", post(taskman::task_unarchive_handler))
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
        .route(
            "/api/task/worklog",
            // Worklog entries may carry an inline file attachment.
            post(taskman::worklog_handler).layer(DefaultBodyLimit::max(IMAGE_BODY_LIMIT)),
        )
        .route(
            "/api/task/attachment/add",
            post(taskman::attachment_add_handler).layer(DefaultBodyLimit::max(IMAGE_BODY_LIMIT)),
        )
        .route(
            "/api/task/attachment/get",
            post(taskman::attachment_get_handler),
        )
        .route(
            "/api/task/attachment/update",
            post(taskman::attachment_update_handler).layer(DefaultBodyLimit::max(IMAGE_BODY_LIMIT)),
        )
        .route(
            "/api/task/attachment/remove",
            post(taskman::attachment_remove_handler),
        )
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
        .route(
            "/api/task/mailbox/send",
            // Mail may carry inline file attachments.
            post(taskman::mail_send_handler).layer(DefaultBodyLimit::max(IMAGE_BODY_LIMIT)),
        )
        .route("/api/task/mailbox/ack", post(taskman::mail_ack_handler))
        .route(
            "/api/task/mailbox/archive",
            post(taskman::mail_archive_handler),
        )
        .route(
            "/api/task/mailbox/unarchive",
            post(taskman::mail_unarchive_handler),
        )
        .route(
            "/api/task/mailbox/attachment/get",
            post(taskman::mail_attachment_get_handler),
        )
        .route("/api/task/chats", get(taskman::chats_handler))
        .route("/api/task/chat", get(taskman::chat_get_handler))
        .route("/api/task/chat/create", post(taskman::chat_create_handler))
        .route("/api/task/chat/post", post(taskman::chat_post_handler))
        .route("/api/task/chat/close", post(taskman::chat_close_handler))
        // Web-pane preview proxy (all methods; gated on the preview cookie).
        .route(
            "/preview/{*target}",
            axum::routing::any(crate::preview::handle),
        )
        .layer(policy)
        .with_state(state)
}

#[cfg(test)]
pub(crate) mod testkit {
    //! The whole application — state, router and middleware — stood up over
    //! the fake PTY host, shared by every route module's tests (#33).
    //!
    //! **Requests go through [`super::router`], never into a handler
    //! directly.** That is what the API-grant suite has always needed (its
    //! bespoke harness is now this one), and it is the only way the pane and
    //! tab suites can see the parts of a handler that are *not* the store
    //! call it wraps: the missing-field 400s, the `{tab_id}` answer bodies,
    //! the `SessionError` → HTTP status mapping, and `pane_open`'s detached
    //! desktop ensure. It also means a duplicate route or a handler whose
    //! extractors stop composing fails every test here rather than at boot.
    //!
    //! **Nothing forks.** `Sessions::with_pty_host` takes the recording
    //! [`FakePtyHost`] (#17), so `create_workspace`'s seed terminal and every
    //! `pane/open` under test are *recorded* instead of run — the policy
    //! suite used to leave two real shells per harness — and what a pane
    //! would have run becomes assertable through [`Harness::pty`].
    //!
    //! What a fake-based route test still cannot catch (#25): `SpawnRecord`
    //! keeps what the store passed and drops `workspace_root` and `path`, so
    //! cwd confinement and the PATH prepend are provable only through the
    //! real host and `workspace_spawn`'s own tests. Do not read a green run
    //! here as covering either.

    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use axum::body::Body;
    use axum::http::{Method, Request, StatusCode};
    use serde_json::Value;
    use tower::ServiceExt;

    use crate::sessions::fakepty::FakePtyHost;
    use crate::workspace_store::{AgentDef, ApiGrant, ApiScope};

    use super::AppState;

    /// Two workspaces, always: the API-grant suite's entire subject is what a
    /// grant over the first must not reach in the second, and a suite that
    /// only ever had one could not tell "scoped" from "allowed everything".
    const WORKSPACE_NAMES: [&str; 2] = ["alpha", "beta"];

    /// The user the minted forge JWT names. Nothing checks it — the bridge's
    /// own routes validate the signature and take `Caller::User` from that —
    /// but a request that arrives as somebody is closer to a real one.
    const USER: &str = "tester";

    pub(crate) struct Harness {
        pub(crate) router: axum::Router,
        pub(crate) state: AppState,
        /// Every spawn the store asked for, for tests whose subject is the
        /// process a pane would have hosted.
        pub(crate) pty: Arc<FakePtyHost>,
        /// The ids of [`WORKSPACE_NAMES`], in order.
        pub(crate) workspaces: Vec<String>,
        user_token: String,
        run_calls: PathBuf,
        _temp: tempfile::TempDir,
    }

    /// The application with per-workspace desktops off — `Config::for_tests`'
    /// default, the shipped default outside the container, and what every
    /// test that is not about the desktop wants.
    pub(crate) fn harness() -> Harness {
        build(false)
    }

    /// …and with the desktop feature on, which is what `pane_open` gates its
    /// detached `desktop::ensure_for_workspace` on. Handle with care: a real
    /// ensure runs `desktop-up`, which inside the container is a real binary
    /// that starts an X server — see the pane suite's desktop test for how it
    /// is caught before it gets there.
    pub(crate) fn harness_with_desktop() -> Harness {
        build(true)
    }

    fn build(feature_desktop: bool) -> Harness {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let (run_bin, run_calls) = recording_run_bin(&root);
        let mut cfg = crate::config::Config::for_tests(&root, Some("x".repeat(32)));
        cfg.aciddog_run_bin = run_bin.to_string_lossy().into_owned();
        cfg.feature_desktop = feature_desktop;
        let cfg = std::sync::Arc::new(cfg);
        std::fs::create_dir_all(&cfg.workspaces_dir).unwrap();
        let bus = forge_server::EventBus::new();
        let pty = Arc::new(FakePtyHost::default());
        let (sessions, _exit) = crate::sessions::Sessions::with_pty_host(
            pty.clone(),
            cfg.shell.clone(),
            cfg.scrollback_bytes,
            cfg.home.clone(),
            cfg.fs_root.clone(),
            cfg.aciddog_run_bin.clone(),
            // The real name, like the store's own fixtures since #17: the
            // fake forks nothing, so a login pane's argv is assertable
            // instead of being a path chosen to fail closed.
            "aciddog-subman".into(),
            cfg.gitcred_dir.clone(),
            bus.clone(),
            Some(cfg.workspaces_dir.clone()),
            // One flag, one meaning: the feature that makes the routes ensure
            // a desktop is the feature that makes the store export DISPLAY.
            feature_desktop,
        );
        let workspaces = WORKSPACE_NAMES
            .iter()
            .map(|name| {
                sessions
                    .create_workspace(Some((*name).to_string()), None)
                    .unwrap()
            })
            .collect();
        let (_taskd_tx, taskd_available) = tokio::sync::watch::channel(false);
        let state = AppState {
            cfg: cfg.clone(),
            desktops: crate::desktop::new_tracker(),
            sessions,
            pkg_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            subman_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            git_locks: crate::gitrepo::GitLocks::default(),
            taskd_available,
            agent_supervisor: std::sync::Arc::new(tokio::sync::Mutex::new(Default::default())),
            agent_supervisor_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            script_runs: std::sync::Arc::new(tokio::sync::Mutex::new(Default::default())),
            runner_config_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            tests: crate::testrunner::TestRuns::new(cfg.clone(), bus.clone()),
            crons: crate::cron::CronRuntime::default(),
            api_tokens: crate::apigrant::ApiTokens::ephemeral(),
            updates: crate::selfupdate::UpdateRuns::new(cfg.clone(), bus.clone()),
            cpu_sampler: crate::overview::CpuTracker::default(),
        };
        Harness {
            router: super::router(state.clone()),
            user_token: mint_user_token(&cfg),
            state,
            pty,
            workspaces,
            run_calls,
            _temp: temp,
        }
    }

    /// A recording `aciddog-run` inside the test's own tempdir. Routes under
    /// test shell out to `aciddog-run sessions --json`, and the real binary
    /// answers about the *live machine* — these assertions would then depend
    /// on what happens to be running on the host, one route change away from
    /// being a mutating call (t-baa63c101d9f). The stub records its argv and
    /// answers with an empty session list.
    ///
    /// Note this is the *shell-out* path, not the PTY one: an agent pane
    /// reaches the same binary through [`FakePtyHost`] and never runs it.
    ///
    /// The write goes through [`crate::config::testing::write_executable`]
    /// rather than `fs::write` + `set_permissions`, because this stub is
    /// exec'd: on Linux `execve` refuses a file open for writing *anywhere*,
    /// and `fork` shares the file description, so a handle open here for
    /// microseconds leaks into every child another test's thread spawns and
    /// the exec fails `ETXTBSY`. #22 measured it and wrote the helper; its
    /// header is the long version.
    fn recording_run_bin(dir: &Path) -> (PathBuf, PathBuf) {
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join("aciddog-run");
        let calls = bin_dir.join("calls");
        crate::config::testing::write_executable(
            &bin,
            &format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {calls}\n\
                 if [ \"$1\" = sessions ]; then echo '{{\"sessions\":[]}}'; fi\nexit 0\n",
                calls = calls.display()
            ),
        );
        (bin, calls)
    }

    /// A forge JWT, minted the way forge's own login route mints one, so the
    /// bridge's `AuthUser` validates it exactly as it validates a browser's.
    /// Auth stays *on* in every harness: open mode would let a request with
    /// no credential at all through and quietly stop testing the extractor.
    fn mint_user_token(cfg: &crate::config::Config) -> String {
        use forge_server::auth::jwt::{encode_token, Claims};
        let secret = cfg.jwt_secret.as_deref().expect("the harness sets one");
        let claims = Claims::new(USER, Vec::new(), cfg.token_ttl_secs, None);
        encode_token(&claims, secret).unwrap()
    }

    fn def(scope: ApiScope) -> AgentDef {
        AgentDef {
            name: "meta".into(),
            harness: "claude".into(),
            model: None,
            prompt: None,
            system_prompt: None,
            system_prompt_mode: None,
            subscription: None,
            vaults: Vec::new(),
            disabled_tools: Vec::new(),
            remotes: Vec::new(),
            api: Some(ApiGrant { scope }),
            pinned: false,
            task_worktree: true,
            mailbox: true,
            leader: false,
        }
    }

    impl Harness {
        /// Every `aciddog-run` invocation the routes made, one argv per line.
        pub(crate) fn run_calls(&self) -> Vec<String> {
            std::fs::read_to_string(&self.run_calls)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        /// A capability token for an agent instance whose definition was
        /// granted `scope` over `workspace`.
        pub(crate) fn token(&self, workspace: &str, scope: ApiScope) -> String {
            self.state
                .api_tokens
                .issue(workspace, &def(scope), "meta-1")
                .unwrap()
        }

        pub(crate) async fn get(&self, uri: &str, token: Option<&str>) -> (StatusCode, String) {
            self.send(Method::GET, uri, token, None).await
        }

        pub(crate) async fn post(&self, uri: &str, token: Option<&str>, body: Value) -> StatusCode {
            self.send(Method::POST, uri, token, Some(body)).await.0
        }

        /// As a logged-in human — the caller every pane and tab route is for.
        /// Answers with the body too: those routes' bodies *are* the contract
        /// (`{tab_id}`, the `Pane`), unlike the policy suite's, where the
        /// status is the whole answer.
        pub(crate) async fn user_get(&self, uri: &str) -> (StatusCode, String) {
            self.get(uri, Some(&self.user_token)).await
        }

        pub(crate) async fn user_post(&self, uri: &str, body: Value) -> (StatusCode, String) {
            self.send(Method::POST, uri, Some(&self.user_token), Some(body))
                .await
        }

        /// `GET /api/state` as a user, parsed. Route tests read their effect
        /// back off the same snapshot the browser does rather than reaching
        /// into the store, so a mutation that never reaches the wire fails.
        pub(crate) async fn snapshot(&self) -> Value {
            let (status, body) = self.user_get("/api/state").await;
            assert_eq!(status, StatusCode::OK, "{body}");
            serde_json::from_str(&body).unwrap()
        }

        pub(crate) async fn send(
            &self,
            method: Method,
            uri: &str,
            token: Option<&str>,
            body: Option<Value>,
        ) -> (StatusCode, String) {
            let mut builder = Request::builder().method(method).uri(uri);
            if let Some(token) = token {
                builder = builder.header("Authorization", format!("Bearer {token}"));
            }
            let request = match body {
                Some(body) => builder
                    .header("Content-Type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
                None => builder.body(Body::empty()).unwrap(),
            };
            let response = self.router.clone().oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    }
}

/// The definition-save shape, through the real router (#39).
///
/// These are cost and effect assertions, not store assertions: their subject
/// is what a *handler* does around the one store call, which is exactly where
/// the six copies drifted and exactly what `workspace_store`'s own suite
/// cannot see.
#[cfg(test)]
mod tests {
    use axum::http::StatusCode;
    use serde_json::json;

    use super::testkit::{harness, Harness};

    /// Did the supervisor get woken? `Notify::notify_one` stores a permit when
    /// nobody is waiting, and a `notified()` created afterwards consumes it —
    /// so a short timeout is a truthful "was one stored", and the positive
    /// case costs no wall-clock time.
    async fn notified(h: &Harness) -> bool {
        tokio::time::timeout(
            std::time::Duration::from_millis(50),
            h.state.agent_supervisor_notify.notified(),
        )
        .await
        .is_ok()
    }

    fn root(h: &Harness) -> std::path::PathBuf {
        h.state.sessions.workspace_root(&h.workspaces[0]).unwrap()
    }

    /// **A save parses `workspace.wcl` once**, counted end to end from the
    /// wire — which is the only place the count was ever four. The store's own
    /// `a_store_mutation_parses_the_file_once` covers one wrapper; this covers
    /// the wrapper *plus* the handler's read-back for the response *plus* the
    /// snapshot refresh, which is where the other three lived.
    #[tokio::test]
    async fn a_definition_save_parses_the_file_once() {
        let h = harness();
        let workspace = h.workspaces[0].clone();
        let dir = root(&h);
        for (label, uri, body) in [
            (
                "script save",
                "/api/workspace/script_def/save",
                json!({"workspace_id": workspace, "name": "report",
                       "command": "just report"}),
            ),
            (
                "cron save",
                "/api/workspace/cron_def/save",
                json!({"workspace_id": workspace, "name": "nightly",
                       "schedule": "0 9 * * *", "script": "report"}),
            ),
            (
                "test save",
                "/api/workspace/test_def/save",
                json!({"workspace_id": workspace, "name": "e2e", "command": "just e2e"}),
            ),
            (
                "agent save",
                "/api/workspace/agent_def/save",
                json!({"workspace_id": workspace, "name": "bot", "harness": "claude"}),
            ),
            (
                "cron delete",
                "/api/workspace/cron_def/delete",
                json!({"workspace_id": workspace, "name": "nightly"}),
            ),
            (
                "script delete",
                "/api/workspace/script_def/delete",
                json!({"workspace_id": workspace, "name": "report"}),
            ),
        ] {
            crate::workspace_store::reset_parse_count(&dir);
            let (status, response) = h.user_post(uri, body).await;
            assert_eq!(status, StatusCode::OK, "{label}: {response}");
            assert_eq!(
                crate::workspace_store::parse_count(&dir),
                1,
                "{label} parsed workspace.wcl more than once"
            );
        }
    }

    /// **The kind decides the notify, not the handler** (#39).
    ///
    /// The drift this pins was real and invisible: `script` notified and did
    /// not refresh, `cron` and `test` refreshed and did not notify, and
    /// nothing in any of the three said which was correct for its kind. Each
    /// row below is now `BlockKind::EFFECTS`, so changing a kind's answer
    /// reddens this as well as the store's table.
    #[tokio::test]
    async fn the_kind_decides_whether_a_save_notifies_the_supervisor() {
        let h = harness();
        let workspace = h.workspaces[0].clone();
        for (label, uri, body, expect_notify) in [
            (
                // Read live off disk by `reconcile_agents` (mailbox scripts).
                "script",
                "/api/workspace/script_def/save",
                json!({"workspace_id": workspace, "name": "report",
                       "command": "just report"}),
                true,
            ),
            (
                "agent",
                "/api/workspace/agent_def/save",
                json!({"workspace_id": workspace, "name": "bot", "harness": "claude"}),
                true,
            ),
            (
                // The scheduler re-reads on its own minute tick; the
                // supervisor has never looked at a cron block.
                "cron",
                "/api/workspace/cron_def/save",
                json!({"workspace_id": workspace, "name": "nightly",
                       "schedule": "0 9 * * *", "script": "report"}),
                false,
            ),
            (
                "test",
                "/api/workspace/test_def/save",
                json!({"workspace_id": workspace, "name": "e2e", "command": "just e2e"}),
                false,
            ),
        ] {
            // Drain any permit an earlier row left, so each is judged on its
            // own save.
            let _ = notified(&h).await;
            let (status, response) = h.user_post(uri, body).await;
            assert_eq!(status, StatusCode::OK, "{label}: {response}");
            assert_eq!(
                notified(&h).await,
                expect_notify,
                "{label} save: supervisor notify"
            );
        }
    }

    /// …and the snapshot half, the other axis of the same answer. A kind with
    /// a list on `Workspace` republishes it; the browser reads that list off
    /// `/api/state` and would otherwise show the pre-save workspace until
    /// something unrelated emitted `state_changed`.
    #[tokio::test]
    async fn a_save_republishes_the_snapshot_lists_the_kind_carries() {
        let h = harness();
        let workspace = h.workspaces[0].clone();
        let (status, response) = h
            .user_post(
                "/api/workspace/cron_def/save",
                json!({"workspace_id": workspace, "name": "nightly",
                       "schedule": "0 9 * * *", "script": "report"}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{response}");
        let (status, response) = h
            .user_post(
                "/api/workspace/agent_def/save",
                json!({"workspace_id": workspace, "name": "chief",
                       "harness": "claude", "leader": true}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{response}");

        // Read off `GET /api/state`, the way the browser sees it — not off the
        // store, which would pass even if nothing was ever published.
        let snapshot = h.snapshot().await;
        let ws = snapshot["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["id"] == workspace.as_str())
            .unwrap()
            .clone();
        assert_eq!(ws["crons"][0]["name"], "nightly");
        assert_eq!(ws["leaders"][0], "chief");
    }
}
