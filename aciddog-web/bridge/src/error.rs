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
            // Rendering shared with the job view — see `pkg::cli_failed_text`.
            PkgError::CliFailed {
                bin,
                status,
                stderr,
            } => Self {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                code: "pkg_cli_failed".into(),
                message: crate::pkg::cli_failed_text(&bin, status, &stderr),
            },
            // Deliberately *not* `pkg_cli_failed`: no CLI was involved. These
            // are the bridge's own read/write/rename failures, and they used
            // to borrow that code — so the wire said a subprocess had failed
            // for an event with no subprocess in it (#18). `internal` is what
            // every other such failure in the bridge already answers with,
            // including `FsError::Io` above.
            PkgError::Internal(m) => ApiError::internal(m),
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
    /// playwright, npm *and* the package-draft `git`, so the rendering has to
    /// name the child it actually ran: a refused `git push` reported as
    /// "aciddog-pkg exited with status 128" sends the reader to the wrong
    /// tool. 1e8a5ed stopped it claiming the wrong one; #18 gave the type the
    /// name so it can assert the right one.
    #[test]
    fn a_cli_failure_names_the_binary_that_failed() {
        let refused: ApiError = PkgError::CliFailed {
            bin: "git".into(),
            status: Some(128),
            stderr: "Permission denied (publickey)".into(),
        }
        .into();
        assert!(
            refused.message.starts_with("git "),
            "did not name the child that ran: {}",
            refused.message
        );
        assert!(
            !refused.message.contains("aciddog-pkg"),
            "named a tool that never ran: {}",
            refused.message
        );
        assert!(refused.message.contains("128"));
        assert!(refused.message.contains("Permission denied (publickey)"));

        // The sibling binaries are the reason a fixed string could not work.
        for bin in ["aciddog-pkg", "aciddog-subman", "npm", "playwright"] {
            let e: ApiError = PkgError::CliFailed {
                bin: bin.into(),
                status: Some(1),
                stderr: "boom".into(),
            }
            .into();
            assert!(e.message.starts_with(bin), "{}", e.message);
        }
    }

    /// The other half of 1e8a5ed, and the constraint on #18: roughly forty of
    /// this type's construction sites are `read`/`write`/`rename` failures
    /// that never ran a child at all. Giving `CliFailed` a binary must not
    /// hand those one — "aciddog-pkg was killed: read /w/package.wcl: No such
    /// file or directory" describes an event that did not happen — so they
    /// are a variant of their own, with no binary, no status and no CLI error
    /// code.
    #[test]
    fn an_internal_failure_names_no_binary_and_no_process() {
        let e: ApiError =
            PkgError::Internal("read /w/package.wcl: No such file or directory".into()).into();
        assert_eq!(e.message, "read /w/package.wcl: No such file or directory");
        for claim in ["aciddog-pkg", "killed", "exited with status", "command"] {
            assert!(
                !e.message.contains(claim),
                "claimed {claim:?} for a failure with no child: {}",
                e.message
            );
        }
        assert_eq!(
            e.code, "internal",
            "a filesystem failure must not answer as a CLI failure"
        );
    }

    /// The job view renders the same variants. They agree by construction —
    /// `CliFailed` goes through `pkg::cli_failed_text` on both paths — so
    /// this pins that the HTTP mapping still routes through it rather than
    /// growing a second copy.
    #[test]
    fn the_job_rendering_agrees_with_the_http_one() {
        for e in [
            PkgError::CliFailed {
                bin: "aciddog-pkg".into(),
                status: Some(2),
                stderr: "no such package".into(),
            },
            PkgError::CliFailed {
                bin: "npm".into(),
                status: None,
                stderr: "No such file or directory (os error 2)".into(),
            },
            PkgError::Internal("write /w/x: No space left on device".into()),
        ] {
            let job = crate::pkg::pkg_error_text(&e);
            let http: ApiError = e.into();
            assert_eq!(job, http.message);
        }
    }
}
