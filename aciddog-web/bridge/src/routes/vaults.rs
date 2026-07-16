//! Memory vault handlers: list, create, delete.

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;

use super::AppState;

#[derive(Deserialize)]
pub(super) struct MemoryVaultQuery {
    #[serde(default)]
    workspace_id: Option<String>,
}

pub(super) async fn memory_vaults(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<MemoryVaultQuery>,
) -> Result<Json<Value>, ApiError> {
    let values = crate::memory::list(&state.cfg)
        .await
        .map_err(|e| ApiError::internal(format!("memory vaults: {e:#}")))?;
    let filtered = values
        .into_iter()
        .filter(|vault| {
            vault["scope"] == "global"
                || query
                    .workspace_id
                    .as_deref()
                    .is_some_and(|id| vault["workspace"].as_str() == Some(id))
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"vaults": filtered})))
}

#[derive(Deserialize)]
pub(super) struct MemoryVaultReq {
    name: String,
    scope: String,
    #[serde(default)]
    workspace_id: Option<String>,
}

pub(super) async fn memory_vault_create(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<MemoryVaultReq>,
) -> Result<Json<Value>, ApiError> {
    if !crate::workspace_store::valid_slug(&req.name) {
        return Err(ApiError::bad_request(
            "vault name must be a kebab-case slug",
        ));
    }
    let value = match req.scope.as_str() {
        "global" => crate::memory::create_global(&state.cfg, &req.name).await,
        "workspace" => {
            let workspace = req
                .workspace_id
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("workspace_id is required"))?;
            let root = state
                .sessions
                .workspace_root(workspace)
                .ok_or_else(|| ApiError::not_found(format!("workspace {workspace}")))?;
            let value =
                crate::memory::create_workspace(&state.cfg, workspace, &root, &req.name).await;
            if value.is_ok() {
                crate::workspace_store::add_vault(&root, &req.name)
                    .map_err(|e| ApiError::internal(format!("save workspace vault: {e:#}")))?;
            }
            value
        }
        _ => return Err(ApiError::bad_request("scope must be global or workspace")),
    }
    .map_err(|e| ApiError::internal(format!("create vault: {e:#}")))?;
    Ok(Json(value))
}

pub(super) async fn memory_vault_delete(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<MemoryVaultReq>,
) -> Result<Json<Value>, ApiError> {
    let value = match req.scope.as_str() {
        "global" => {
            let value = crate::memory::remove_global(&state.cfg, &req.name).await;
            if value.is_ok() {
                let selector = format!("global/{}", req.name);
                for workspace in state.sessions.snapshot().workspaces {
                    if let Err(error) = crate::workspace_store::remove_vault_grants(
                        std::path::Path::new(&workspace.root),
                        &selector,
                    ) {
                        tracing::warn!(workspace = %workspace.id, vault = %selector, error = ?error,
                            "remove vault grants after global vault delete failed; workspace.wcl keeps a dangling grant");
                    }
                }
            }
            value
        }
        "workspace" => {
            let workspace = req
                .workspace_id
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("workspace_id is required"))?;
            let root = state
                .sessions
                .workspace_root(workspace)
                .ok_or_else(|| ApiError::not_found(format!("workspace {workspace}")))?;
            let value = crate::memory::remove_workspace(&state.cfg, workspace, &req.name).await;
            if value.is_ok() {
                crate::workspace_store::delete_vault(&root, &req.name)
                    .map_err(|e| ApiError::internal(format!("save workspace vault: {e:#}")))?;
            }
            value
        }
        _ => return Err(ApiError::bad_request("scope must be global or workspace")),
    }
    .map_err(|e| ApiError::internal(format!("delete vault: {e:#}")))?;
    state.agent_supervisor_notify.notify_one();
    Ok(Json(value))
}
