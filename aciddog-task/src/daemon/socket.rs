use std::sync::Arc;

use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::Mutex;

use super::Shared;
use super::rpc;

pub async fn serve(listener: UnixListener, shared: Shared) {
    while let Ok((stream, _)) = listener.accept().await {
        let shared = shared.clone();
        tokio::spawn(async move {
            let _ = handle_client(stream, shared).await;
        });
    }
}

async fn handle_client(stream: UnixStream, shared: Shared) -> std::io::Result<()> {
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
                rpc::RpcError {
                    code: -32700,
                    message: format!("parse error: {e}"),
                },
            ),
            Ok(req) => {
                let params = req.params.unwrap_or(Value::Object(Default::default()));
                if req.method == "subscribe" {
                    if !subscribed {
                        subscribed = true;
                        spawn_subscription(Arc::clone(&writer), &shared);
                    }
                    let seq = shared.read(|s| s.seq());
                    rpc::response_ok(req.id, serde_json::json!({"subscribed": true, "seq": seq}))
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

/// Forward store change events to a subscribed client until it disconnects.
/// Clients that observe a seq gap (broadcast lag) should resync via board.get.
fn spawn_subscription(writer: Arc<Mutex<tokio::net::unix::OwnedWriteHalf>>, shared: &Shared) {
    let mut events = shared.events.subscribe();
    tokio::spawn(async move {
        loop {
            match events.recv().await {
                Ok(event) => {
                    let note = rpc::notification(
                        "event",
                        serde_json::to_value(&event).unwrap_or(Value::Null),
                    );
                    if write_line(&writer, &note).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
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
