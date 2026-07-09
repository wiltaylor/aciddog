//! HTTP surface: login, health, the session/state API, per-pane terminal
//! WebSockets, and the SSE event stream. Everything under `/api` except login
//! and health requires a token.

use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, FromRef, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use futures::Stream;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::sync::broadcast;

use crate::auth::{self, AuthUser};
use crate::config::Config;
use crate::desktop::{self, Desktops};
use crate::error::ApiError;
use crate::files;
use crate::plugins;
use crate::sessions::{OpenPane, PaneKind, Sessions, SplitTarget};
use crate::term;

/// Shared axum state: config, the event bus (session changes + UI commands,
/// forwarded to browsers over SSE), the live per-workspace desktops, and the
/// session store itself.
#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub ui_tx: broadcast::Sender<String>,
    pub desktops: Desktops,
    pub sessions: Arc<Sessions>,
    pub plugin_locks: plugins::Locks,
}

impl FromRef<AppState> for Arc<Config> {
    fn from_ref(state: &AppState) -> Arc<Config> {
        state.cfg.clone()
    }
}

/// Pasted screenshots can be large; axum's default 2 MB Json limit is too tight.
const IMAGE_BODY_LIMIT: usize = 32 * 1024 * 1024;

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/auth/login", post(login))
        // Session state + mutations (the bridge owns the model).
        .route("/api/state", get(state_snapshot))
        .route("/api/workspace/create", post(workspace_create))
        .route("/api/workspace/close", post(workspace_close))
        .route("/api/workspace/rename", post(workspace_rename))
        .route("/api/tab/create", post(tab_create))
        .route("/api/tab/close", post(tab_close))
        .route("/api/tab/rename", post(tab_rename))
        .route("/api/pane/open", post(pane_open))
        .route("/api/pane/close", post(pane_close))
        .route("/api/pane/rename", post(pane_rename))
        .route("/api/pane/focus", post(pane_focus))
        .route("/api/pane/set_url", post(pane_set_url))
        .route("/api/layout/ratio", post(layout_ratio))
        // Terminal byte stream (auth handled inside: WS needs close codes).
        .route("/api/term/:pane_id", get(term::term_ws))
        .route(
            "/api/agent/image",
            post(agent_image).layer(DefaultBodyLimit::max(IMAGE_BODY_LIMIT)),
        )
        .route("/api/desktop/ensure", post(desktop_ensure))
        .route("/api/fs/list", get(files::list_handler))
        .route("/api/fs/read", get(files::read_handler))
        .route("/api/fs/write", post(files::write_handler))
        .route("/api/git/status", get(files::status_handler))
        .route("/api/git/diff", get(files::diff_handler))
        // Settings: plugin/marketplace manager (shells out to agent CLIs).
        .route("/api/plugins/agents", get(plugins::agents_handler))
        .route(
            "/api/plugins/marketplaces",
            get(plugins::marketplaces_list_handler),
        )
        .route(
            "/api/plugins/marketplaces/add",
            post(plugins::marketplace_add_handler),
        )
        .route(
            "/api/plugins/marketplaces/remove",
            post(plugins::marketplace_remove_handler),
        )
        .route(
            "/api/plugins/marketplaces/update",
            post(plugins::marketplace_update_handler),
        )
        .route("/api/plugins/catalog", get(plugins::catalog_handler))
        .route("/api/plugins/installed", get(plugins::installed_handler))
        .route("/api/plugins/install", post(plugins::install_handler))
        .route("/api/plugins/uninstall", post(plugins::uninstall_handler))
        .route("/api/plugins/enable", post(plugins::enable_handler))
        .route("/api/plugins/disable", post(plugins::disable_handler))
        // POST as well as GET: Cloudflare quick tunnels buffer GET streams
        // indefinitely (documented TryCloudflare limitation) but stream POST
        // responses in real time, so the web client subscribes via POST.
        .route("/api/events", get(events).post(events))
        // nginx auth_request gates for the surfaces that bypass /api (not
        // proxied externally — only nginx's internal subrequests reach them).
        .route("/internal/ws-auth", get(ws_auth))
        .route("/internal/preview-auth", get(preview_auth))
        .with_state(state)
}

