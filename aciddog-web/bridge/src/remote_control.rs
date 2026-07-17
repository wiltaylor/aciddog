use anyhow::{Context, Result};
use axum::{
    extract::{
        ws::{Message, WebSocket, WebSocketUpgrade},
        State,
    },
    response::Response,
    Json,
};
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
    let auth = tokio::fs::read_to_string(&cfg.remote_admin_token)
        .await
        .with_context(|| format!("read {}", cfg.remote_admin_token.display()))?;
    raw_call(cfg, auth.trim(), method, params).await
}

/// Capability-authenticated call (an issued session token).
pub(crate) async fn call_token(
    cfg: &Config,
    token: &str,
    method: &str,
    params: Value,
) -> Result<Value> {
    raw_call(cfg, token, method, params).await
}

/// Self-issue a capability for one machine (the test runner's exec channel
/// into an ephemeral environment).
pub(crate) async fn issue_machine_token(
    cfg: &Config,
    workspace: &str,
    agent: &str,
    instance: &str,
    machine: &str,
) -> Result<String> {
    let value = call(
        cfg,
        "session.issue",
        json!({
            "workspace": workspace,
            "agent": agent,
            "instance": instance,
            "grants": [{"machine": machine}],
        }),
    )
    .await?;
    value["token"]
        .as_str()
        .map(str::to_owned)
        .context("session.issue returned no token")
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
pub async fn revoke_agent(cfg: &Config, workspace: &str, agent: &str) -> Result<()> {
    call(
        cfg,
        "session.revoke_agent",
        json!({"workspace":workspace,"agent":agent}),
    )
    .await?;
    Ok(())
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
