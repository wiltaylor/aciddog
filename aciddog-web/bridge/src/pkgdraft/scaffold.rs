//! Scaffolding through the aciddog-pkg authoring CLI: package/new and
//! item/add.

use axum::extract::State;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::pkg::{self, PkgError};
use crate::routes::AppState;

use super::items::resolve_draft_rel;
use super::{draft_dir, FAST_TIMEOUT, HOOK_EVENTS, ITEM_KINDS, SETTINGS_SCOPES};

#[derive(Deserialize)]
pub struct PackageNewReq {
    repo: String,
    name: String,
}

/// POST /api/pkg/draft/package/new — scaffold + register a package.
pub async fn package_new_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PackageNewReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    pkg::validate_name(&req.name)?;
    let dir = draft_dir(&state.cfg, &req.repo);
    if !dir.join(".git").exists() {
        return Err(PkgError::InvalidInput("draft is not prepared".into()).into());
    }
    let lock = state.git_locks.repo(&dir);
    let _lock = lock.lock().await;
    let out = pkg::run_pkg(
        &state.cfg,
        &[
            "repo",
            "add-package",
            &req.name,
            "--dir",
            &dir.display().to_string(),
        ],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    Ok(Json(json!({ "output": pkg::text_result(out)? })))
}

#[derive(Deserialize)]
pub struct ItemAddReq {
    repo: String,
    package: String,
    kind: String,
    /// Item name; for settings: the target harness.
    name: String,
    #[serde(default)]
    event: Option<String>,
    /// Settings only: any | user | project | sub.
    #[serde(default)]
    scope: Option<String>,
}

/// POST /api/pkg/draft/item/add — scaffold an item into a package.
pub async fn item_add_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ItemAddReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    pkg::validate_name(&req.package)?;
    pkg::validate_name(&req.name)?;
    if !ITEM_KINDS.contains(&req.kind.as_str()) {
        return Err(PkgError::InvalidInput(format!(
            "unknown item kind '{}' ({})",
            req.kind,
            ITEM_KINDS.join(" | ")
        ))
        .into());
    }
    let event = req.event.as_deref().unwrap_or("stop");
    if !HOOK_EVENTS.contains(&event) {
        return Err(PkgError::InvalidInput(format!(
            "unknown hook event '{event}' ({})",
            HOOK_EVENTS.join(" | ")
        ))
        .into());
    }
    let scope = req.scope.as_deref().unwrap_or("any");
    if !SETTINGS_SCOPES.contains(&scope) {
        return Err(PkgError::InvalidInput(format!(
            "unknown settings scope '{scope}' ({})",
            SETTINGS_SCOPES.join(" | ")
        ))
        .into());
    }
    if req.kind == "settings" && !crate::sessions::HARNESSES.contains(&req.name.as_str()) {
        return Err(PkgError::InvalidInput(format!(
            "settings items are named after a harness (expected one of: {})",
            crate::sessions::HARNESSES.join(", ")
        ))
        .into());
    }
    let dir = draft_dir(&state.cfg, &req.repo);
    if !dir.join(".git").exists() {
        return Err(PkgError::InvalidInput("draft is not prepared".into()).into());
    }
    let lock = state.git_locks.repo(&dir);
    let _lock = lock.lock().await;

    // Resolve the package's directory from the checkout's repo.wcl.
    let out = pkg::run_pkg(
        &state.cfg,
        &["repo", "inspect", &dir.display().to_string(), "--json"],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    let tree = pkg::json_result(out)?;
    let rel = tree["packages"]
        .as_array()
        .and_then(|ps| {
            ps.iter()
                .find(|p| p["name"].as_str() == Some(req.package.as_str()))
                .and_then(|p| p["path"].as_str().map(str::to_owned))
        })
        .ok_or_else(|| {
            PkgError::InvalidInput(format!(
                "no package '{}' in repo '{}'",
                req.package, req.repo
            ))
        })?;
    let pkg_dir = resolve_draft_rel(&dir, rel.trim_start_matches("./"))?;

    let out = pkg::run_pkg(
        &state.cfg,
        &[
            "package",
            "add",
            &req.kind,
            &req.name,
            "--dir",
            &pkg_dir.display().to_string(),
            "--scope",
            scope,
            "--event",
            event,
        ],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    Ok(Json(json!({ "output": pkg::text_result(out)? })))
}
