//! The bridge's client for the `aciddog-remote-control` daemon's local admin
//! socket, plus the routes over it.
//!
//! The exchange is the shared one (`jsonrpc`, #29). The hand-rolled client it
//! replaced had no connect budget, no call budget and no id matching, read
//! **exactly one line** (so a notification arriving first would have been
//! taken for the response), treated a *present* `"error": null` as a refusal,
//! and — alone among the three siblings — never sent the `"jsonrpc"` field at
//! all.
//!
//! **Sending it is the one wire change in the migration**, and it is a safe
//! one: the daemon deserialises the line into a plain serde struct with no
//! `deny_unknown_fields` (`aciddog-remote-control/src/local.rs`), so an extra
//! top-level key is dropped on the floor. `id`/`method`/`params`/`auth` are
//! unchanged, and the daemon echoes our `id` back, which is what makes id
//! matching work here at all.
//!
//! The daemon's error objects carry a **message and no code**, so a refusal
//! surfaces as `RpcError::Rpc { code: 0, .. }` — the message is the whole
//! signal, and it is what the HTTP body carries.

use std::time::Duration;

use anyhow::{Context, Result};
use axum::{
    body::Body,
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        Path, Query, State,
    },
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    Json,
};
use base64::Engine;
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::{
    auth::AuthUser,
    config::Config,
    error::ApiError,
    jsonrpc::{Rpc, RpcError},
    routes::AppState,
    workspace_store::{AgentDef, RemoteGrant},
};

/// How this daemon names itself in an HTTP failure: the wire code prefix and
/// the human name `ApiError::from_rpc` needs. One constant so the three
/// handlers cannot disagree about what they dialled.
const DAEMON_CODE: &str = "remote_control";
const DAEMON_NAME: &str = "remote-control daemon";

/// The daemon does not compute `endpoint.install_ssh`, it *performs* it: ssh
/// to another machine (allowing 15s for the connect alone), pull the endpoint
/// binary back off this bridge, install a systemd unit, pair. The ordinary
/// ten-second budget would abandon a half-finished install on the far host —
/// the daemon carries on regardless, so a timeout here buys nothing and
/// misreports a success in progress. Five minutes matches
/// `HERDR_WEB_PKG_TIMEOUT_SECS`, the bridge's other "a child is doing real
/// work over the network" ceiling.
const INSTALL_SSH_TIMEOUT: Duration = Duration::from_secs(300);

/// Administrator call (token from `cfg.remote_admin_token`), on the shared
/// client's default budgets.
async fn call(cfg: &Config, method: &str, params: Value) -> Result<Value, RpcError> {
    call_within(cfg, None, method, params).await
}

/// Same, with an explicit call budget for the one method that needs one.
async fn call_within(
    cfg: &Config,
    budget: Option<Duration>,
    method: &str,
    params: Value,
) -> Result<Value, RpcError> {
    let auth = admin_token(cfg).await?;
    let mut rpc = Rpc::at(&cfg.remote_sock).with_auth(auth.trim());
    if let Some(budget) = budget {
        rpc = rpc.with_call_timeout(budget);
    }
    rpc.call(method, params).await
}

/// The admin credential, from the file the daemon writes at startup.
///
/// A filesystem read *before* the exchange, so it has to be folded into the
/// same four modes. Missing is [`RpcError::Unavailable`], which is the claim
/// this check has always made in prose: the daemon writes this file early at
/// every startup, so no file means it never got that far (a boot FATAL, say).
/// That is the same fact as a socket nobody is listening on, so it earns the
/// same 503 rather than a 500 quoting a path the reader cannot act on.
/// Anything else — present but unreadable — keeps its path and its cause,
/// because "not running" would be a lie about a daemon that may well be up.
async fn admin_token(cfg: &Config) -> Result<String, RpcError> {
    match tokio::fs::read_to_string(&cfg.remote_admin_token).await {
        Ok(auth) => Ok(auth),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(RpcError::Unavailable),
        Err(error) => Err(RpcError::Protocol(format!(
            "read {}: {error}",
            cfg.remote_admin_token.display()
        ))),
    }
}

/// The four failure modes as an HTTP status. Before #29 every one of them was
/// `ApiError::internal`, so a daemon that is not installed, a call the daemon
/// refused and a genuine bridge fault all reached the browser as the same 500.
fn api_error(e: RpcError) -> ApiError {
    ApiError::from_rpc(e, DAEMON_CODE, DAEMON_NAME)
}

