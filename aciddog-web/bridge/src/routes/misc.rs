//! Bridge info, the preview cookie, image paste and desktop ensure.

use std::time::{SystemTime, UNIX_EPOCH};

use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::desktop;
use crate::error::ApiError;

use super::AppState;

/* ----------------------------- bridge info ------------------------------ */

// Authenticated like every other data route: the UI only fetches it after
// login, and the workspace/pane counts + tunnel URL aren't for strangers.
// (Container healthchecks use forge's own /api/health.)
pub(super) async fn bridge_info(_auth: AuthUser, State(state): State<AppState>) -> Json<Value> {
    let cfg = &state.cfg;
    let snap = state.sessions.snapshot();
    // Public tunnel URL, written by the cloudflared launcher. Read per request
    // (health isn't polled — login + SSE reconnects only) so a restarted quick
    // tunnel's fresh URL shows up. Not a secret: it's the address visitors use
    // to reach the login page in the first place. Require an http(s) prefix
    // since the UI renders it as a link.
    let tunnel_url = tokio::fs::read_to_string(&cfg.tunnel_url_file)
        .await
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| s.starts_with("http://") || s.starts_with("https://"));
    Json(json!({
        "status": "ok",
        "workspaces": snap.workspaces.len(),
        "panes": snap.panes.len(),
        "features": { "desktop": cfg.feature_desktop, "preview": cfg.feature_preview },
        // False in open mode: capabilities are still issued, but an agent can
        // simply drop the token and call freely, so the scope is advisory.
        // The agent-definition editor shows a banner off this.
        "apiGrantsEnforced": cfg.jwt_secret.is_some(),
        "previewDefaultUrl": cfg.preview_default_url,
        "tunnelUrl": tunnel_url,
    }))
}

/* ---------------------------- preview cookie ---------------------------- */

/// Cookie carrying the JWT for `/preview/` (iframe subresources can't send a
/// Bearer header; a path-scoped HttpOnly cookie flows automatically). The
/// preview proxy validates it in-handler.
pub const PREVIEW_COOKIE: &str = "herdr_preview";

/// Set the path-scoped preview cookie from the caller's (already-validated)
/// forge JWT. The frontend calls this right after `POST /api/auth/login`.
pub(super) async fn preview_session(
    _auth: AuthUser,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let token = bearer_from(&headers).ok_or_else(ApiError::unauthorized)?;
    let mut resp = StatusCode::NO_CONTENT.into_response();
    // No `Secure` flag: the demo serves plaintext HTTP; a fronting TLS proxy is
    // the documented deployment for anything beyond a trusted network.
    let cookie = format!(
        "{PREVIEW_COOKIE}={token}; Max-Age={}; Path=/preview; HttpOnly; SameSite=Strict",
        state.cfg.token_ttl_secs
    );
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    Ok(resp)
}

fn bearer_from(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    value
        .strip_prefix("Bearer ")
        .or_else(|| value.strip_prefix("bearer "))
        .map(|s| s.trim().to_string())
}

/* ---------------------------- agent: image ------------------------------ */

#[derive(Deserialize)]
pub(super) struct ImageReq {
    pane_id: String,
    #[serde(default)]
    filename: Option<String>,
    data_base64: String,
}

/// Accept a pasted image from the browser, write it to the pastes dir, and
/// type its path into the pane's shell (agents attach an image by path).
pub(super) async fn agent_image(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ImageReq>,
) -> Result<Json<Value>, ApiError> {
    // Accept a bare base64 string or a full `data:...;base64,...` URL.
    let b64 = req
        .data_base64
        .rsplit_once(",")
        .map(|(_, d)| d)
        .unwrap_or(&req.data_base64);
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64.trim())
        .map_err(|e| ApiError::bad_request(format!("bad image data: {e}")))?;

    let name = sanitize_filename(req.filename.as_deref());
    tokio::fs::create_dir_all(&state.cfg.pastes_dir)
        .await
        .map_err(|e| ApiError::internal(format!("pastes dir: {e}")))?;
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let path = state.cfg.pastes_dir.join(format!("{ms}-{name}"));
    tokio::fs::write(&path, &bytes)
        .await
        .map_err(|e| ApiError::internal(format!("write image: {e}")))?;

    let path_str = path.display().to_string();
    state
        .sessions
        .write_to_pane(&req.pane_id, format!("{path_str} ").as_bytes())?;

    Ok(Json(json!({ "path": path_str })))
}

/* --------------------------- desktop: ensure ---------------------------- */

#[derive(Deserialize)]
pub(super) struct EnsureReq {
    workspace_id: String,
}

/// Ensure the isolated desktop for a workspace is running; returns the display
/// number the browser uses as the websockify `?token`.
pub(super) async fn desktop_ensure(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<EnsureReq>,
) -> Result<Json<Value>, ApiError> {
    match desktop::ensure_for_workspace(&state.desktops, &state.sessions, &req.workspace_id).await {
        Some(n) => Ok(Json(json!({ "number": n }))),
        None => Err(ApiError::not_found("workspace not found")),
    }
}

fn sanitize_filename(name: Option<&str>) -> String {
    let base = name
        .and_then(|n| n.rsplit(['/', '\\']).next())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("paste.png");
    base.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_filename_defaults_and_strips_paths() {
        assert_eq!(sanitize_filename(None), "paste.png");
        assert_eq!(sanitize_filename(Some("")), "paste.png");
        assert_eq!(sanitize_filename(Some("   ")), "paste.png");
        assert_eq!(sanitize_filename(Some("shot.png")), "shot.png");
        assert_eq!(sanitize_filename(Some("/etc/passwd")), "passwd");
        assert_eq!(
            sanitize_filename(Some("..\\..\\evil sh.png")),
            "evil_sh.png"
        );
        assert_eq!(sanitize_filename(Some("a/b/c.jpg")), "c.jpg");
    }
}
