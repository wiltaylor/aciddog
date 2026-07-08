//! web-herdr bridge: exposes the local herdr unix-socket API as authenticated
//! HTTP/JSON + SSE for the browser UI.

mod agent;
mod agentsock;
mod auth;
mod config;
mod desktop;
mod error;
mod files;
mod herdr;
mod herdrclient;
mod plugins;
mod routes;

use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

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
                .unwrap_or_else(|_| EnvFilter::new("web_herdr_bridge=info,axum=warn")),
        )
        .init();

    let cfg = Arc::new(Config::from_env().context("invalid configuration")?);
    tracing::info!(socket = %cfg.socket_path.display(), addr = %cfg.addr, "starting bridge");

    ensure_session(&cfg).await;

    // Watchdog: if herdr dies later, re-run the bootstrap (with backoff so a
    // permanently broken herdr doesn't get respawned in a tight loop).
    {
        let cfg = cfg.clone();
        tokio::spawn(async move {
            let mut backoff = Duration::from_secs(15);
            loop {
                tokio::time::sleep(backoff).await;
                if herdr::is_up(&cfg.socket_path).await {
                    backoff = Duration::from_secs(15);
                    continue;
                }
                tracing::warn!("herdr is down — attempting re-bootstrap");
                ensure_session(&cfg).await;
                backoff = if herdr::is_up(&cfg.socket_path).await {
                    Duration::from_secs(15)
                } else {
                    (backoff * 2).min(Duration::from_secs(300))
                };
            }
        });
    }

    // UI-command bus: agent socket → broadcast → SSE clients.
    let (ui_tx, _) = broadcast::channel::<String>(256);
    let desktops = desktop::new_tracker();
    tokio::spawn(agent::serve(
        cfg.agent_socket.clone(),
        ui_tx.clone(),
        cfg.clone(),
        desktops.clone(),
    ));

    // Headless herdr client on a PTY, resized to the connected web viewports so
    // herdr renders panes at a size the browsers can display.
    let herdr_client =
        herdrclient::HerdrClient::spawn(routes::DEFAULT_COLS, routes::DEFAULT_ROWS).map(Arc::new);
    if herdr_client.is_none() {
        tracing::warn!("could not start the herdr sizing client");
    }

    let state = AppState {
        cfg: cfg.clone(),
        ui_tx,
        desktops,
        herdr_client,
        viewports: Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
        plugin_locks: Arc::new(plugins::PluginLocks::default()),
    };

    // Periodically prune stale viewports (browsers that stopped reporting) and
    // re-apply the size (falls back to the default when nobody's viewing).
    {
        let state = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(5)).await;
                routes::apply_viewport_size(&state).await;
            }
        });
    }

    let app = routes::router(state);
    let listener = tokio::net::TcpListener::bind(&cfg.addr)
        .await
        .with_context(|| format!("failed to bind {}", cfg.addr))?;
    tracing::info!("listening on http://{}", cfg.addr);
    axum::serve(listener, app).await.context("server error")?;
    Ok(())
}

/// Make sure a herdr server is reachable: if the socket does not answer and a
/// bootstrap command is configured, spawn it and retry with backoff. The bridge
/// still starts if herdr never comes up — endpoints then report it as `down`.
async fn ensure_session(cfg: &Config) {
    if herdr::is_up(&cfg.socket_path).await {
        tracing::info!("herdr session already running");
        return;
    }

    let Some(cmd) = cfg.bootstrap_cmd.as_ref() else {
        tracing::warn!("herdr not running and no bootstrap command configured");
        return;
    };

    tracing::info!(%cmd, "herdr not running — bootstrapping");
    match tokio::process::Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(_child) => { /* detached; herdr server runs in the background */ }
        Err(e) => {
            tracing::error!("failed to spawn bootstrap command: {e}");
            return;
        }
    }

    for attempt in 1..=10 {
        tokio::time::sleep(Duration::from_millis(500)).await;
        if herdr::is_up(&cfg.socket_path).await {
            tracing::info!(attempt, "herdr session is up");
            return;
        }
    }
    tracing::warn!("herdr did not come up after bootstrap; continuing anyway");
}