pub async fn issue(
    cfg: &Config,
    workspace: &str,
    def: &AgentDef,
    instance: Option<String>,
) -> Result<Option<String>> {
    if def.remotes.is_empty() {
        return Ok(None);
    }
    let value = call(
        cfg,
        "session.issue",
        json!({"workspace":workspace,"agent":def.name,"instance":instance,"grants":def.remotes}),
    )
    .await?;
    Ok(value["token"].as_str().map(str::to_owned))
}
/// Drop every capability held by one definition in one workspace, returning
/// how many were dropped so the caller can say what a live instance just lost.
pub async fn revoke_agent(cfg: &Config, workspace: &str, agent: &str) -> Result<u64> {
    let result = call(
        cfg,
        "session.revoke_agent",
        json!({"workspace":workspace,"agent":agent}),
    )
    .await?;
    Ok(result["revoked"].as_u64().unwrap_or_default())
}
pub async fn revoke(cfg: &Config, token: &str) -> Result<()> {
    call(cfg, "session.revoke", json!({"token":token})).await?;
    Ok(())
}
pub async fn validate_grants(cfg: &Config, grants: &[RemoteGrant]) -> Result<()> {
    if grants.is_empty() {
        return Ok(());
    }
    let value = call(cfg, "machine.list", json!({})).await?;
    let names = value["machines"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .filter_map(|m| m["name"].as_str().map(str::to_owned))
        .collect::<std::collections::HashSet<_>>();
    for grant in grants {
        if !names.contains(&grant.machine) {
            anyhow::bail!("remote machine '{}' does not exist", grant.machine)
        }
        for pattern in &grant.blocked_commands {
            regex::Regex::new(pattern)
                .with_context(|| format!("invalid remote block regex {pattern:?}"))?;
        }
    }
    Ok(())
}

const ADMIN_METHODS: &[&str] = &[
    "info",
    "pair.create",
    "pair.approve",
    "machine.list",
    "machine.connect",
    "machine.probe_ssh",
    "machine.add_ssh",
    "machine.delete",
    "transcript.list",
    "transcript.read",
    "transcript.delete",
];
#[derive(Deserialize)]
pub struct AdminReq {
    method: String,
    #[serde(default)]
    params: Value,
}
pub async fn admin_call(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<AdminReq>,
) -> Result<Json<Value>, ApiError> {
    if !ADMIN_METHODS.contains(&req.method.as_str()) {
        return Err(ApiError::bad_request("unsupported remote-control method"));
    }
    call(&state.cfg, &req.method, req.params)
        .await
        .map(Json)
        .map_err(api_error)
}

/// The URL external machines can reach this bridge on: the public tunnel URL
/// when one is running, else the bind address (fine on a LAN bind).
async fn public_base_url(cfg: &Config) -> String {
    if let Ok(url) = tokio::fs::read_to_string(&cfg.tunnel_url_file).await {
        let url = url.trim();
        if !url.is_empty() {
            return url.trim_end_matches('/').to_string();
        }
    }
    format!("http://{}", cfg.addr)
}

/// The pairing relay URL native endpoints dial, derived from the same base
/// (mirrors how the UI builds it from `window.location.origin`).
fn pairing_ws_url(base: &str) -> String {
    if let Some(rest) = base.strip_prefix("https://") {
        format!("wss://{rest}/api/remote-control/connect")
    } else if let Some(rest) = base.strip_prefix("http://") {
        format!("ws://{rest}/api/remote-control/connect")
    } else {
        format!("ws://{base}/api/remote-control/connect")
    }
}

/// Canonical on-disk arch directory + binary filename for a requested arch
/// (`uname -m` values on unix, `windows-x86_64` for the Windows exe).
fn normalize_arch(value: &str) -> Option<(&'static str, &'static str)> {
    match value.trim() {
        "x86_64" | "amd64" => Some(("x86_64", "aciddog-remote-control")),
        "aarch64" | "arm64" => Some(("aarch64", "aciddog-remote-control")),
        "windows-x86_64" | "windows-amd64" | "windows" => {
            Some(("windows-x86_64", "aciddog-remote-control.exe"))
        }
        _ => None,
    }
}

/// Decode a pairing code (base64url JSON, `aciddog-remote-control`'s
/// `PairCode`) and return its single-use token after a local expiry check.
fn pairing_code_token(code: &str) -> Result<String> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(code.trim())
        .context("pairing code is not base64url")?;
    let value: Value = serde_json::from_slice(&bytes).context("pairing code is not JSON")?;
    let expires_at = value["expires_at"]
        .as_i64()
        .context("malformed pairing code")?;
    if expires_at < chrono::Utc::now().timestamp() {
        anyhow::bail!("pairing code expired")
    }
    value["token"]
        .as_str()
        .map(str::to_owned)
        .context("malformed pairing code")
}

