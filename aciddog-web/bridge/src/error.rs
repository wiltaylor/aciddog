//! The one HTTP error type every handler returns, plus conversions from the
//! domain error enums.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::files::FsError;
use crate::herdr::HerdrError;
use crate::plugins::PluginError;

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

impl From<PluginError> for ApiError {
    fn from(e: PluginError) -> Self {
        match e {
            PluginError::InvalidInput(m) => Self {
                status: StatusCode::BAD_REQUEST,
                code: "invalid_input".into(),
                message: m,
            },
            PluginError::AgentNotInstalled(a) => {
                ApiError::not_found(format!("agent '{a}' is not installed"))
            }
            PluginError::Unsupported(m) => Self {
                status: StatusCode::NOT_IMPLEMENTED,
                code: "agent_unsupported".into(),
                message: m,
            },
            PluginError::CliFailed { status, stderr } => Self {
                status: StatusCode::BAD_GATEWAY,
                code: "agent_cli_failed".into(),
                message: match status {
                    Some(s) => format!("agent CLI exited with status {s}: {stderr}"),
                    None => format!("agent CLI was killed: {stderr}"),
                },
            },
            PluginError::Timeout(m) => Self {
                status: StatusCode::GATEWAY_TIMEOUT,
                code: "agent_cli_timeout".into(),
                message: m,
            },
            PluginError::Fs(e) => e.into(),
        }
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

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (
            self.status,
            Json(json!({ "error": { "code": self.code, "message": self.message } })),
        )
            .into_response()
    }
}
