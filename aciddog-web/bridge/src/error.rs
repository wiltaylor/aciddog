//! The one HTTP error type every handler returns, plus conversions from the
//! domain error enums.

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::json;

use crate::files::FsError;
use crate::pkg::PkgError;
use crate::sessions::SessionError;

#[derive(Debug)]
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
    pub fn bad_request(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::BAD_REQUEST,
            code: "bad_request".into(),
            message: message.into(),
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
    /// Refused because the caller's capability does not reach this far — an
    /// agent API grant outside its workspace. Distinct from `unauthorized`:
    /// the credential is good, the target is not.
    pub fn forbidden(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            code: "out_of_scope".into(),
            message: message.into(),
        }
    }
    pub fn conflict(message: impl Into<String>) -> Self {
        Self {
            status: StatusCode::CONFLICT,
            code: "conflict".into(),
            message: message.into(),
        }
    }
    /// The human-readable detail, for callers that record errors as plain
    /// text (cron last-run statuses) rather than HTTP responses.
    pub fn message(&self) -> &str {
        &self.message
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

impl From<PkgError> for ApiError {
    fn from(e: PkgError) -> Self {
        match e {
            PkgError::InvalidInput(m) => Self {
                status: StatusCode::BAD_REQUEST,
                code: "invalid_input".into(),
                message: m,
            },
            PkgError::NotInstalled(b) => ApiError::not_found(format!("'{b}' is not installed")),
            // 500, not 502: a failed subprocess is this server's failure to
            // report — 502 reads as a proxy/tunnel outage and sends people
            // debugging the wrong layer.
            // Rendering shared with the job view — see `pkg::cli_failed_text`
            // for why it names no binary.
            PkgError::CliFailed { status, stderr } => Self {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                code: "pkg_cli_failed".into(),
                message: crate::pkg::cli_failed_text(status, &stderr),
            },
            PkgError::Timeout(m) => Self {
                status: StatusCode::GATEWAY_TIMEOUT,
                code: "pkg_cli_timeout".into(),
                message: m,
            },
            PkgError::Fs(e) => e.into(),
        }
    }
}

impl From<crate::taskman::TaskdError> for ApiError {
    fn from(e: crate::taskman::TaskdError) -> Self {
        use crate::taskman::TaskdError;
        match e {
            TaskdError::Unavailable => Self {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: "taskd_unavailable".into(),
                message: "aciddog-task daemon is not running".into(),
            },
            TaskdError::Timeout => Self {
                status: StatusCode::GATEWAY_TIMEOUT,
                code: "taskd_timeout".into(),
                message: "aciddog-task daemon did not respond in time".into(),
            },
            TaskdError::Protocol(m) => Self {
                status: StatusCode::BAD_GATEWAY,
                code: "taskd_protocol".into(),
                message: m,
            },
            TaskdError::Rpc { code, message } => Self {
                status: StatusCode::BAD_REQUEST,
                code: "taskd_rejected".into(),
                message: format!("{message} (rpc {code})"),
            },
        }
    }
}

impl From<crate::gitrepo::GitError> for ApiError {
    fn from(e: crate::gitrepo::GitError) -> Self {
        use crate::gitrepo::GitError;
        match e {
            GitError::InvalidInput(m) => Self {
                status: StatusCode::BAD_REQUEST,
                code: "invalid_input".into(),
                message: m,
            },
            GitError::NotFound(m) => ApiError::not_found(m),
            GitError::Conflict(m) => Self {
                status: StatusCode::CONFLICT,
                code: "git_conflict".into(),
                message: m,
            },
            // 500, not 502 — same reasoning as pkg_cli_failed above.
            GitError::CliFailed(m) => Self {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                code: "git_cli_failed".into(),
                message: m,
            },
            GitError::Timeout(m) => Self {
                status: StatusCode::GATEWAY_TIMEOUT,
                code: "git_cli_timeout".into(),
                message: m,
            },
            GitError::Fs(e) => e.into(),
            GitError::Io(m) => ApiError::internal(m),
        }
    }
}

impl From<SessionError> for ApiError {
    fn from(e: SessionError) -> Self {
        match e {
            SessionError::NotFound(m) => ApiError::not_found(m),
            SessionError::BadRequest(m) => ApiError::bad_request(m),
            SessionError::Spawn(m) => ApiError::internal(format!("spawn failed: {m}")),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        // Forge envelope error shape ({ok:false, error}) so `@forge/client`'s
        // `request()` surfaces the message on throw. Success bodies stay plain
        // JSON (no `ok` key) and are returned raw by the client.
        (
            self.status,
            Json(json!({ "ok": false, "error": format!("{}: {}", self.code, self.message) })),
        )
            .into_response()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `PkgError` is the error type for aciddog-pkg, aciddog-subman,
    /// playwright, npm *and* the package-draft `git` — and for ~40 plain
    /// filesystem failures besides, which reach `CliFailed` with no status.
    /// So the rendering must not claim a binary it cannot know: a refused
    /// `git push` reported as "aciddog-pkg exited with status 128" sends the
    /// reader to the wrong tool, and a failed `read package.wcl` reported as
    /// "aciddog-pkg was killed" describes an event that never happened.
    #[test]
    fn a_cli_failure_does_not_claim_a_binary_it_cannot_know() {
        let exited: ApiError = PkgError::CliFailed {
            status: Some(128),
            stderr: "Permission denied (publickey)".into(),
        }
        .into();
        assert!(
            !exited.message.contains("aciddog-pkg"),
            "named a binary it cannot know: {}",
            exited.message
        );
        assert!(exited.message.contains("128"));
        assert!(exited.message.contains("Permission denied (publickey)"));

        let fs_shaped: ApiError = PkgError::CliFailed {
            status: None,
            stderr: "read /w/package.wcl: No such file or directory".into(),
        }
        .into();
        assert!(
            !fs_shaped.message.contains("aciddog-pkg"),
            "named a binary it cannot know: {}",
            fs_shaped.message
        );
        assert!(
            !fs_shaped.message.contains("killed"),
            "a filesystem failure is not a killed process: {}",
            fs_shaped.message
        );
        assert!(fs_shaped
            .message
            .contains("read /w/package.wcl: No such file or directory"));
    }

    /// The job view renders the same variant. It agrees by construction —
    /// both go through `pkg::cli_failed_text` — so this pins that the HTTP
    /// mapping still routes through it rather than growing a second copy.
    #[test]
    fn the_job_rendering_agrees_with_the_http_one() {
        let e = PkgError::CliFailed {
            status: None,
            stderr: "write /w/x: No space left on device".into(),
        };
        let job = crate::pkg::pkg_error_text(&e);
        let http: ApiError = e.into();
        assert_eq!(job, http.message);
    }
}
