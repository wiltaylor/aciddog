//! Terrarium bridge: hosts the workspace/tab/pane session model (terminal
//! panes are PTY-hosted shells) and exposes it as authenticated HTTP/JSON,
//! per-pane terminal WebSockets, and SSE for the browser UI.

mod agent;
mod agentsock;
mod auth;
mod config;
mod desktop;
mod error;
mod files;
mod plugins;
mod routes;
mod sessions;
mod term;

use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::broadcast;
use tracing_subscriber::EnvFilter;

use config::Config;
use routes::AppState;

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("terrarium_bridge=info,axum=warn")),
        )
        .init();

    let cfg = Arc::new(Config::from_env().context("invalid configuration")?);
    tracing::info!(addr = %cfg.addr, shell = %cfg.shell, "starting bridge");

    // One event bus: session state changes + UI commands → SSE clients.
    let (ui_tx, _) = broadcast::channel::<String>(256);

    let (sessions, mut exit_rx) = sessions::Sessions::new(
        cfg.shell.clone(),
        cfg.scrollback_bytes,
        cfg.home.clone(),
        ui_tx.clone(),
    );
    sessions.bootstrap_default();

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
        cfg.clone(),
        desktops.clone(),
    ));

    let state = AppState {
        cfg: cfg.clone(),
        ui_tx,
        desktops,
        sessions,
        plugin_locks: Arc::new(plugins::PluginLocks::default()),
    };

    let app = routes::router(state);
    let listener = tokio::net::TcpListener::bind(&cfg.addr)
        .await
        .with_context(|| format!("failed to bind {}", cfg.addr))?;
    tracing::info!("listening on http://{}", cfg.addr);
    axum::serve(listener, app).await.context("server error")?;
    Ok(())
}
