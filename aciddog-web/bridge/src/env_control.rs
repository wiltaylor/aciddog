//! Bridge proxy for the aciddog-env (ephemeral environments) daemon. Mirrors
//! `remote_control.rs`: issues per-agent capabilities on spawn, revokes them,
//! validates agent-definition grants, and exposes an admin passthrough for the
//! web UI's environments panel.

use anyhow::{Context, Result};
use axum::{extract::State, Json};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::{
    auth::AuthUser,
    config::Config,
    error::ApiError,
    routes::AppState,
    workspace_store::{AgentDef, EnvGrant},
};

async fn raw_call(cfg: &Config, auth: &str, method: &str, params: Value) -> Result<Value> {
    let stream = UnixStream::connect(&cfg.env_sock)
        .await
        .with_context(|| format!("connect env daemon at {}", cfg.env_sock.display()))?;
    let (read, mut write) = stream.into_split();
    write
        .write_all(
            format!(
                "{}\n",
                json!({"id":1,"method":method,"params":params,"auth":auth})
            )
            .as_bytes(),
        )
        .await?;
    let mut line = String::new();
    BufReader::new(read).read_line(&mut line).await?;
    let value: Value = serde_json::from_str(&line)?;
    if let Some(error) = value.get("error") {
        anyhow::bail!(
            "{}",
            error["message"].as_str().unwrap_or("env daemon error")
        )
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

/// Administrator call (token from `cfg.env_admin_token`).
pub(crate) async fn call(cfg: &Config, method: &str, params: Value) -> Result<Value> {
    let auth = tokio::fs::read_to_string(&cfg.env_admin_token)
        .await
        .with_context(|| format!("read {}", cfg.env_admin_token.display()))?;
    raw_call(cfg, auth.trim(), method, params).await
}

/// Capability-authenticated call (an issued session token).
pub(crate) async fn call_token(
    cfg: &Config,
    token: &str,
    method: &str,
    params: Value,
) -> Result<Value> {
    raw_call(cfg, token, method, params).await
}

/// Mint a single-environment capability for one test/benchmark run, scoped
/// to a reserved pseudo-agent identity (`test-runner` or `bench-runner`) and
/// the run id as the instance.
pub(crate) async fn issue_runner_capability(
    cfg: &Config,
    workspace: &str,
    agent: &str,
    run_id: &str,
    template: &str,
    ttl_minutes: u64,
) -> Result<String> {
    let value = call(
        cfg,
        "session.issue",
        json!({
            "workspace": workspace,
            "agent": agent,
            "instance": run_id,
            "grant": {
                "templates": [template],
                "arbitrary": false,
                "max_environments": 1,
                "ttl_minutes": ttl_minutes,
            },
        }),
    )
    .await?;
    value["token"]
        .as_str()
        .map(str::to_owned)
        .context("session.issue returned no token")
}

/// Reject a template name the daemon doesn't know.
pub(crate) async fn validate_template(cfg: &Config, template: &str) -> Result<()> {
    let value = call(cfg, "template.list", json!({})).await?;
    let known = value["templates"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect::<std::collections::HashSet<_>>();
    if !known.contains(template) {
        anyhow::bail!("environment template '{template}' does not exist")
    }
    Ok(())
}

pub async fn issue(
    cfg: &Config,
    workspace: &str,
    def: &AgentDef,
    instance: Option<String>,
) -> Result<Option<String>> {
    let Some(grant) = &def.environments else {
        return Ok(None);
    };
    let value = call(
        cfg,
        "session.issue",
        json!({"workspace":workspace,"agent":def.name,"instance":instance,"grant":grant}),
    )
    .await?;
    Ok(value["token"].as_str().map(str::to_owned))
}

pub async fn revoke_agent(cfg: &Config, workspace: &str, agent: &str) -> Result<()> {
    call(
        cfg,
        "session.revoke_agent",
        json!({"workspace":workspace,"agent":agent}),
    )
    .await?;
    Ok(())
}

pub async fn revoke(cfg: &Config, token: &str) -> Result<()> {
    call(cfg, "session.revoke", json!({"token":token})).await?;
    Ok(())
}

/// Reject a grant that references templates the daemon doesn't know.
pub async fn validate_grant(cfg: &Config, grant: &EnvGrant) -> Result<()> {
    if grant.templates.is_empty() {
        return Ok(());
    }
    let value = call(cfg, "template.list", json!({})).await?;
    let known = value["templates"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|t| t["name"].as_str().map(str::to_owned))
        .collect::<std::collections::HashSet<_>>();
    for template in &grant.templates {
        if !known.contains(template) {
            anyhow::bail!("environment template '{template}' does not exist")
        }
    }
    Ok(())
}

const ADMIN_METHODS: &[&str] = &[
    "info",
    "template.list",
    "host.list",
    "env.list",
    "env.destroy",
];

#[derive(Deserialize)]
pub struct AdminReq {
    method: String,
    #[serde(default)]
    params: Value,
}

pub async fn admin_call(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AdminReq>,
) -> Result<Json<Value>, ApiError> {
    if !ADMIN_METHODS.contains(&req.method.as_str()) {
        return Err(ApiError::bad_request("unsupported environment method"));
    }
    call(&state.cfg, &req.method, req.params)
        .await
        .map(Json)
        .map_err(|e| ApiError::internal(format!("environment daemon: {e:#}")))
}
