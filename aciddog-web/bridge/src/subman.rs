//! Settings: AI subscription manager backed by the `aciddog-subman` CLI
//! (found via `HERDR_WEB_SUBMAN_BIN`, next to the bridge, or PATH). Read
//! commands use the CLI's `--json` mode and pass output through verbatim;
//! mutations return a sanitized text tail. Same safety model as pkg.rs:
//! allowlisted providers, kebab-case account names (no leading `-`), one
//! mutex serializing mutations (subman also flocks its own store — the mutex
//! keeps web-triggered mutations from queueing on the CLI's lock).
//!
//! Interactive OAuth logins do NOT go through here — they need a real
//! terminal, so the UI opens a pane running `aciddog-subman login <provider>`
//! (see `OpenPane.subman_login` in sessions/mod.rs). The only login handled
//! over HTTP is zai's API key, piped via stdin so it never appears in argv.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::pkg::{self, PkgError};
use crate::routes::AppState;

/// Providers subman manages (not the harness list: openai is the ChatGPT
/// subscription behind codex, zai has no harness at all).
pub const PROVIDERS: &[&str] = &["claude", "copilot", "openai", "zai"];

/// Usage calls hit external provider endpoints; give them longer than the
/// pkg FAST_TIMEOUT but nowhere near the slow-install budget.
const LIST_TIMEOUT: Duration = Duration::from_secs(15);
const USAGE_TIMEOUT: Duration = Duration::from_secs(30);
const MUTATE_TIMEOUT: Duration = Duration::from_secs(30);

pub type SubmanLock = Arc<tokio::sync::Mutex<()>>;

fn validate_provider(s: &str) -> Result<&str, PkgError> {
    if PROVIDERS.contains(&s) {
        Ok(s)
    } else {
        Err(PkgError::InvalidInput(format!(
            "unknown provider '{s}' (expected one of: {})",
            PROVIDERS.join(", ")
        )))
    }
}

fn subman_bin(cfg: &crate::config::Config) -> Result<PathBuf, PkgError> {
    if let Some(p) = &cfg.subman_bin {
        return Ok(p.clone());
    }
    pkg::find_binary("aciddog-subman")
        .ok_or_else(|| PkgError::NotInstalled("aciddog-subman".into()))
}

/// Run aciddog-subman to completion. Args are pre-validated; `stdin_data`
/// (the zai API key) is piped so secrets never appear in argv or /proc.
async fn run_subman(
    cfg: &crate::config::Config,
    args: &[&str],
    stdin_data: Option<&[u8]>,
    timeout: Duration,
) -> Result<std::process::Output, PkgError> {
    let bin = subman_bin(cfg)?;
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    let path = std::env::var("PATH").unwrap_or_default();
    let path = format!("{home}/.local/bin:{path}");
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(args)
        .current_dir(&home)
        .env("PATH", path)
        .stdin(if stdin_data.is_some() {
            std::process::Stdio::piped()
        } else {
            std::process::Stdio::null()
        })
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let run = async {
        let mut child = cmd.spawn()?;
        if let Some(data) = stdin_data {
            use tokio::io::AsyncWriteExt;
            if let Some(mut stdin) = child.stdin.take() {
                stdin.write_all(data).await?;
                // Dropping closes the pipe; subman reads the key to EOF.
            }
        }
        child.wait_with_output().await
    };
    match tokio::time::timeout(timeout, run).await {
        Ok(out) => out.map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: e.to_string(),
        }),
        Err(_) => Err(PkgError::Timeout(format!(
            "aciddog-subman {} timed out after {}s",
            args.first().unwrap_or(&""),
            timeout.as_secs()
        ))),
    }
}

/* ------------------------------- handlers -------------------------------- */

/// GET /api/subman/accounts — all accounts with active markers.
pub async fn accounts_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let out = run_subman(&state.cfg, &["list", "--json"], None, LIST_TIMEOUT).await?;
    Ok(Json(pkg::json_result(out)?))
}

#[derive(Deserialize)]
pub struct UsageQ {
    #[serde(default)]
    provider: Option<String>,
}

/// GET /api/subman/usage[?provider=…] — usage reports for active accounts.
pub async fn usage_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<UsageQ>,
) -> Result<Json<Value>, ApiError> {
    let mut args = vec!["usage"];
    if let Some(p) = q
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        validate_provider(p)?;
        args.push(p);
    }
    args.push("--json");
    let out = run_subman(&state.cfg, &args, None, USAGE_TIMEOUT).await?;
    Ok(Json(pkg::json_result(out)?))
}

#[derive(Deserialize)]
pub struct AccountBody {
    provider: String,
    name: String,
}

pub async fn switch_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<AccountBody>,
) -> Result<Json<Value>, ApiError> {
    account_mutation(&state, &body, "switch").await
}

pub async fn import_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<AccountBody>,
) -> Result<Json<Value>, ApiError> {
    account_mutation(&state, &body, "import").await
}

pub async fn remove_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<AccountBody>,
) -> Result<Json<Value>, ApiError> {
    account_mutation(&state, &body, "remove").await
}

async fn account_mutation(
    state: &AppState,
    body: &AccountBody,
    op: &str,
) -> Result<Json<Value>, ApiError> {
    validate_provider(&body.provider)?;
    pkg::validate_name(&body.name)?;
    let _lock = state.subman_lock.lock().await;
    let out = run_subman(
        &state.cfg,
        &[op, &body.provider, &body.name],
        None,
        MUTATE_TIMEOUT,
    )
    .await?;
    Ok(Json(json!({ "output": pkg::text_result(out)? })))
}

#[derive(Deserialize)]
pub struct LoginKeyBody {
    name: String,
    api_key: String,
}

/// POST /api/subman/login_key — zai only (the other providers need an
/// interactive terminal; the UI opens a login pane for those).
pub async fn login_key_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<LoginKeyBody>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&body.name)?;
    let key = body.api_key.trim();
    if key.is_empty() || key.len() > 512 || key.chars().any(|c| c.is_control()) {
        return Err(PkgError::InvalidInput("invalid API key".into()).into());
    }
    let _lock = state.subman_lock.lock().await;
    let out = run_subman(
        &state.cfg,
        &["login", "zai", "--name", &body.name, "--api-key", "-"],
        Some(key.as_bytes()),
        MUTATE_TIMEOUT,
    )
    .await?;
    Ok(Json(json!({ "output": pkg::text_result(out)? })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_are_allowlisted() {
        for p in PROVIDERS {
            assert!(validate_provider(p).is_ok());
        }
        assert!(validate_provider("codex").is_err()); // harness, not provider
        assert!(validate_provider("-rf").is_err());
        assert!(validate_provider("").is_err());
    }
}
