use std::sync::Arc;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;

use super::rpc;
use super::session::SessionShared;

pub async fn serve(listener: UnixListener, shared: SessionShared) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let shared = shared.clone();
                tokio::spawn(async move {
                    let _ = handle_client(stream, shared).await;
                });
            }
            Err(_) => break,
        }
    }
}

async fn handle_client(stream: UnixStream, shared: SessionShared) -> std::io::Result<()> {
    let (read_half, write_half) = stream.into_split();
    let writer = Arc::new(Mutex::new(write_half));
    let mut lines = BufReader::new(read_half).lines();
    let mut subscribed = false;

    while let Some(line) = lines.next_line().await? {
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<rpc::Request>(&line) {
            Err(e) => rpc::response_err(
                None,
                rpc::RpcError { code: -32700, message: format!("parse error: {e}") },
            ),
            Ok(req) => {
                let params = req.params.unwrap_or(Value::Object(Default::default()));
                if req.method == "state.subscribe" {
                    if !subscribed {
                        subscribed = true;
                        spawn_subscription(Arc::clone(&writer), &shared);
                    }
                    rpc::response_ok(req.id, serde_json::json!({"subscribed": true}))
                } else {
                    match rpc::dispatch(&shared, &req.method, params).await {
                        Ok(result) => rpc::response_ok(req.id, result),
                        Err(err) => rpc::response_err(req.id, err),
                    }
                }
            }
        };
        write_line(&writer, &response).await?;
    }
    Ok(())
}

/// Forward state.changed events and the final session.exited notification to
/// a subscribed client until it disconnects.
fn spawn_subscription(
    writer: Arc<Mutex<tokio::net::unix::OwnedWriteHalf>>,
    shared: &SessionShared,
) {
    let mut events = shared.events_tx.subscribe();
    let mut exited = shared.exited_rx.clone();
    tokio::spawn(async move {
        loop {
            tokio::select! {
                ev = events.recv() => {
                    match ev {
                        Ok(change) => {
                            let note = rpc::notification(
                                "state.changed",
                                serde_json::to_value(&change).unwrap_or(Value::Null),
                            );
                            if write_line(&writer, &note).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(_) => break,
                    }
                }
                changed = exited.changed() => {
                    if changed.is_err() {
                        break;
                    }
                    let code = *exited.borrow();
                    if let Some(code) = code {
                        let note = rpc::notification(
                            "session.exited",
                            serde_json::json!({"exit_code": code}),
                        );
                        let _ = write_line(&writer, &note).await;
                        break;
                    }
                }
            }
        }
    });
}

async fn write_line(
    writer: &Arc<Mutex<tokio::net::unix::OwnedWriteHalf>>,
    value: &Value,
) -> std::io::Result<()> {
    let mut buf = serde_json::to_vec(value).unwrap_or_default();
    buf.push(b'\n');
    let mut w = writer.lock().await;
    w.write_all(&buf).await
}
