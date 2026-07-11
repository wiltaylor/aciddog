use std::fs;
use std::path::{Path, PathBuf};

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::Json;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::routes::AppState;

#[derive(Deserialize)]
pub struct WorkspaceQuery {
    workspace_id: String,
}

#[derive(Deserialize)]
pub struct ReadQuery {
    workspace_id: String,
    id: String,
    #[serde(default)]
    after: u64,
    limit: Option<usize>,
}

#[derive(Deserialize)]
pub struct DeleteRequest {
    workspace_id: String,
    id: String,
}

#[derive(Deserialize)]
pub struct AssetQuery {
    workspace_id: String,
    id: String,
    name: String,
}

fn root(state: &AppState, workspace_id: &str) -> Result<PathBuf, ApiError> {
    Ok(state
        .sessions
        .workspace_root(workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace '{workspace_id}'")))?
        .join(".aciddog/chat-logs"))
}

fn bundle(root: &Path, id: &str) -> Result<PathBuf, ApiError> {
    if id.is_empty()
        || !id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
    {
        return Err(ApiError::bad_request("invalid chat log id"));
    }
    Ok(root.join(id))
}

pub async fn list_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<WorkspaceQuery>,
) -> Result<Json<Value>, ApiError> {
    let root = root(&state, &q.workspace_id)?;
    let logs = tokio::task::spawn_blocking(move || {
        let mut logs = fs::read_dir(root)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|entry| fs::read(entry.path().join("manifest.json")).ok())
            .filter_map(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .collect::<Vec<_>>();
        logs.sort_by(|a, b| b["started_at"].as_str().cmp(&a["started_at"].as_str()));
        logs
    })
    .await
    .map_err(|e| ApiError::internal(format!("list chat logs: {e}")))?;
    Ok(Json(json!({ "logs": logs })))
}

pub async fn read_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ReadQuery>,
) -> Result<Json<Value>, ApiError> {
    let path = bundle(&root(&state, &q.workspace_id)?, &q.id)?;
    let limit = q.limit.unwrap_or(500).clamp(1, 2_000);
    let (manifest, records) = tokio::task::spawn_blocking(move || {
        let manifest = fs::read(path.join("manifest.json"))
            .ok()
            .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
            .ok_or_else(|| ApiError::not_found("chat log not found"))?;
        let text = fs::read_to_string(path.join("session.aciddoglog"))
            .map_err(|e| ApiError::internal(format!("read chat log: {e}")))?;
        let records = text
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .filter(|record| {
                record["record"] == "event" && record["seq"].as_u64().unwrap_or_default() > q.after
            })
            .take(limit)
            .collect::<Vec<_>>();
        Ok::<_, ApiError>((manifest, records))
    })
    .await
    .map_err(|e| ApiError::internal(format!("read chat log: {e}")))??;
    Ok(Json(json!({ "manifest": manifest, "records": records })))
}

pub async fn delete_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<DeleteRequest>,
) -> Result<StatusCode, ApiError> {
    let path = bundle(&root(&state, &req.workspace_id)?, &req.id)?;
    tokio::task::spawn_blocking(move || {
        let manifest = fs::read(path.join("manifest.json"))
            .ok()
            .and_then(|v| serde_json::from_slice::<Value>(&v).ok())
            .ok_or_else(|| ApiError::not_found("chat log not found"))?;
        if manifest["status"] == "active" {
            return Err(ApiError::bad_request("active chat logs cannot be deleted"));
        }
        fs::remove_dir_all(path).map_err(|e| ApiError::internal(format!("delete chat log: {e}")))
    })
    .await
    .map_err(|e| ApiError::internal(format!("delete chat log: {e}")))??;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn asset_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<AssetQuery>,
) -> Result<Json<Value>, ApiError> {
    let path = bundle(&root(&state, &q.workspace_id)?, &q.id)?;
    if q.name.is_empty()
        || !q
            .name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
    {
        return Err(ApiError::bad_request("invalid chat log asset name"));
    }
    let bytes = tokio::fs::read(path.join("assets").join(&q.name))
        .await
        .map_err(|_| ApiError::not_found("chat log asset not found"))?;
    Ok(Json(json!({
        "name": q.name,
        "data": base64::engine::general_purpose::STANDARD.encode(bytes),
    })))
}
