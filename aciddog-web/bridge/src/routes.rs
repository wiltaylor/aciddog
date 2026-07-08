//! HTTP surface: login, health, a guarded RPC passthrough, and the SSE event
//! stream. Everything under `/api` except login and health requires a token.

use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures::Stream;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::{self, AuthUser};
use crate::config::Config;
use crate::herdr::{self, HerdrError};

pub fn router(cfg: Arc<Config>) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/auth/login", post(login))
        .route("/api/rpc", post(rpc))
        .route("/api/events", get(events))
        .with_state(cfg)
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

async fn health(State(cfg): State<Arc<Config>>) -> Json<Value> {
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

async fn login(
    State(cfg): State<Arc<Config>>,
    Json(req): Json<LoginReq>,
) -> Result<Json<Value>, ApiError> {
    let user_ok = req.user == cfg.user;
    let pass_ok = bcrypt::verify(&req.pass, &cfg.pass_hash).unwrap_or(false);
    if !(user_ok && pass_ok) {
        return Err(ApiError::unauthorized());
    }
    let (token, expires_at) = auth::issue(&cfg, &req.user)?;
    Ok(Json(json!({ "token": token, "expiresAt": expires_at })))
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
    State(cfg): State<Arc<Config>>,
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
    let result = herdr::rpc(&cfg.socket_path, &req.method, params).await?;
    Ok(Json(result))
}

/* -------------------------------- events -------------------------------- */

async fn events(
    _auth: AuthUser,
    State(cfg): State<Arc<Config>>,
) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let sock = cfg.socket_path.clone();

    let stream = async_stream::stream! {
        // Tell the client we are up; it can reset any "disconnected" banner.
        yield Ok(Event::default().data(r#"{"type":"bridge_connected"}"#));

        let pane_ids = herdr::all_pane_ids(&sock).await;
        match herdr::open_event_stream(&sock, &pane_ids).await {
            Ok(mut lines) => {
                loop {
                    match lines.next_line().await {
                        Ok(Some(line)) if line.trim().is_empty() => continue,
                        // herdr already sends one JSON object per line; forward
                        // it verbatim as the SSE data payload.
                        Ok(Some(line)) => yield Ok(Event::default().data(line)),
                        Ok(None) | Err(_) => break,
                    }
                }
            }
            Err(_) => { /* fall through to disconnect notice */ }
        }

        yield Ok(Event::default().data(r#"{"type":"bridge_disconnected"}"#));
    };

    Sse::new(stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("keep-alive"),
    )
}
