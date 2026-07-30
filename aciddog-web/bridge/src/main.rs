//! aciddog-web bridge: hosts the workspace/tab/pane session model (terminal
//! panes are PTY-hosted shells) as a set of routes merged into a forge-server
//! app. forge provides auth (login + JWT), the event bus (`/api/events` SSE +
//! `/api/ws`), the VNC widget, the doc store and single-binary frontend
//! embedding; the bridge adds the session model, the persistent terminal WS,
//! files/git, plugins, the preview cookie and desktop lifecycle.

mod agent;
mod agentmon;
mod agentsock;
mod apigrant;
mod auth;
mod chatlogs;
mod config;
mod cron;
mod desktop;
mod error;
mod files;
mod git;
mod gitcred;
mod gitrepo;
mod jsonrpc;
mod memory;
mod overview;
mod pkg;
mod pkg_sync;
mod pkgcred;
mod pkgdraft;
mod playwright;
mod preview;
mod remote_control;
mod routes;
mod runner_defaults;
mod selfupdate;
mod sessions;
mod subman;
mod taskman;
mod term;
mod testrunner;
mod webhook;
mod workspace_spawn;
mod workspace_store;

use std::sync::Arc;

use anyhow::{Context, Result};
use forge_server::ForgeApp;

use config::Config;
use routes::AppState;

