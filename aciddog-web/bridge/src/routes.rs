//! HTTP surface: login, health, a guarded RPC passthrough, and the SSE event
//! stream. Everything under `/api` except login and health requires a token.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{DefaultBodyLimit, FromRef, Query, State};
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
use crate::files::{self, FsError};
use crate::herdr::{self, HerdrError};
use crate::herdrclient::HerdrClient;

/// Per-browser terminal viewport size (cols, rows, last-seen).
pub type Viewports = Arc<tokio::sync::Mutex<HashMap<String, (u16, u16, Instant)>>>;

// herdr's own chrome (sidebar/statusline) sits outside the pane area; add it so
// the pane area ≈ the browser's reported canvas. Defaults when nobody's viewing.
const CHROME_COLS: u16 = 26;
const CHROME_ROWS: u16 = 1;
pub const DEFAULT_COLS: u16 = 120;
pub const DEFAULT_ROWS: u16 = 40;

/// Shared axum state: config, a broadcast of UI commands (from the agent socket)
/// forwarded to the browser over SSE, the live per-workspace desktops, and the
/// headless herdr client + reported viewports that drive its size.
#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<Config>,
    pub ui_tx: broadcast::Sender<String>,
    pub desktops: Desktops,
    pub herdr_client: Option<Arc<HerdrClient>>,
    pub viewports: Viewports,
}

/// Recompute the herdr client size from the (pruned) viewports: the min across
/// live browsers, plus herdr's chrome. Returns the size it applied.
pub async fn apply_viewport_size(state: &AppState) {
    let now = Instant::now();
    let (cols, rows) = {
        let mut vp = state.viewports.lock().await;
        vp.retain(|_, (_, _, ts)| now.duration_since(*ts) < Duration::from_secs(8));
        if vp.is_empty() {
            (DEFAULT_COLS, DEFAULT_ROWS)
        } else {
            let c = vp.values().map(|v| v.0).min().unwrap_or(DEFAULT_COLS);
            let r = vp.values().map(|v| v.1).min().unwrap_or(DEFAULT_ROWS);
            (c + CHROME_COLS, r + CHROME_ROWS)
        }
    };
    if let Some(client) = &state.herdr_client {
        client.resize(cols, rows);
    }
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
        .route("/api/rpc", post(rpc))
        .route(
            "/api/agent/image",
            post(agent_image).layer(DefaultBodyLimit::max(IMAGE_BODY_LIMIT)),
        )
        .route("/api/desktop/ensure", post(desktop_ensure))
        .route("/api/terminal/viewport", post(terminal_viewport))
        .route("/api/fs/list", get(fs_list))
        .route("/api/fs/read", get(fs_read))
        .route("/api/git/status", get(git_status))
        .route("/api/git/diff", get(git_diff))
        .route("/api/events", get(events))
        // nginx auth_request gates for the surfaces that bypass /api (not
        // proxied externally — only nginx's internal subrequests reach them).
        .route("/internal/ws-auth", get(ws_auth))
        .route("/internal/preview-auth", get(preview_auth))
        .with_state(state)
}

/* ----------------------------- error type ------------------------------- */

pub struct ApiError {
    status: StatusCode,
    code: String,
    message: String,
}

impl ApiError {
    pub fn unauthorized() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            code: "unauthorized".into(),
            message: "invalid credentials or token".into(),
        }
    }
    pub fn forbidden(method: &str) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "method_not_allowed".into(),
            message: format!("method '{method}' is not permitted"),
        }
    }
    pub fn unavailable(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::SERVICE_UNAVAILABLE,
            code: "herdr_unavailable".into(),
            message: message.into(),
        }
    }
    pub fn herdr(code: String, message: String) -> Self {
        Self {
            status: StatusCode::BAD_GATEWAY,
            code,
            message,
        }
    }
    pub fn internal(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::INTERNAL_SERVER_ERROR,
            code: "internal".into(),
            message: message.into(),
        }
    }
    pub fn not_found(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            code: "not_found".into(),
            message: message.into(),
        }
    }
}