#[derive(Deserialize)]
pub struct EndpointBinaryQuery {
    #[serde(default)]
    code: String,
}

/// `GET /api/remote-control/endpoint-binary/{arch}?code=<pairing-code>` —
/// mounted OUTSIDE `AuthUser` (webhook precedent): the caller is `curl` on a
/// machine being onboarded, which cannot hold a forge JWT. It is gated on a
/// live pairing code instead — single-use, 10-minute, unguessable — validated
/// without consuming it via the daemon's `pair.check` (the subsequent
/// `endpoint pair` consumes it).
pub async fn endpoint_binary(
    Path(arch): Path<String>,
    Query(query): Query<EndpointBinaryQuery>,
    State(state): State<AppState>,
) -> Response {
    let Some((arch, filename)) = normalize_arch(&arch) else {
        return (
            StatusCode::BAD_REQUEST,
            "unsupported architecture (expected x86_64/amd64, aarch64/arm64 or windows-x86_64)",
        )
            .into_response();
    };
    let token = match pairing_code_token(&query.code) {
        Ok(token) => token,
        Err(error) => {
            tracing::warn!("endpoint-binary download rejected: {error:#}");
            return (StatusCode::FORBIDDEN, "invalid pairing code").into_response();
        }
    };
    if let Err(error) = call(&state.cfg, "pair.check", json!({"token": token})).await {
        tracing::warn!("endpoint-binary download rejected: {error:#}");
        return (StatusCode::FORBIDDEN, "invalid pairing code").into_response();
    }
    let path = state.cfg.endpoint_bin_dir.join(arch).join(filename);
    let file = match tokio::fs::File::open(&path).await {
        Ok(file) => file,
        Err(_) => {
            return (
                StatusCode::NOT_FOUND,
                "endpoint binaries not installed; build with `just aciddog-remote-control endpoint-cross-build`",
            )
                .into_response();
        }
    };
    let size = file.metadata().await.ok().map(|meta| meta.len());
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{filename}\""),
        );
    if let Some(size) = size {
        response = response.header(header::CONTENT_LENGTH, size);
    }
    response
        .body(Body::from_stream(tokio_util::io::ReaderStream::new(file)))
        .unwrap_or_else(|_| StatusCode::INTERNAL_SERVER_ERROR.into_response())
}

#[derive(Deserialize)]
pub struct InstallSshReq {
    host: String,
    #[serde(default)]
    port: Option<u16>,
    username: String,
    password: String,
    host_key: String,
    name: String,
}

/// `POST /api/remote-control/endpoint/install-ssh` — a dedicated
/// authenticated route rather than a passthrough method: the SSH password
/// must never transit the generic `/api/remote-control/call` surface. The
/// bridge mints the pairing code itself (with its externally reachable relay
/// URL), derives the download URL from the same base, and hands off to the
/// daemon's `endpoint.install_ssh` (askpass keeps the password out of argv).
pub async fn install_ssh(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<InstallSshReq>,
) -> Result<Json<Value>, ApiError> {
    let base = public_base_url(&state.cfg).await;
    let pair = call(
        &state.cfg,
        "pair.create",
        json!({"url": pairing_ws_url(&base)}),
    )
    .await
    .map_err(api_error)?;
    let code = pair["code"]
        .as_str()
        .ok_or_else(|| ApiError::internal("pair.create returned no code"))?;
    // The one call in the bridge that outlives the shared default budget —
    // see `INSTALL_SSH_TIMEOUT`.
    let result = call_within(
        &state.cfg,
        Some(INSTALL_SSH_TIMEOUT),
        "endpoint.install_ssh",
        json!({
            "host": req.host,
            "port": req.port.unwrap_or(22),
            "username": req.username,
            "password": req.password,
            "host_key": req.host_key,
            "name": req.name,
            "download_url": format!("{base}/api/remote-control/endpoint-binary"),
            "code": code,
        }),
    )
    .await
    .map_err(api_error)?;
    Ok(Json(result))
}