/* ------------------------------- health --------------------------------- */

async fn health(State(state): State<AppState>) -> Json<Value> {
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
        "previewDefaultUrl": cfg.preview_default_url,
        "tunnelUrl": tunnel_url,
    }))
}

/* -------------------------------- login --------------------------------- */

#[derive(Deserialize)]
struct LoginReq {
    user: String,
    pass: String,
}

/// Cookie carrying the JWT for `/preview/` (iframe subresources can't send a
/// Bearer header; a path-scoped HttpOnly cookie flows automatically).
const PREVIEW_COOKIE: &str = "herdr_preview";

async fn login(
    State(state): State<AppState>,
    Json(req): Json<LoginReq>,
) -> Result<Response, ApiError> {
    let cfg = &state.cfg;
    let user_ok = req.user == cfg.user;
    let pass_ok = bcrypt::verify(&req.pass, &cfg.pass_hash).unwrap_or(false);
    if !(user_ok && pass_ok) {
        return Err(ApiError::unauthorized());
    }
    let (token, expires_at) = auth::issue(cfg, &req.user)?;

    let mut resp = Json(json!({ "token": token, "expiresAt": expires_at })).into_response();
    // No `Secure` flag: the demo serves plaintext HTTP; a fronting TLS proxy is
    // the documented deployment for anything beyond a trusted network.
    let cookie = format!(
        "{PREVIEW_COOKIE}={token}; Max-Age={}; Path=/preview; HttpOnly; SameSite=Strict",
        cfg.token_ttl_secs
    );
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    Ok(resp)
}

/* --------------------- nginx auth_request endpoints ---------------------- */

/// Gate for `/websockify`: the browser appends `&auth=<jwt>` to the websocket
/// URL (alongside websockify's own `?token=<display>`); nginx forwards the
/// original URI in `X-Original-URI`.
async fn ws_auth(State(state): State<AppState>, headers: HeaderMap) -> StatusCode {
    let uri = headers
        .get("x-original-uri")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    let query = uri.split_once('?').map(|(_, q)| q).unwrap_or("");
    match auth::query_param(query, "auth") {
        Some(token) if auth::check(&state.cfg, &token) => StatusCode::NO_CONTENT,
        _ => StatusCode::UNAUTHORIZED,
    }
}

/// Gate for `/preview/`: validates the path-scoped cookie set at login.
async fn preview_auth(State(state): State<AppState>, headers: HeaderMap) -> StatusCode {
    let cookies = headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    match cookie_value(cookies, PREVIEW_COOKIE) {
        Some(token) if auth::check(&state.cfg, &token) => StatusCode::NO_CONTENT,
        _ => StatusCode::UNAUTHORIZED,
    }
}

fn cookie_value(header: &str, name: &str) -> Option<String> {
    header.split(';').find_map(|kv| {
        let (k, v) = kv.trim().split_once('=')?;
        (k == name).then(|| v.to_string())
    })
}

/* ---------------------------- session state ------------------------------ */