impl From<FsError> for ApiError {
    fn from(e: FsError) -> Self {
        match e {
            FsError::NotFound(p) => ApiError::not_found(format!("not found: {p}")),
            FsError::Forbidden(p) => Self {
                status: StatusCode::FORBIDDEN,
                code: "path_outside_root".into(),
                message: format!("path is outside the allowed root: {p}"),
            },
            FsError::Io(m) => ApiError::internal(m),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({ "error": { "code": self.code, "message": self.message } })),
        )
            .into_response()
    }
}

impl From<HerdrError> for ApiError {
    fn from(e: HerdrError) -> Self {
        match e {
            HerdrError::Unavailable(m) => ApiError::unavailable(m),
            HerdrError::Herdr { code, message } => ApiError::herdr(code, message),
            HerdrError::Protocol(m) => ApiError::internal(m),
        }
    }
}

/* ------------------------------- health --------------------------------- */

async fn health(State(state): State<AppState>) -> Json<Value> {
    let cfg = &state.cfg;
    let connected = herdr::is_up(&cfg.socket_path).await;
    Json(json!({
        "herdr": if connected { "connected" } else { "down" },
        "features": { "desktop": cfg.feature_desktop, "preview": cfg.feature_preview },
        "previewDefaultUrl": cfg.preview_default_url,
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

/* --------------------------------- rpc ---------------------------------- */

#[derive(Deserialize)]
struct RpcReq {
    method: String,
    #[serde(default)]
    params: Value,
}

/// Allow read + drive methods; deny anything that would reconfigure or stop the
/// server or touch plugins/integrations.
fn method_allowed(method: &str) -> bool {
    if matches!(method, "ping" | "notification.show") {
        return true;
    }
    const ALLOWED_PREFIXES: &[&str] = &[
        "workspace.",
        "tab.",
        "pane.",
        "agent.",
        "layout.",
        "worktree.",
    ];
    ALLOWED_PREFIXES.iter().any(|p| method.starts_with(p))
}

async fn rpc(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RpcReq>,
) -> Result<Json<Value>, ApiError> {
    if !method_allowed(&req.method) {
        return Err(ApiError::forbidden(&req.method));
    }
    let params = if req.params.is_null() {
        json!({})
    } else {
        req.params
    };
    let result = herdr::rpc(&state.cfg.socket_path, &req.method, params).await?;
    Ok(Json(result))
}

/* ---------------------------- agent: image ------------------------------ */

#[derive(Deserialize)]
struct ImageReq {
    pane_id: String,
    #[serde(default)]
    filename: Option<String>,
    data_base64: String,
}

/// Accept a pasted image from the browser, write it to the pastes dir, and hand
/// its path to the pane (agents like Claude Code attach an image by path).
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
        .map_err(|e| ApiError::internal(format!("bad image data: {e}")))?;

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
    herdr::rpc(
        &state.cfg.socket_path,
        "pane.send_text",
        json!({ "pane_id": req.pane_id, "text": format!("{path_str} ") }),
    )
    .await?;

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
        &state.ui_tx,
        &req.workspace_id,
    )
    .await
    {
        Some(n) => Ok(Json(json!({ "number": n }))),
        None => Err(ApiError::not_found("workspace not found")),
    }
}

/* ------------------------ terminal: viewport size ----------------------- */

#[derive(Deserialize)]
struct ViewportReq {
    id: String,
    cols: u16,
    rows: u16,
}

// Sanity bounds for reported viewports — a rogue value would balloon the PTY.
const MAX_COLS: u16 = 500;
const MAX_ROWS: u16 = 200;

/// A browser reports the character size of its terminals view; the herdr client
/// is sized to the smallest across connected browsers.
async fn terminal_viewport(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ViewportReq>,
) -> StatusCode {
    if (20..=MAX_COLS).contains(&req.cols) && (5..=MAX_ROWS).contains(&req.rows) {
        state
            .viewports
            .lock()
            .await
            .insert(req.id, (req.cols, req.rows, Instant::now()));
    }
    apply_viewport_size(&state).await;
    StatusCode::NO_CONTENT
}

/* ---------------------------- files / git ------------------------------- */

#[derive(Deserialize)]
struct PathQ {
    path: String,
}

#[derive(Deserialize)]
struct DirQ {
    dir: String,
}

#[derive(Deserialize)]
struct DirPathQ {
    dir: String,
    path: String,
}

async fn fs_list(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<PathQ>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(files::list_dir(&state.cfg.fs_root, &q.path).await?))
}

async fn fs_read(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<PathQ>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(files::read_file(&state.cfg.fs_root, &q.path).await?))
}

