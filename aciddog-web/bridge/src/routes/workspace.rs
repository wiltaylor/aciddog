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

#[cfg(test)]
mod tests {
    //! Workspace lifecycle through the real router (#33).
    //!
    //! Two of these handlers carry a guard the store does not have — the
    //! deletion confirmation and the required rename — and those are the
    //! subject here. `state_snapshot`'s *filtering* limb belongs to a
    //! capability grant and is tested in `policy.rs`
    //! (`state_is_filtered_for_a_scoped_grant_and_whole_for_everyone_else`);
    //! this module only pins the other half, that a human sees everything.

    use axum::http::StatusCode;
    use serde_json::{json, Value};

    use super::super::testkit::{harness, Harness};

    fn ids(snapshot: &Value) -> Vec<String> {
        snapshot["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .map(|w| w["id"].as_str().unwrap().to_string())
            .collect()
    }

    async fn create(h: &Harness, body: Value) -> String {
        let (status, body) = h.user_post("/api/workspace/create", body).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let created: Value = serde_json::from_str(&body).unwrap();
        created["workspace_id"].as_str().unwrap().to_string()
    }

    #[tokio::test]
    async fn a_created_workspace_arrives_named_rooted_and_seeded() {
        let h = harness();
        let id = create(&h, json!({ "name": "gamma" })).await;

        let snapshot = h.snapshot().await;
        let created = snapshot["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["id"] == Value::String(id.clone()))
            .expect("the created workspace is missing from the snapshot");
        assert_eq!(created["name"], "gamma");
        // Persistent, not in-memory: the harness gives the store a workspaces
        // base, so a create writes a root and its identity file.
        let root = std::path::PathBuf::from(created["root"].as_str().unwrap());
        assert!(root.join("workspace.wcl").is_file(), "{root:?}");
        // …and it comes up usable: one tab with the seed terminal in it.
        assert!(snapshot["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["workspace_id"] == Value::String(id.clone())));
        assert_eq!(h.pty.last().workspace_id, id);
    }

    /// The confirmation is the handler's own — the store deletes on request
    /// — and it is the only thing standing between a mis-sent request and a
    /// workspace's tabs, panes and task boards.
    #[tokio::test]
    async fn closing_a_workspace_requires_confirmation() {
        let h = harness();
        let doomed = h.workspaces[0].clone();

        let (status, body) = h
            .user_post("/api/workspace/close", json!({ "workspace_id": doomed }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("confirmation"), "{body}");
        assert!(ids(&h.snapshot().await).contains(&doomed));

        // `confirm: false` is the same answer as no field at all — the
        // default must not read as consent.
        let (status, _) = h
            .user_post(
                "/api/workspace/close",
                json!({ "workspace_id": doomed, "confirm": false }),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let (status, body) = h
            .user_post(
                "/api/workspace/close",
                json!({ "workspace_id": doomed, "confirm": true }),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let snapshot = h.snapshot().await;
        assert!(!ids(&snapshot).contains(&doomed));
        // Its tabs and panes go with it rather than being orphaned.
        assert!(snapshot["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["workspace_id"] != Value::String(doomed.clone())));
        assert!(snapshot["panes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["workspace_id"] != Value::String(doomed.clone())));
        // The task-board cascade is best-effort against a daemon that is not
        // running here; the close must succeed anyway, which is what the
        // 204 above says.
    }

    #[tokio::test]
    async fn renaming_a_workspace_needs_a_name_and_a_workspace() {
        let h = harness();
        let id = h.workspaces[0].clone();

        let (status, body) = h
            .user_post("/api/workspace/rename", json!({ "workspace_id": id }))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        assert!(body.contains("missing 'name'"), "{body}");

        let (status, _) = h
            .user_post(
                "/api/workspace/rename",
                json!({ "workspace_id": "ws-gone", "name": "x" }),
            )
            .await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let (status, body) = h
            .user_post(
                "/api/workspace/rename",
                json!({ "workspace_id": id, "name": "renamed" }),
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
        let snapshot = h.snapshot().await;
        let renamed = snapshot["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .find(|w| w["id"] == Value::String(id.clone()))
            .unwrap();
        assert_eq!(renamed["name"], "renamed");
    }

    /// A human's snapshot is unfiltered, and it is the whole model: the four
    /// collections the frontend rebuilds itself from.
    #[tokio::test]
    async fn a_user_sees_every_workspace_in_the_snapshot() {
        let h = harness();
        let snapshot = h.snapshot().await;
        assert_eq!(ids(&snapshot), h.workspaces);
        for key in ["workspaces", "tabs", "panes"] {
            assert!(!snapshot[key].as_array().unwrap().is_empty(), "{key}");
        }
        // Every tab has a layout, or the grid renders empty for a tab that
        // has panes in it.
        for tab in snapshot["tabs"].as_array().unwrap() {
            let id = tab["id"].as_str().unwrap();
            assert!(snapshot["layouts"].get(id).is_some(), "no layout for {id}");
        }
    }
}