/// Public opaque WebSocket relay. Authentication happens inside the Noise
/// handshake at the remote-control daemon; this route never interprets frames.
pub async fn reverse_ws(State(state): State<AppState>, ws: WebSocketUpgrade) -> Response {
    ws.on_upgrade(move |socket| relay(socket, state.cfg.remote_native_url.clone()))
}
async fn relay(browser: WebSocket, url: String) {
    let Ok((upstream, _)) = tokio_tungstenite::connect_async(&url).await else {
        return;
    };
    let (mut bw, mut br) = browser.split();
    let (mut uw, mut ur) = upstream.split();
    let a = async {
        while let Some(Ok(message)) = br.next().await {
            let out = match message {
                Message::Binary(v) => tokio_tungstenite::tungstenite::Message::Binary(v),
                Message::Text(v) => {
                    tokio_tungstenite::tungstenite::Message::Text(v.as_str().into())
                }
                Message::Ping(v) => tokio_tungstenite::tungstenite::Message::Ping(v),
                Message::Pong(v) => tokio_tungstenite::tungstenite::Message::Pong(v),
                Message::Close(_) => break,
            };
            if uw.send(out).await.is_err() {
                break;
            }
        }
    };
    let b = async {
        while let Some(Ok(message)) = ur.next().await {
            let out = match message {
                tokio_tungstenite::tungstenite::Message::Binary(v) => Message::Binary(v),
                tokio_tungstenite::tungstenite::Message::Text(v) => {
                    Message::Text(v.as_str().into())
                }
                tokio_tungstenite::tungstenite::Message::Ping(v) => Message::Ping(v),
                tokio_tungstenite::tungstenite::Message::Pong(v) => Message::Pong(v),
                tokio_tungstenite::tungstenite::Message::Close(_) => break,
                tokio_tungstenite::tungstenite::Message::Frame(_) => continue,
            };
            if bw.send(out).await.is_err() {
                break;
            }
        }
    };
    tokio::select! {_=a=>{},_=b=>{}}
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::testing::{Daemon, Siblings};
    use crate::jsonrpc::testing::{serve, serve_echo};

    /// A config whose remote-control daemon lives in a throwaway directory,
    /// with the admin token already written — the state a running daemon
    /// leaves behind.
    ///
    /// Expressed through the shared fake-sibling adapter since #35: which file
    /// the credential goes in is the *daemon's* fact, not this suite's.
    fn fixture(dir: &tempfile::TempDir) -> Config {
        let cfg = Config::for_tests(dir.path(), None);
        Siblings::new(&cfg).credential(&cfg, Daemon::RemoteControl);
        cfg
    }

    type Requests = std::sync::Arc<std::sync::Mutex<Vec<Value>>>;

    /// A daemon that records every request and answers by method — for the
    /// routes, whose subject is *which calls were made* as much as what came
    /// back. An empty recording is an assertion in its own right: the
    /// allowlist's whole job is that a refused method never reaches the far
    /// side.
    fn recording<F>(dir: &tempfile::TempDir, result: F) -> (Config, Requests)
    where
        F: Fn(&str) -> Value + Send + Sync + 'static,
    {
        let cfg = Config::for_tests(dir.path(), None);
        let seen: Requests = Default::default();
        let recorder = seen.clone();
        Siblings::new(&cfg).daemon(&cfg, Daemon::RemoteControl, move |request| {
            let method = request["method"].as_str().unwrap_or_default().to_string();
            recorder.lock().unwrap().push(request.clone());
            vec![json!({"id": request["id"], "result": result(&method)}).to_string()]
        });
        (cfg, seen)
    }

    /// The whole application with `cfg` swapped in for its own. The routes
    /// take `AppState`, and only `cfg` decides which sibling they reach — so
    /// the rest (the session store, the locks) comes from the shared harness
    /// rather than a fourth hand-written copy of that struct.
    fn app(cfg: Config) -> (crate::routes::testkit::Harness, crate::routes::AppState) {
        let harness = crate::routes::testkit::harness();
        let mut state = harness.state.clone();
        state.cfg = std::sync::Arc::new(cfg);
        (harness, state)
    }

    /// **The one wire change in the migration.** This client used to omit
    /// `"jsonrpc"` entirely; it now sends it, and the daemon must not care.
    /// It does not: `local.rs`'s `Request` is a plain serde struct with no
    /// `deny_unknown_fields`, so the extra key is dropped. Everything the
    /// daemon *does* read is asserted here unchanged — `auth` stays a
    /// top-level sibling of `params`, trimmed of the newline the daemon's own
    /// `writeln!` leaves on the token file.
    #[tokio::test]
    async fn a_call_now_sends_the_protocol_version_and_nothing_else_moved() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);
        serve_echo(&cfg.remote_sock);
        let seen = call(&cfg, "machine.list", json!({"scope": "all"}))
            .await
            .unwrap();
        assert_eq!(seen["jsonrpc"], "2.0");
        assert_eq!(seen["method"], "machine.list");
        assert_eq!(seen["params"], json!({"scope": "all"}));
        assert_eq!(seen["auth"], "adm1n-t0ken");
        assert!(seen["id"].is_number(), "the daemon echoes the id: {seen}");
    }

    /// **Latent bug 1, fixed by the migration.** The old client read exactly
    /// one line and treated it as the response, so anything ahead of the
    /// reply became the answer — `result` on a notification is `null`, which
    /// a caller reads as "no machines" rather than as a failure.
    #[tokio::test]
    async fn a_notification_ahead_of_the_response_is_not_mistaken_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);
        serve(&cfg.remote_sock, |request| {
            vec![
                json!({"jsonrpc": "2.0", "method": "shell.output", "params": {}}).to_string(),
                json!({"id": request["id"], "result": {"machines": [{"name": "nas"}]}}).to_string(),
            ]
        });
        let value = call(&cfg, "machine.list", json!({})).await.unwrap();
        assert_eq!(value["machines"][0]["name"], "nas");
    }

    /// **Latent bug 2, fixed by the migration.** `value.get("error")` is
    /// `Some(Null)` for a response carrying `"error": null`, so the old client
    /// failed such a call with the message "remote-control daemon error" —
    /// which names no cause because there was none.
    #[tokio::test]
    async fn a_null_error_beside_a_result_is_a_success() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);
        serve(&cfg.remote_sock, |request| {
            vec![json!({"id": request["id"], "error": null, "result": {"revoked": 2}}).to_string()]
        });
        assert_eq!(revoke_agent(&cfg, "ws-1", "ops").await.unwrap(), 2);
    }

    /// This daemon's error objects carry a message and **no code**
    /// (`local.rs` builds `{"error":{"message":…}}`), so a refusal is
    /// `code: 0` and the message is the whole signal. It must still be a
    /// refusal — a 400 naming the reason — and not the 500 every failure
    /// collapsed into before #29.
    #[tokio::test]
    async fn a_codeless_refusal_is_still_a_refusal() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);
        serve(&cfg.remote_sock, |request| {
            vec![json!({"id": request["id"],
                        "error": {"message": "unknown administrator method nope"}})
            .to_string()]
        });
        match call(&cfg, "nope", json!({})).await {
            Err(RpcError::Rpc {
                code: 0,
                ref message,
            }) => {
                assert!(message.contains("unknown administrator method"));
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// Both halves of "the daemon is not running" report the same way, which
    /// is what makes the route a 503 rather than a 500: no socket, and no
    /// admin token. The token check is the older of the two — the daemon
    /// writes that file early at every startup, so its absence has always
    /// meant the daemon never got there — and it survives the migration as a
    /// filesystem read *before* the call, mapped onto the shared vocabulary.
    #[tokio::test]
    async fn a_daemon_that_is_not_running_is_unavailable_either_way() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);
        match call(&cfg, "info", json!({})).await {
            Err(RpcError::Unavailable) => {}
            other => panic!("expected unavailable for a dead socket, got {other:?}"),
        }
        serve_echo(&cfg.remote_sock);
        std::fs::remove_file(&cfg.remote_admin_token).unwrap();
        match call(&cfg, "info", json!({})).await {
            Err(RpcError::Unavailable) => {}
            other => panic!("expected unavailable for a missing token, got {other:?}"),
        }
    }

    /// The four modes reach the browser as four statuses, under this
    /// daemon's own name and code prefix. Before #29 all four were
    /// `ApiError::internal` — "remote control: …", HTTP 500 — so a daemon
    /// that is simply not installed and a call the daemon refused were
    /// indistinguishable to the UI.
    #[test]
    fn the_four_failure_modes_map_onto_four_statuses() {
        let rendered = |e: RpcError| format!("{:?}", api_error(e));
        let unavailable = rendered(RpcError::Unavailable);
        assert!(unavailable.contains("503"), "{unavailable}");
        assert!(
            unavailable.contains("remote_control_unavailable"),
            "{unavailable}"
        );
        assert!(
            unavailable.contains("remote-control daemon"),
            "{unavailable}"
        );
        assert!(rendered(RpcError::Timeout).contains("504"));
        assert!(rendered(RpcError::Protocol("half a line".into())).contains("502"));
        let refused = rendered(RpcError::Rpc {
            code: 0,
            message: "machine 'nas' does not exist".into(),
        });
        assert!(refused.contains("400"), "{refused}");
        assert!(refused.contains("does not exist"), "{refused}");
        // Never the task daemon's identity: one client, three daemons, and
        // the caller is the only one that knows which it dialled.
        assert!(!refused.contains("taskd"), "{refused}");
    }

    /// The push-install is the only method whose budget is raised, and the
    /// reason is that the daemon is not computing an answer but driving ssh
    /// on another host. A regression to the shared default would not fail any
    /// other test — it would just start timing out real installs — so the
    /// number is pinned here.
    #[test]
    fn the_push_install_budget_outlives_an_ssh_connect() {
        assert!(
            INSTALL_SSH_TIMEOUT >= Duration::from_secs(60),
            "an ssh push-install cannot finish inside {INSTALL_SSH_TIMEOUT:?}"
        );
    }

    #[test]
    fn arch_normalization_accepts_uname_aliases() {
        let unix = "aciddog-remote-control";
        assert_eq!(normalize_arch("x86_64"), Some(("x86_64", unix)));
        assert_eq!(normalize_arch("amd64"), Some(("x86_64", unix)));
        assert_eq!(normalize_arch("aarch64"), Some(("aarch64", unix)));
        assert_eq!(normalize_arch("arm64"), Some(("aarch64", unix)));
        assert_eq!(normalize_arch(" aarch64\n"), Some(("aarch64", unix)));
        assert_eq!(
            normalize_arch("windows-x86_64"),
            Some(("windows-x86_64", "aciddog-remote-control.exe"))
        );
        assert_eq!(
            normalize_arch("windows"),
            Some(("windows-x86_64", "aciddog-remote-control.exe"))
        );
        assert_eq!(normalize_arch("riscv64"), None);
        assert_eq!(normalize_arch(""), None);
    }

    #[test]
    fn pairing_code_token_decodes_and_checks_expiry() {
        let encode = |value: &Value| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .encode(serde_json::to_vec(value).unwrap())
        };
        let now = chrono::Utc::now().timestamp();
        let valid = encode(&json!({
            "url": "ws://h/api/remote-control/connect",
            "public_key": "pk",
            "token": "the-token",
            "expires_at": now + 600,
        }));
        assert_eq!(pairing_code_token(&valid).unwrap(), "the-token");
        let expired = encode(&json!({"token": "t", "expires_at": now - 1}));
        assert!(pairing_code_token(&expired).is_err());
        assert!(pairing_code_token("not-base64-json!!").is_err());
        assert!(pairing_code_token("").is_err());
    }

    /* ------------------- the admin surface and its routes (#35) ---------- */

    /// The allowlist is a security boundary, not a convenience: `/api/remote-
    /// control/call` is a *generic* proxy into a daemon that can add machines
    /// and run commands on them, so what is missing from this list matters
    /// more than what is on it. Two families are deliberately absent, and
    /// each has its own reason:
    ///
    /// - `session.*` mints and revokes agent capabilities. Those are issued
    ///   from an agent definition's declared grants (`issue` above) and never
    ///   at a caller's request, or a granted meta agent could mint itself a
    ///   remote it was not given.
    /// - `endpoint.install_ssh` takes an ssh **password**. It has a route of
    ///   its own for exactly that reason (see `install_ssh`), and admitting
    ///   it here would put the password on the generic surface the day
    ///   somebody logs request bodies.
    #[test]
    fn the_allowlist_admits_no_capability_minting_and_no_password_bearing_method() {
        for forbidden in [
            "session.issue",
            "session.revoke",
            "session.revoke_agent",
            "endpoint.install_ssh",
        ] {
            assert!(
                !ADMIN_METHODS.contains(&forbidden),
                "{forbidden} is reachable through the generic proxy"
            );
        }
        // A wildcard or an empty entry would open the whole daemon.
        for method in ADMIN_METHODS {
            assert!(!method.is_empty() && !method.contains('*'), "{method}");
        }
    }

    /// …and the handler enforces it *before* dialling. The recording daemon
    /// is the assertion: a refused method that still reached the far side
    /// would be a 400 the operator sees and an action the daemon took.
    #[tokio::test]
    async fn a_method_outside_the_allowlist_is_refused_without_dialling() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, seen) = recording(&dir, |_| json!({"machines": []}));
        let (_harness, state) = app(cfg);

        let refused = admin_call(
            AuthUser(crate::auth::Caller::User),
            State(state.clone()),
            Json(AdminReq {
                method: "endpoint.install_ssh".into(),
                params: json!({"password": "hunter2"}),
            }),
        )
        .await
        .expect_err("the proxy is an allowlist");
        assert_eq!(
            refused.into_response().status(),
            StatusCode::BAD_REQUEST,
            "an unsupported method is the caller's mistake, not an outage"
        );
        assert!(
            seen.lock().unwrap().is_empty(),
            "a refused method still reached the daemon: {:?}",
            seen.lock().unwrap()
        );

        // An allowed one goes through with its params untouched — the proxy
        // does not reshape, so a daemon parameter added later needs no bridge
        // change.
        let answered = admin_call(
            AuthUser(crate::auth::Caller::User),
            State(state),
            Json(AdminReq {
                method: "machine.list".into(),
                params: json!({"include_offline": true}),
            }),
        )
        .await
        .unwrap();
        assert_eq!(answered.0, json!({"machines": []}));
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0]["method"], "machine.list");
        assert_eq!(requests[0]["params"], json!({"include_offline": true}));
    }

    /// The push-install is a three-party handshake the bridge orchestrates:
    /// it mints the pairing code *with the URL the far machine can reach this
    /// bridge on*, then hands the daemon a download URL derived from the same
    /// base. Both are the tunnel URL when one is running — a code naming
    /// `127.0.0.1` is unusable from another machine, and the failure would
    /// only ever be seen on somebody else's host.
    #[tokio::test]
    async fn a_push_install_pairs_and_downloads_through_the_public_base_url() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, seen) = recording(&dir, |method| match method {
            "pair.create" => json!({"code": "PAIR-C0DE"}),
            _ => json!({"installed": true}),
        });
        // A tunnel is up, so the public base is its URL — trailing slash and
        // newline as `cloudflared-tunnel.sh` leaves them.
        std::fs::write(&cfg.tunnel_url_file, "https://tunnel.example/\n").unwrap();
        let (_harness, state) = app(cfg);

        let result = install_ssh(
            AuthUser(crate::auth::Caller::User),
            State(state),
            Json(InstallSshReq {
                host: "nas.local".into(),
                port: None,
                username: "ops".into(),
                password: "hunter2".into(),
                host_key: "ssh-ed25519 AAAA".into(),
                name: "nas".into(),
            }),
        )
        .await
        .unwrap();
        assert_eq!(result.0, json!({"installed": true}));

        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests[0]["method"], "pair.create");
        assert_eq!(
            requests[0]["params"]["url"],
            "wss://tunnel.example/api/remote-control/connect"
        );
        assert_eq!(requests[1]["method"], "endpoint.install_ssh");
        let params = &requests[1]["params"];
        assert_eq!(params["code"], "PAIR-C0DE");
        assert_eq!(
            params["download_url"],
            "https://tunnel.example/api/remote-control/endpoint-binary"
        );
        // The default the form omits, applied by the bridge rather than the
        // daemon — the two do not share a default.
        assert_eq!(params["port"], 22);
        assert_eq!(params["host"], "nas.local");
        assert_eq!(params["username"], "ops");
        assert_eq!(params["host_key"], "ssh-ed25519 AAAA");
        // The password travels here and only here (see the allowlist test).
        assert_eq!(params["password"], "hunter2");
    }

    /// With no tunnel the bind address stands in, which is right on a LAN
    /// bind and is why this is a fallback rather than a failure.
    #[tokio::test]
    async fn a_push_install_falls_back_to_the_bind_address() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, seen) = recording(&dir, |method| match method {
            "pair.create" => json!({"code": "c"}),
            _ => json!({}),
        });
        let addr = cfg.addr.clone();
        assert!(!cfg.tunnel_url_file.exists());
        let (_harness, state) = app(cfg);

        let _ = install_ssh(
            AuthUser(crate::auth::Caller::User),
            State(state),
            Json(InstallSshReq {
                host: "h".into(),
                port: Some(2222),
                username: "u".into(),
                password: "p".into(),
                host_key: "k".into(),
                name: "n".into(),
            }),
        )
        .await
        .unwrap();

        let requests = seen.lock().unwrap().clone();
        assert_eq!(
            requests[0]["params"]["url"],
            format!("ws://{addr}/api/remote-control/connect")
        );
        assert_eq!(
            requests[1]["params"]["download_url"],
            format!("http://{addr}/api/remote-control/endpoint-binary")
        );
        assert_eq!(requests[1]["params"]["port"], 2222);
    }

    /// Grant validation is a *save-time* check on workspace.wcl, so its whole
    /// value is refusing what would fail silently later: a machine name that
    /// does not exist (the instance would spawn with a capability naming
    /// nothing) and a block pattern that is not a regex (the daemon would
    /// reject or, worse, ignore it).
    #[tokio::test]
    async fn grant_validation_refuses_unknown_machines_and_broken_patterns() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, seen) = recording(&dir, |_| json!({"machines": [{"name": "nas"}]}));

        let grant = |machine: &str, blocked: Value| -> RemoteGrant {
            serde_json::from_value(json!({"machine": machine, "blocked_commands": blocked}))
                .unwrap()
        };

        validate_grants(&cfg, &[grant("nas", json!(["^rm "]))])
            .await
            .unwrap();

        let error = validate_grants(&cfg, &[grant("desktop", json!([]))])
            .await
            .expect_err("no such machine");
        assert!(format!("{error:#}").contains("desktop"), "{error:#}");

        let error = validate_grants(&cfg, &[grant("nas", json!(["*bad("]))])
            .await
            .expect_err("not a regex");
        assert!(format!("{error:#}").contains("block regex"), "{error:#}");

        assert_eq!(seen.lock().unwrap().len(), 3, "one machine.list per call");
    }

    /// A definition with no remote grants must not dial: this runs on every
    /// agent spawn and every definition save, and a remote-control daemon
    /// that is simply not installed would otherwise fail both installation-
    /// wide. The fake proves it by not existing — a call would be an error.
    #[tokio::test]
    async fn nothing_is_dialled_for_a_definition_with_no_remotes() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_tests(dir.path(), None);
        let def: AgentDef =
            serde_json::from_value(json!({"name": "ops", "harness": "claude"})).unwrap();
        assert_eq!(issue(&cfg, "ws-1", &def, None).await.unwrap(), None);
        validate_grants(&cfg, &[]).await.unwrap();
    }

    /// The grants go over the wire **as declared**: the daemon reads the same
    /// `machine`/`blocked_commands` shape workspace.wcl writes, so the
    /// wrapper reshapes nothing and the instance id rides beside them (it is
    /// what makes a revoke able to disarm one instance rather than the
    /// definition).
    #[tokio::test]
    async fn issuing_a_remote_capability_sends_the_declared_grants() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, seen) = recording(&dir, |_| json!({"token": "rc-t0ken"}));
        let def: AgentDef = serde_json::from_value(json!({
            "name": "ops", "harness": "claude",
            "remotes": [{"machine": "nas", "blocked_commands": ["^shutdown"]}],
        }))
        .unwrap();

        assert_eq!(
            issue(&cfg, "ws-1", &def, Some("inst-7".into()))
                .await
                .unwrap(),
            Some("rc-t0ken".to_string())
        );
        let request = seen.lock().unwrap()[0].clone();
        assert_eq!(request["method"], "session.issue");
        assert_eq!(request["params"]["workspace"], "ws-1");
        assert_eq!(request["params"]["agent"], "ops");
        assert_eq!(request["params"]["instance"], "inst-7");
        assert_eq!(request["params"]["grants"][0]["machine"], "nas");
        assert_eq!(
            request["params"]["grants"][0]["blocked_commands"][0],
            "^shutdown"
        );

        // …and a single revoke names the token, not the agent.
        revoke(&cfg, "rc-t0ken").await.unwrap();
        let request = seen.lock().unwrap()[1].clone();
        assert_eq!(request["method"], "session.revoke");
        assert_eq!(request["params"], json!({"token": "rc-t0ken"}));
    }

    #[test]
    fn pairing_ws_url_follows_the_base_scheme() {
        assert_eq!(
            pairing_ws_url("https://forge.example"),
            "wss://forge.example/api/remote-control/connect"
        );
        assert_eq!(
            pairing_ws_url("http://127.0.0.1:8787"),
            "ws://127.0.0.1:8787/api/remote-control/connect"
        );
    }
}
