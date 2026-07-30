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

    /// Turn a sibling-daemon RPC failure into the status the caller can act
    /// on: not there (503), too slow (504), spoke badly (502), refused the
    /// call (400). This is the whole point of `jsonrpc::RpcError` — collapsing
    /// the four into one 500 is what memory and remote control both did before
    /// #29, so "the memory daemon is not installed" and "you asked for a vault
    /// that does not exist" arrived at the browser indistinguishable.
    ///
    /// The daemon's identity is a *parameter* because `RpcError` deliberately
    /// carries none: one client (`jsonrpc`) serves all three siblings and only
    /// the caller knows which socket it dialled (#15). That is also why this
    /// is a plain constructor and not a second `From` impl — a `From` cannot
    /// be told. It takes two facts, not one:
    ///
    /// - `code` is the **wire** prefix (`<code>_unavailable` and friends).
    ///   It is not cosmetic: `aciddog-cli/src/client.rs` and
    ///   `src/api/client.ts` both key the task board's offline hint off the
    ///   literal string `taskd_unavailable`, so it cannot be derived from the
    ///   human name.
    /// - `daemon` is how the failure is named to a human.
    pub fn from_rpc(e: crate::jsonrpc::RpcError, code: &str, daemon: &str) -> Self {
        use crate::jsonrpc::RpcError;
        match e {
            RpcError::Unavailable => Self {
                status: StatusCode::SERVICE_UNAVAILABLE,
                code: format!("{code}_unavailable"),
                message: format!("{daemon} is not running"),
            },
            RpcError::Timeout => Self {
                status: StatusCode::GATEWAY_TIMEOUT,
                code: format!("{code}_timeout"),
                message: format!("{daemon} did not respond in time"),
            },
            // The daemon's own words, unprefixed: a protocol fault is already
            // about the exchange, and the code names the daemon.
            RpcError::Protocol(m) => Self {
                status: StatusCode::BAD_GATEWAY,
                code: format!("{code}_protocol"),
                message: m,
            },
            RpcError::Rpc { code: rpc, message } => Self {
                status: StatusCode::BAD_REQUEST,
                code: format!("{code}_rejected"),
                message: format!("{message} (rpc {rpc})"),
            },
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

/// The task daemon's own conversion, and the reason `from_rpc` exists rather
/// than a third copy of this table. `TaskdError` *is* `jsonrpc::RpcError`
/// (an alias since #15), so this impl covers every caller that `?`s a task
/// daemon call — roughly thirty of them in `taskman.rs` — and it must keep
/// producing the exact codes and wording it always has: `taskd_unavailable` is
/// matched by string in the CLI and the frontend.
impl From<crate::taskman::TaskdError> for ApiError {
    fn from(e: crate::taskman::TaskdError) -> Self {
        ApiError::from_rpc(e, "taskd", "aciddog-task daemon")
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

    /// The task daemon's four codes and their exact wording are a **wire
    /// contract**, not internal detail: `aciddog-cli/src/client.rs` and
    /// `src/api/client.ts` both decide "the board is offline, show the hint
    /// instead of an error banner" by looking for the literal string
    /// `taskd_unavailable`. #29 routed this impl through `from_rpc` to stop
    /// there being three copies of the table; this pins that the refactor
    /// changed nothing a client can see.
    #[test]
    fn the_task_daemons_codes_and_wording_are_unchanged() {
        use crate::jsonrpc::RpcError;
        let mapped = |e: RpcError| -> ApiError { e.into() };

        let down = mapped(RpcError::Unavailable);
        assert_eq!(down.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(down.code, "taskd_unavailable");
        assert_eq!(down.message, "aciddog-task daemon is not running");

        let slow = mapped(RpcError::Timeout);
        assert_eq!(slow.status, StatusCode::GATEWAY_TIMEOUT);
        assert_eq!(slow.code, "taskd_timeout");
        assert_eq!(slow.message, "aciddog-task daemon did not respond in time");

        // A protocol fault carries the daemon's own detail, unprefixed.
        let bad = mapped(RpcError::Protocol("daemon closed the connection".into()));
        assert_eq!(bad.status, StatusCode::BAD_GATEWAY);
        assert_eq!(bad.code, "taskd_protocol");
        assert_eq!(bad.message, "daemon closed the connection");

        let refused = mapped(RpcError::Rpc {
            code: -32020,
            message: "transition not allowed".into(),
        });
        assert_eq!(refused.status, StatusCode::BAD_REQUEST);
        assert_eq!(refused.code, "taskd_rejected");
        assert_eq!(refused.message, "transition not allowed (rpc -32020)");
    }

    /// The whole reason this is a constructor rather than a second `From`
    /// impl: `RpcError` names no daemon (one client serves three of them), so
    /// the same four modes have to be able to arrive under three identities.
    /// A `From` cannot be told which socket was dialled, which is how memory
    /// and remote control ended up reporting everything as a 500.
    #[test]
    fn another_daemon_gets_its_own_name_and_code_without_borrowing_taskds() {
        use crate::jsonrpc::RpcError;
        let down = ApiError::from_rpc(
            RpcError::Unavailable,
            "remote_control",
            "remote-control daemon",
        );
        assert_eq!(down.status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(down.code, "remote_control_unavailable");
        assert_eq!(down.message, "remote-control daemon is not running");

        let refused = ApiError::from_rpc(
            RpcError::Rpc {
                code: 0,
                message: "machine 'nas' does not exist".into(),
            },
            "remote_control",
            "remote-control daemon",
        );
        // A refusal is the caller's fault, so it is a 400 with the reason —
        // and the status is the same one taskd's refusals get, because the
        // taxonomy is shared even though the identity is not.
        assert_eq!(refused.status, StatusCode::BAD_REQUEST);
        assert_eq!(refused.code, "remote_control_rejected");
        assert!(!refused.code.contains("taskd"));
        assert!(refused.message.starts_with("machine 'nas' does not exist"));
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
