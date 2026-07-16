//! Workspace lifecycle: snapshot, create, close, rename.

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;

use super::AppState;

/* ---------------------------- session state ------------------------------ */

pub(super) async fn state_snapshot(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Json<crate::sessions::StateSnapshot> {
    Json(state.sessions.snapshot())
}

#[derive(Deserialize)]
pub(super) struct WorkspaceCreateReq {
    #[serde(default)]
    name: Option<String>,
}

pub(super) async fn workspace_create(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<WorkspaceCreateReq>,
) -> Result<Json<Value>, ApiError> {
    let id = state.sessions.create_workspace(req.name, None)?;
    Ok(Json(json!({ "workspace_id": id })))
}

#[derive(Deserialize)]
pub(super) struct WorkspaceIdReq {
    workspace_id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    confirm: bool,
}

pub(super) async fn workspace_close(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<WorkspaceIdReq>,
) -> Result<StatusCode, ApiError> {
    if !req.confirm {
        return Err(ApiError::bad_request(
            "workspace deletion requires confirmation",
        ));
    }
    state.sessions.close_workspace(&req.workspace_id)?;
    // Cascade: all the workspace's task boards (columns + tasks) go with it.
    // Best-effort — the daemon may be down or never have seen this workspace.
    // Legacy in-memory workspaces closed internally (sessions/mod.rs
    // last-tab close) bypass this handler by design.
    let _ = crate::taskman::call(
        &state.cfg.taskd_sock,
        "workspace.delete",
        serde_json::json!({"workspace": req.workspace_id}),
    )
    .await;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn workspace_rename(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<WorkspaceIdReq>,
) -> Result<StatusCode, ApiError> {
    let name = req
        .name
        .ok_or_else(|| ApiError::bad_request("missing 'name'"))?;
    state.sessions.rename_workspace(&req.workspace_id, name)?;
    Ok(StatusCode::NO_CONTENT)
}