/// The built SPA, embedded into the release binary (read from disk in debug so
/// edit-refresh works). `just build` writes `aciddog-web/dist`.
#[derive(rust_embed::RustEmbed)]
#[folder = "../dist"]
struct Assets;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| {
                tracing_subscriber::EnvFilter::new("aciddog_bridge=info,axum=warn")
            }),
        )
        .init();

    let cfg = Arc::new(Config::from_env().context("invalid configuration")?);
    tracing::info!(addr = %cfg.addr, shell = %cfg.shell, "starting bridge");
    tracing::info!(
        aciddog_run = %cfg.aciddog_run_bin,
        aciddog_task = %cfg.aciddog_task_bin,
        aciddog_pkg = %cfg.pkg_bin.as_ref().map(|p| p.display().to_string()).unwrap_or_else(|| "(PATH lookup)".into()),
        "helper binaries"
    );

    // The forge-server app: auth/login + JWT, the event bus (SSE + WS), the
    // VNC widget, the doc store, and the embedded SPA. `auth_from_env` is a
    // no-op (open mode) when FORGE_JWT_SECRET is unset.
    let app = ForgeApp::new("aciddog-web")
        .auth_from_env()
        .with_events()
        .with_vnc_from_env()
        .with_docstore_from_env()
        .frontend_embedded::<Assets>();
    let bus = app.event_bus();

    let (sessions, mut exit_rx) = sessions::Sessions::new_with_workspace_base(
        cfg.shell.clone(),
        cfg.scrollback_bytes,
        cfg.home.clone(),
        cfg.fs_root.clone(),
        cfg.aciddog_run_bin.clone(),
        cfg.subman_bin
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "aciddog-subman".into()),
        cfg.gitcred_dir.clone(),
        bus.clone(),
        cfg.workspaces_dir.clone(),
        cfg.feature_desktop,
    );
    sessions.bootstrap_persistent();

    // Reap pane exits: a shell ending (or being killed) removes its pane.
    {
        let sessions = sessions.clone();
        tokio::spawn(async move {
            while let Some(pane_id) = exit_rx.recv().await {
                sessions.handle_pane_exit(&pane_id);
            }
        });
    }

    let desktops = desktop::new_tracker();
    tokio::spawn(agent::serve(
        cfg.agent_socket.clone(),
        sessions.clone(),
        desktops.clone(),
    ));

    // Task manager: follow the aciddog-task daemon and re-publish its change
    // events on the bus (`task_changed`); availability feeds /api/task/info.
    // Column automation detected in the event stream travels over `dispatch`
    // to a worker spawned below (it needs the full AppState).
    let (taskd_tx, taskd_available) = tokio::sync::watch::channel(false);
    let agent_supervisor_notify = Arc::new(tokio::sync::Notify::new());
    let (dispatch_tx, mut dispatch_rx) =
        tokio::sync::mpsc::unbounded_channel::<taskman::DispatchRequest>();
    tokio::spawn(taskman::subscriber(
        cfg.taskd_sock.clone(),
        bus.clone(),
        taskd_tx,
        agent_supervisor_notify.clone(),
        dispatch_tx.clone(),
    ));

    let state = AppState {
        cfg: cfg.clone(),
        desktops,
        sessions,
        pkg_lock: Arc::new(tokio::sync::Mutex::new(())),
        subman_lock: Arc::new(tokio::sync::Mutex::new(())),
        git_locks: gitrepo::GitLocks::default(),
        taskd_available,
        agent_supervisor: Arc::new(tokio::sync::Mutex::new(Default::default())),
        agent_supervisor_notify,
        script_runs: Arc::new(tokio::sync::Mutex::new(Default::default())),
        runner_config_lock: Arc::new(tokio::sync::Mutex::new(())),
        tests: testrunner::TestRuns::new(cfg.clone(), bus.clone()),
        crons: cron::CronRuntime::default(),
        api_tokens: apigrant::ApiTokens::load(cfg.api_tokens_file.clone()),
        updates: selfupdate::UpdateRuns::new(cfg.clone(), bus.clone()),
        cpu_sampler: overview::CpuTracker::default(),
    };

    // Self-update: finish a run the previous bridge handed off before it
    // restarted itself, and confirm (or let the updater revert) a container
    // swap this bridge is the result of. Both are boot-time obligations — an
    // unconfirmed swap is rolled back by the updater on a deadline.
    selfupdate::resume_on_boot(&state);
    selfupdate::replay_deferred(&state, &dispatch_tx);

    // A declared api grant in open mode is unenforceable — the agent can drop
    // the token and call anonymously. The grant is still issued (so the setup
    // is demoable), but say so loudly at boot; the UI shows the same warning
    // off `apiGrantsEnforced` on /api/bridge/info.
    if cfg.jwt_secret.is_none() {
        let granted: Vec<String> = state
            .sessions
            .snapshot()
            .workspaces
            .iter()
            .filter_map(|w| {
                let stored = workspace_store::read(std::path::Path::new(&w.root)).ok()?;
                let names: Vec<String> = stored
                    .agents
                    .iter()
                    .filter(|a| a.api.is_some())
                    .map(|a| format!("{}/{}", w.id, a.name))
                    .collect();
                (!names.is_empty()).then_some(names)
            })
            .flatten()
            .collect();
        if !granted.is_empty() {
            tracing::warn!(
                agents = %granted.join(", "),
                "agent definitions declare an aciddog api grant but FORGE_JWT_SECRET is unset — \
                 the grant scope is NOT enforced (every route is open to everyone)"
            );
        }
    }

    // Column automation: agent dispatch and the done-column reap remain
    // serialized (the reap must not race a spawn for the same ticket, and a
    // stop is bounded by aciddog-run's SIGTERM grace); scripts spawn
    // independently so a long compile never stalls subsequent entries.
    {
        let state = state.clone();
        tokio::spawn(async move {
            while let Some(request) = dispatch_rx.recv().await {
                // A container swap drains ticket pickup first. Park what
                // arrives in that window rather than starting an agent this
                // process is about to be replaced out from under — the daemon
                // emits each entry event once, so dropping it drops it for
                // good. The next bridge replays them.
                if state.updates.is_draining() {
                    selfupdate::defer_dispatch(&state, &request);
                    continue;
                }
                match request {
                    taskman::DispatchRequest::Agent { task, definition } => {
                        taskman::auto_dispatch(&state, &task, &definition).await;
                    }
                    taskman::DispatchRequest::Script {
                        task,
                        script,
                        column,
                    } => {
                        taskman::start_script_dispatch(&state, task, script, column).await;
                    }
                    taskman::DispatchRequest::Done {
                        task,
                        board,
                        column,
                    } => {
                        taskman::reap_ticket_agents(&state, &task, &board, &column).await;
                    }
                }
            }
        });
    }

    // Declarative workspace packages are desired state too: converge every
    // package-declaring workspace once at boot, detached (failures surface on
    // the workspace's pkg_sync status).
    pkg_sync::spawn_boot_reconcile(state.clone());

    // Workspace cron jobs: tick every wall-clock minute, re-reading each
    // workspace.wcl so definition edits take effect without a restart.
    cron::spawn_scheduler(state.clone());

    // A ticket worktree outliving its ticket is desired state too — the
    // reviewer is supposed to remove its own, and nothing used to notice when
    // it didn't. Reconcile `.tree/*` against the live task list on a slow
    // timer; only provably safe checkouts are reaped, the rest get a card.
    gitrepo::spawn_orphan_sweeper(state.clone());

    // Pinned definitions are desired state, not one-shot launches. Reconcile
    // immediately after loading workspaces and periodically thereafter so a
    // crashed or manually stopped organizer returns without browser activity.
    {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                routes::reconcile_agents(&state).await;
                tokio::select! {
                    _ = state.agent_supervisor_notify.notified() => {},
                    _ = tokio::time::sleep(std::time::Duration::from_secs(5)) => {},
                }
            }
        });
    }

    // The bridge's routes are merged into forge's router — one app, one port.
    let router = app.router().merge(routes::router(state));

    let listener = tokio::net::TcpListener::bind(&cfg.addr)
        .await
        .with_context(|| format!("failed to bind {}", cfg.addr))?;
    tracing::info!("listening on http://{}", cfg.addr);
    axum::serve(listener, router)
        .await
        .context("server error")?;
    Ok(())
}