async fn git_status(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<DirQ>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(files::git_status(&state.cfg.fs_root, &q.dir).await?))
}

async fn git_diff(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<DirPathQ>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        files::git_diff(&state.cfg.fs_root, &q.dir, &q.path).await?,
    ))
}

fn sanitize_filename(name: Option<&str>) -> String {
    let base = name
        .and_then(|n| n.rsplit(['/', '\\']).next())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("paste.png");
    base.chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect()
}

/* -------------------------------- events -------------------------------- */

async fn events(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let sock = state.cfg.socket_path.clone();
    let mut ui_rx = state.ui_tx.subscribe();

    let stream = async_stream::stream! {
        // Tell the client we are up; it can reset any "disconnected" banner.
        yield Ok(Event::default().data(r#"{"type":"bridge_connected"}"#));

        // Agent-status subscriptions need a pane_id each, and herdr resets the
        // connection on a second events.subscribe — so when an unseen pane
        // appears, reopen the stream with the full pane set. `known`
        // accumulates every pane id seen on this SSE connection (herdr's
        // replay-on-subscribe includes *historical* events, even for panes
        // that no longer exist, so it must never be rebuilt from pane.list
        // alone — each unseen pane triggers at most one reopen).
        let mut known: std::collections::HashSet<String> = std::collections::HashSet::new();
        'reopen: loop {
            let pane_ids = herdr::all_pane_ids(&sock).await;
            known.extend(pane_ids.iter().cloned());
            let mut lines = match herdr::open_event_stream(&sock, &pane_ids).await {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!("event stream open failed: {e}");
                    break 'reopen;
                }
            };
            loop {
                tokio::select! {
                    // herdr events (one JSON object per line, forwarded verbatim)
                    line = lines.next_line() => match line {
                        Ok(Some(l)) if l.trim().is_empty() => continue,
                        Ok(Some(l)) => {
                            let unseen = created_pane_id(&l).filter(|id| !known.contains(id));
                            yield Ok(Event::default().data(l));
                            if let Some(id) = unseen {
                                known.insert(id.clone());
                                // Replays include long-dead panes; only a pane
                                // that exists right now warrants a resubscribe
                                // (which replays the whole log again).
                                if herdr::all_pane_ids(&sock).await.contains(&id) {
                                    continue 'reopen;
                                }
                            }
                        }
                        Ok(None) => break 'reopen,
                        Err(e) => {
                            tracing::warn!("event stream read failed: {e}");
                            break 'reopen;
                        }
                    },
                    // UI commands from the agent socket
                    ui = ui_rx.recv() => match ui {
                        Ok(msg) => yield Ok(Event::default().data(msg)),
                        Err(broadcast::error::RecvError::Lagged(n)) => {
                            tracing::warn!("SSE client lagged; dropped {n} UI events");
                            continue;
                        }
                        Err(broadcast::error::RecvError::Closed) => continue,
                    },
                }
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

/// If `line` is a `pane_created` event, return the new pane's id. Envelope:
/// `{"data":{"pane":{"pane_id":...},"type":"pane_created"},"event":"pane_created"}`.
fn created_pane_id(line: &str) -> Option<String> {
    let v: Value = serde_json::from_str(line).ok()?;
    let data = v.get("data")?;
    if data.get("type").and_then(Value::as_str) != Some("pane_created") {
        return None;
    }
    let id = data
        .get("pane")
        .and_then(|p| p.get("pane_id"))
        .or_else(|| data.get("pane_id"))
        .and_then(Value::as_str)?;
    Some(id.to_string())
}
