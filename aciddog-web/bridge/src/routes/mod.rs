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
    /// Per-repo git mutation locks + the workspace.wcl rewrite lock.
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
