//! HTTP surface: login, health, a guarded RPC passthrough, and the SSE event
//! stream. Everything under `/api` except login and health requires a token.

use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
use crate::herdr;
use crate::herdrclient::HerdrClient;
use crate::plugins;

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
    pub plugin_locks: plugins::Locks,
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
        .route("/api/fs/list", get(files::list_handler))
        .route("/api/fs/read", get(files::read_handler))
        .route("/api/fs/write", post(files::write_handler))
        .route("/api/git/status", get(files::status_handler))
        .route("/api/git/diff", get(files::diff_handler))
        // Settings: plugin/marketplace manager (shells out to agent CLIs; NOT
        // /api/rpc, which deliberately denies herdr's own plugin methods).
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
    let connected = herdr::is_up(&cfg.socket_path).await;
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
        "herdr": if connected { "connected" } else { "down" },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn method_allowlist_allows_reads_and_drives() {
        for m in [
            "ping",
            "notification.show",
            "workspace.list",
            "workspace.create",
            "tab.list",
            "pane.read",
            "pane.send_text",
            "agent.list",
            "layout.get",
            "worktree.list",
        ] {
            assert!(method_allowed(m), "{m} should be allowed");
        }
    }

    #[test]
    fn method_allowlist_denies_admin_surface() {
        for m in [
            "server.shutdown",
            "config.set",
            "plugin.install",
            "events.subscribe",
            "panes", // prefix match must include the dot
            "workspaces",
            "",
        ] {
            assert!(!method_allowed(m), "{m} should be denied");
        }
    }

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

    #[test]
    fn created_pane_id_parses_the_event_envelope() {
        let line =
            r#"{"data":{"pane":{"pane_id":"w1:p2"},"type":"pane_created"},"event":"pane_created"}"#;
        assert_eq!(created_pane_id(line), Some("w1:p2".to_string()));
        // other events and non-JSON lines are ignored
        assert_eq!(
            created_pane_id(r#"{"data":{"type":"pane_closed","pane_id":"w1:p2"}}"#),
            None
        );
        assert_eq!(created_pane_id("not json"), None);
    }
}