async fn state_snapshot(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Json<crate::sessions::StateSnapshot> {
    Json(state.sessions.snapshot())
}

#[derive(Deserialize)]
struct WorkspaceCreateReq {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
}

async fn workspace_create(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<WorkspaceCreateReq>,
) -> Result<Json<Value>, ApiError> {
    let id = state
        .sessions
        .create_workspace(req.name, req.cwd.map(PathBuf::from))?;
    Ok(Json(json!({ "workspace_id": id })))
}

#[derive(Deserialize)]
struct WorkspaceIdReq {
    workspace_id: String,
    #[serde(default)]
    name: Option<String>,
}

async fn workspace_close(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<WorkspaceIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.close_workspace(&req.workspace_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn workspace_rename(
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

#[derive(Deserialize)]
struct TabCreateReq {
    workspace_id: String,
    #[serde(default)]
    name: Option<String>,
}

async fn tab_create(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TabCreateReq>,
) -> Result<Json<Value>, ApiError> {
    let id = state.sessions.create_tab(&req.workspace_id, req.name)?;
    Ok(Json(json!({ "tab_id": id })))
}

#[derive(Deserialize)]
struct TabIdReq {
    tab_id: String,
    #[serde(default)]
    name: Option<String>,
}

async fn tab_close(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TabIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.close_tab(&req.tab_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn tab_rename(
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
struct PaneOpenReq {
    tab_id: String,
    kind: PaneKind,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    target: Option<SplitTarget>,
}

async fn pane_open(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneOpenReq>,
) -> Result<Json<crate::sessions::Pane>, ApiError> {
    let pane = state.sessions.open_pane(OpenPane {
        tab_id: req.tab_id,
        kind: req.kind,
        cwd: req.cwd.map(PathBuf::from),
        url: req.url,
        target: req.target,
    })?;
    Ok(Json(pane))
}

#[derive(Deserialize)]
struct PaneIdReq {
    pane_id: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    url: Option<String>,
}

async fn pane_close(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.close_pane(&req.pane_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn pane_rename(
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

async fn pane_focus(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PaneIdReq>,
) -> Result<StatusCode, ApiError> {
    state.sessions.focus_pane(&req.pane_id)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn pane_set_url(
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
struct RatioReq {
    tab_id: String,
    split_id: u64,
    ratio: f32,
}

async fn layout_ratio(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RatioReq>,
) -> Result<StatusCode, ApiError> {
    state
        .sessions
        .set_ratio(&req.tab_id, req.split_id, req.ratio)?;
    Ok(StatusCode::NO_CONTENT)
}

/* ---------------------------- agent: image ------------------------------ */

#[derive(Deserialize)]
struct ImageReq {
    pane_id: String,
    #[serde(default)]
    filename: Option<String>,
    data_base64: String,
}

/// Accept a pasted image from the browser, write it to the pastes dir, and
/// type its path into the pane's shell (agents attach an image by path).
async fn agent_image(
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
struct EnsureReq {
    workspace_id: String,
}

/// Ensure the isolated desktop for a workspace is running; returns the display
/// number the browser uses as the websockify `?token`.
async fn desktop_ensure(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<EnsureReq>,
) -> Result<Json<Value>, ApiError> {
    match desktop::ensure_for_workspace(
        state.cfg.clone(),
        &state.desktops,
        &state.sessions,
        &req.workspace_id,
    )
    .await
    {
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

/* -------------------------------- events -------------------------------- */

/// Every event is bridge-generated now: session `state_changed`/`pane_exited`
/// plus `ui.open_url`/`ui.open_desktop` focus hints, all on the one bus.
async fn events(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let mut ui_rx = state.ui_tx.subscribe();

    let stream = async_stream::stream! {
        // Tell the client we are up; it can reset any "disconnected" banner.
        yield Ok(Event::default().data(r#"{"type":"bridge_connected"}"#));

        loop {
            match ui_rx.recv().await {
                Ok(msg) => yield Ok(Event::default().data(msg)),
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    // Coalescable events only — a refresh catches the client up.
                    tracing::warn!("SSE client lagged; dropped {n} events");
                    yield Ok(Event::default().data(r#"{"type":"state_changed","reason":"lagged"}"#));
                }
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }

        yield Ok(Event::default().data(r#"{"type":"bridge_disconnected"}"#));
    };

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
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

    #[test]
    fn cookie_value_finds_named_cookie() {
        assert_eq!(
            cookie_value("a=1; herdr_preview=tok; b=2", "herdr_preview"),
            Some("tok".to_string())
        );
        assert_eq!(
            cookie_value("herdr_preview=tok", "herdr_preview"),
            Some("tok".into())
        );
        assert_eq!(cookie_value("herdr_previewx=tok", "herdr_preview"), None);
        assert_eq!(cookie_value("", "herdr_preview"), None);
    }
}
