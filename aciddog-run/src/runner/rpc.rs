use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::session::SessionShared;
use super::state::{AgentState, StateSignal};

// The wire "jsonrpc" version field is accepted and ignored (serde skips
// unknown keys); we don't validate it.
#[derive(Debug, Deserialize)]
pub struct Request {
    pub id: Option<Value>,
    pub method: String,
    pub params: Option<Value>,
}

#[derive(Debug, Serialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl RpcError {
    pub fn method_not_found(method: &str) -> Self {
        RpcError {
            code: -32601,
            message: format!("method not found: {method}"),
        }
    }
    pub fn invalid_params(msg: impl Into<String>) -> Self {
        RpcError {
            code: -32602,
            message: msg.into(),
        }
    }
    pub fn internal(msg: impl Into<String>) -> Self {
        RpcError {
            code: -32603,
            message: msg.into(),
        }
    }
}

pub fn response_ok(id: Option<Value>, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

pub fn response_err(id: Option<Value>, err: RpcError) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": err.code, "message": err.message}})
}

pub fn notification(method: &str, params: Value) -> Value {
    json!({"jsonrpc": "2.0", "method": method, "params": params})
}

/// Dispatch a request. `state.subscribe` is intercepted by the socket loop
/// (it owns the per-client subscription); everything else lands here.
pub async fn dispatch(
    shared: &SessionShared,
    method: &str,
    params: Value,
) -> Result<Value, RpcError> {
    match method {
        "session.info" => {
            let state = shared.state_rx.borrow().clone();
            let mut info = serde_json::to_value(shared.meta.as_ref())
                .map_err(|e| RpcError::internal(e.to_string()))?;
            let (rows, cols) = {
                let mut emu = shared.emu.lock().unwrap();
                let snap = emu.snapshot(0, false);
                (snap.rows, snap.cols)
            };
            info["size"] = json!({"rows": rows, "cols": cols});
            info["state"] = json!(state.state);
            info["attachments"] = json!(shared.attachments.count());
            Ok(info)
        }
        "screen.get" => {
            let with_cells = params.get("format").and_then(Value::as_str) == Some("cells");
            let scrollback = params
                .get("scrollback")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize;
            let snap = shared.emu.lock().unwrap().snapshot(scrollback, with_cells);
            serde_json::to_value(&snap).map_err(|e| RpcError::internal(e.to_string()))
        }
        "scrollback.get" => {
            let lines = params.get("lines").and_then(Value::as_u64).unwrap_or(200) as usize;
            let offset = params.get("offset").and_then(Value::as_u64).unwrap_or(0) as usize;
            if lines > 100_000 {
                return Err(RpcError::invalid_params("lines must be <= 100000"));
            }
            let (lines, total) = shared.emu.lock().unwrap().scrollback_lines(lines, offset);
            Ok(json!({"lines": lines, "total_available": total}))
        }
        "keys.send" => super::keys::handle_send(shared, params).await,
        "terminal.input" => {
            use base64::Engine as _;
            use std::io::Write as _;
            let data = params
                .get("data")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("terminal.input needs base64 'data'"))?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|e| RpcError::invalid_params(format!("invalid base64 input: {e}")))?;
            {
                let mut writer = shared.pty_writer.lock().unwrap();
                writer
                    .write_all(&bytes)
                    .and_then(|_| writer.flush())
                    .map_err(|e| RpcError::internal(format!("pty write failed: {e}")))?;
            }
            let _ = shared
                .signals_tx
                .send(StateSignal::Input { user: true })
                .await;
            Ok(json!({"written": bytes.len()}))
        }
        "state.get" => {
            let snap = shared.state_rx.borrow().clone();
            serde_json::to_value(&snap).map_err(|e| RpcError::internal(e.to_string()))
        }
        // The user says they've dealt with the login. Nothing else can move a
        // latched `auth` state: the harness reports itself idle regardless.
        "state.clear_auth" => {
            let _ = shared.signals_tx.send(StateSignal::ClearAuth).await;
            Ok(json!({"cleared": true}))
        }
        "hook.event" => {
            let event = params
                .get("event")
                .and_then(Value::as_str)
                .ok_or_else(|| RpcError::invalid_params("hook.event needs 'event'"))?;
            let payload = params.get("payload").cloned().unwrap_or(Value::Null);
            // Claude hook payloads carry the harness's own session id;
            // remember the first one (taskbridge attaches it to the task).
            if let Some(id) = payload.get("session_id").and_then(Value::as_str)
                && !id.is_empty()
                && let Ok(mut slot) = shared.native_session.lock()
                && slot.is_none()
            {
                *slot = Some(id.to_string());
            }
            if let Some(signal) = shared.adapter.map_hook_event(event, &payload) {
                shared
                    .signals_tx
                    .send(signal)
                    .await
                    .map_err(|e| RpcError::internal(e.to_string()))?;
            }
            Ok(json!({"ok": true}))
        }
        "state.report" => {
            let source = params
                .get("source")
                .and_then(Value::as_str)
                .unwrap_or("hook:unknown")
                .to_string();
            let event = params
                .get("event")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let source = match &event {
                Some(e) => format!("{source}:{e}"),
                None => source,
            };
            let signal = if let Some(delta) = params.get("subagent_delta").and_then(Value::as_i64) {
                StateSignal::SubagentDelta { source, delta }
            } else {
                let proposed = params
                    .get("state")
                    .and_then(Value::as_str)
                    .and_then(|s| serde_json::from_value::<AgentState>(json!(s)).ok())
                    .ok_or_else(|| {
                        RpcError::invalid_params("state.report needs 'state' or 'subagent_delta'")
                    })?;
                StateSignal::Proposal {
                    source,
                    proposed,
                    detail: params.get("detail").cloned(),
                }
            };
            shared
                .signals_tx
                .send(signal)
                .await
                .map_err(|e| RpcError::internal(e.to_string()))?;
            Ok(json!({"ok": true}))
        }
        _ => Err(RpcError::method_not_found(method)),
    }
}
