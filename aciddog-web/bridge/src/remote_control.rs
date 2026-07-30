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
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::{
    auth::AuthUser,
    config::Config,
    error::ApiError,
    routes::AppState,
    workspace_store::{AgentDef, RemoteGrant},
};

async fn raw_call(cfg: &Config, auth: &str, method: &str, params: Value) -> Result<Value> {
    let stream = UnixStream::connect(&cfg.remote_sock)
        .await
        .with_context(|| {
            format!(
                "connect remote-control daemon at {}",
                cfg.remote_sock.display()
            )
        })?;
    let (read, mut write) = stream.into_split();
    write
        .write_all(
            format!(
                "{}\n",
                json!({"id":1,"method":method,"params":params,"auth":auth})
            )
            .as_bytes(),
        )
        .await?;
    let mut line = String::new();
    BufReader::new(read).read_line(&mut line).await?;
    let value: Value = serde_json::from_str(&line)?;
    if let Some(error) = value.get("error") {
        anyhow::bail!(
            "{}",
            error["message"]
                .as_str()
                .unwrap_or("remote-control daemon error")
        )
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

/// Administrator call (token from `cfg.remote_admin_token`).
async fn call(cfg: &Config, method: &str, params: Value) -> Result<Value> {
    let auth = match tokio::fs::read_to_string(&cfg.remote_admin_token).await {
        Ok(auth) => auth,
        // The daemon writes the token file early at every startup, so a
        // missing file means it isn't running at all (e.g. it FATALed at
        // boot) — say that instead of leaking a confusing file path.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => anyhow::bail!(
            "remote-control daemon is not running — check the container logs \
             for `remote-control` (its admin token has not been written)"
        ),
        Err(error) => {
            return Err(anyhow::Error::new(error)
                .context(format!("read {}", cfg.remote_admin_token.display())));
        }
    };
    raw_call(cfg, auth.trim(), method, params).await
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
        .map_err(|e| ApiError::internal(format!("remote control: {e:#}")))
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
    .map_err(|e| ApiError::internal(format!("remote control: {e:#}")))?;
    let code = pair["code"]
        .as_str()
        .ok_or_else(|| ApiError::internal("pair.create returned no code"))?;
    let result = call(
        &state.cfg,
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
    .map_err(|e| ApiError::internal(format!("remote control: {e:#}")))?;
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
