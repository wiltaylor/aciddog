//! Tab, pane and layout handlers.

use std::path::PathBuf;

use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::sessions::{OpenPane, PaneKind, SplitTarget, SubmanLogin};

use super::AppState;

#[derive(Deserialize)]
pub(super) struct TabCreateReq {
    workspace_id: String,
    #[serde(default)]
    name: Option<String>,
}

pub(super) async fn tab_create(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TabCreateReq>,
) -> Result<Json<Value>, ApiError> {
    let id = state.sessions.create_tab(&req.workspace_id, req.name)?;
    Ok(Json(json!({ "tab_id": id })))
}

#[derive(Deserialize)]
pub(super) struct TabIdReq {
    tab_id: String,
    #[serde(default)]
    name: Option<String>,
}

pub(super) async fn tab_close(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TabIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.close_tab(&req.tab_id)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn tab_rename(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TabIdReq>,
) -> Result<StatusCode, ApiError> {
    let name = req
        .name
        .ok_or_else(|| ApiError::bad_request("missing 'name'"))?;
    state.sessions.rename_tab(&req.tab_id, name)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct PaneOpenReq {
    tab_id: String,
    kind: PaneKind,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    target: Option<SplitTarget>,
    /// Launch `aciddog-run run <harness>` in the pane instead of the shell.
    #[serde(default)]
    agent: Option<String>,
    /// Agent-definition name of the session being attached to, used as the
    /// pane title (see `Pane.agent_name`). Optional: the attach route fills
    /// it from the session registry, plain harness panes have none.
    #[serde(default)]
    agent_name: Option<String>,
    /// Launch `aciddog-subman login <provider> --name <name>` in the pane
    /// (interactive subscription login). Mutually exclusive with `agent`.
    #[serde(default)]
    subman_login: Option<SubmanLogin>,
}

pub(super) async fn pane_open(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneOpenReq>,
) -> Result<Json<crate::sessions::Pane>, ApiError> {
    let is_agent = req.agent.is_some();
    let pane = state.sessions.open_pane(OpenPane {
        tab_id: req.tab_id,
        kind: req.kind,
        cwd: req.cwd.map(PathBuf::from),
        url: req.url,
        target: req.target,
        agent: req.agent,
        agent_name: req.agent_name,
        subman_login: req.subman_login,
    })?;
    // Agent panes exec the harness directly (no bashrc `webui display`), so
    // start the workspace desktop their DISPLAY points at. Detached: the
    // harness takes seconds to boot, desktop-up is idempotent.
    if is_agent && state.cfg.feature_desktop {
        let workspace_id = pane.workspace_id.clone();
        let state = state.clone();
        tokio::spawn(async move {
            crate::desktop::ensure_for_workspace(&state.desktops, &state.sessions, &workspace_id)
                .await;
        });
    }
    Ok(Json(pane))
}

#[derive(Deserialize)]
pub(super) struct PaneIdReq {
    pane_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

pub(super) async fn pane_close(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.close_pane(&req.pane_id)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn pane_rename(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    let title = req
        .title
        .ok_or_else(|| ApiError::bad_request("missing 'title'"))?;
    state.sessions.rename_pane(&req.pane_id, title)?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn pane_focus(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.focus_pane(&req.pane_id)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct PaneMoveReq {
    pane_id: String,
    /// Destination tab; omitted → a new tab in the pane's workspace.
    #[serde(default)]
    to_tab_id: Option<String>,
    /// Where in the destination tree; omitted → focused/first leaf, row-after.
    #[serde(default)]
    target: Option<SplitTarget>,
}

/// Returns the destination tab id so the client can select the (possibly
/// newly created) tab without guessing.
pub(super) async fn pane_move(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneMoveReq>,
) -> Result<Json<Value>, ApiError> {
    let tab_id = state
        .sessions
        .move_pane(&req.pane_id, req.to_tab_id.as_deref(), req.target)?;
    Ok(Json(json!({ "tab_id": tab_id })))
}

pub(super) async fn pane_set_url(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    let url = req
        .url
        .ok_or_else(|| ApiError::bad_request("missing 'url'"))?;
    state.sessions.set_pane_url(&req.pane_id, url)?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(super) struct RatioReq {
    tab_id: String,
    split_id: u64,
    ratio: f32,
}

pub(super) async fn layout_ratio(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RatioReq>,
) -> Result<StatusCode, ApiError> {
    state
        .sessions
        .set_ratio(&req.tab_id, req.split_id, req.ratio)?;
    Ok(StatusCode::NO_CONTENT)
}
