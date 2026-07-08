//! web-herdr bridge: exposes the local herdr unix-socket API as authenticated
//! HTTP/JSON + SSE for the browser UI.

mod agent;
mod auth;
mod config;
mod desktop;
mod files;
mod herdr;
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

    // UI-command bus: agent socket → broadcast → SSE clients.
    let (ui_tx, _) = broadcast::channel::<String>(256);
    let desktops = desktop::new_tracker();
    tokio::spawn(agent::serve(
        cfg.agent_socket.clone(),
        ui_tx.clone(),
        cfg.clone(),
        desktops.clone(),
    ));

    let app = routes::router(AppState {
        cfg: cfg.clone(),
        ui_tx,
        desktops,
    });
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
