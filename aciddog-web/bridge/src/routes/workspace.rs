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

/// The full session snapshot — except for a workspace-scoped agent, which
/// gets only its own workspace. This is the one route the policy layer
/// filters instead of refusing: `aciddog state --json` is the CLI's primary
/// discovery call and a 403 here would leave a granted agent unable to find
/// anything at all.
pub(super) async fn state_snapshot(
    auth: AuthUser,
    State(state): State<AppState>,
) -> Json<crate::sessions::StateSnapshot> {
    let mut snapshot = state.sessions.snapshot();
    if let Some(workspace) = auth.0.scoped_workspace() {
        snapshot.workspaces.retain(|w| w.id == workspace);
        snapshot.tabs.retain(|t| t.workspace_id == workspace);
        snapshot.panes.retain(|p| p.workspace_id == workspace);
        let tabs: std::collections::HashSet<String> =
            snapshot.tabs.iter().map(|t| t.id.clone()).collect();
        snapshot.layouts.retain(|tab_id, _| tabs.contains(tab_id));
    }
    Json(snapshot)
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
