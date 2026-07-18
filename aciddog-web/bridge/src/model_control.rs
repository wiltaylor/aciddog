//! Bridge proxy for the aciddog-model (local AI models) daemon. Mirrors
//! `env_control.rs`: an allowlisted admin passthrough for the web UI's Local
//! models panel. Weight transfers no longer route through the bridge —
//! targets pull blobs straight from the OCI registry, so there is no blob
//! relay endpoint here.

use anyhow::{Context, Result};
use axum::extract::State;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::{auth::AuthUser, config::Config, error::ApiError, routes::AppState};

async fn raw_call(cfg: &Config, auth: &str, method: &str, params: Value) -> Result<Value> {
    let stream = UnixStream::connect(&cfg.model_sock)
        .await
        .with_context(|| format!("connect model daemon at {}", cfg.model_sock.display()))?;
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
            error["message"].as_str().unwrap_or("model daemon error")
        )
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

/// Administrator call (token from `cfg.model_admin_token`).
pub(crate) async fn call(cfg: &Config, method: &str, params: Value) -> Result<Value> {
    let auth = tokio::fs::read_to_string(&cfg.model_admin_token)
        .await
        .with_context(|| format!("read {}", cfg.model_admin_token.display()))?;
    raw_call(cfg, auth.trim(), method, params).await
}

const ADMIN_METHODS: &[&str] = &[
    "info",
    "target.list",
    "target.probe",
    "target.save",
    "target.delete",
    "runner.list",
    "runner.save",
    "runner.delete",
    "model.list",
    "model.save",
    "model.delete",
    "model.installed",
    "model.gc",
    "regcred.save",
    "regcred.list",
    "regcred.delete",
    "regcred.assign",
    "registry.save",
    "registry.list",
    "registry.delete",
    "registry.catalog",
    "registry.tags",
    "registry.files",
    "registry.runner_manifest",
    "import.hf_search",
    "import.hf_files",
    "import.start",
    "import.list",
    "import.cancel",
    "pull.start",
    "pull.list",
    "pull.get",
    "pull.cancel",
    "pull.retry",
    "deploydef.save",
    "deploydef.list",
    "deploydef.delete",
    "deploydef.activate",
    "deploydef.deactivate",
    "deploy.create",
    "deploy.list",
    "deploy.status",
    "deploy.logs",
    "deploy.destroy",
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
        return Err(ApiError::bad_request("unsupported model method"));
    }
    call(&state.cfg, &req.method, req.params)
        .await
        .map(Json)
        .map_err(|e| ApiError::internal(format!("model daemon: {e:#}")))
}
