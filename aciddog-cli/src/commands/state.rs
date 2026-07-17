use anyhow::{Context, Result};
use futures::{SinkExt, StreamExt};
use serde_json::{Value, json};

use crate::cli::WsOpt;
use crate::client::Ctx;
use crate::commands::emit;

pub async fn info(ctx: &Ctx) -> Result<()> {
    let v = ctx.client.get("/api/bridge/info", &[]).await?;
    emit(ctx, &v);
    Ok(())
}

pub async fn health(ctx: &Ctx) -> Result<()> {
    let v = ctx.client.get("/api/health", &[]).await?;
    emit(ctx, &v);
    Ok(())
}

/// Full snapshot, optionally filtered client-side to one workspace.
pub async fn state(ctx: &Ctx, ws: &WsOpt) -> Result<()> {
    let mut v = ctx.client.get("/api/state", &[]).await?;
    if ws.workspace.is_some() {
        let id = crate::commands::resolve_ws(ctx, &ws.workspace).await?;
        filter_snapshot(&mut v, &id);
    }
    emit(ctx, &v);
    Ok(())
}

/// Keep only the given workspace and its tabs/panes in a state snapshot.
fn filter_snapshot(v: &mut Value, id: &str) {
    let keep_ws = |w: &Value| w.get("id").and_then(|x| x.as_str()) == Some(id);
    let keep_child = |w: &Value| w.get("workspace_id").and_then(|x| x.as_str()) == Some(id);
    for (key, keep) in [
        ("workspaces", &keep_ws as &dyn Fn(&Value) -> bool),
        ("tabs", &keep_child),
        ("panes", &keep_child),
    ] {
        if let Some(arr) = v.get_mut(key).and_then(|x| x.as_array_mut()) {
            arr.retain(|item| keep(item));
        }
    }
}

/// Stream bus events as NDJSON `{topic, data}` lines. WebSocket by default
/// (Cloudflare quick tunnels buffer GET streams); --sse uses /api/events.
pub async fn events(ctx: &Ctx, topics: Option<&str>, sse: bool) -> Result<()> {
    let wanted: Option<Vec<String>> = topics.map(|t| {
        t.split(',')
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect()
    });
    if sse {
        return events_sse(ctx, wanted.as_deref()).await;
    }

    let url = ctx.client.ws_url("/api/ws");
    let (mut ws, _resp) = tokio_tungstenite::connect_async(&url)
        .await
        .with_context(|| format!("websocket connect failed: {url}"))?;
    if let Some(list) = &wanted {
        let sub = json!({"type": "subscribe", "topics": list});
        ws.send(tokio_tungstenite::tungstenite::Message::Text(
            sub.to_string().into(),
        ))
        .await?;
    }
    while let Some(msg) = ws.next().await {
        let msg = msg?;
        if let tokio_tungstenite::tungstenite::Message::Text(text) = msg {
            let Ok(v) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            match v.get("type").and_then(|t| t.as_str()) {
                Some("event") => {
                    println!(
                        "{}",
                        json!({"topic": v.get("topic"), "data": v.get("data")})
                    );
                }
                Some("lagged") => eprintln!("aciddog: warning: event stream lagged"),
                _ => {}
            }
        }
    }
    Ok(())
}

async fn events_sse(ctx: &Ctx, wanted: Option<&[String]>) -> Result<()> {
    let resp = ctx.client.get_stream("/api/events").await?;
    let mut stream = resp.bytes_stream();
    let mut buf = String::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        buf.push_str(&String::from_utf8_lossy(&chunk));
        // SSE frames are blank-line separated; `data:` lines carry the JSON.
        while let Some(idx) = buf.find("\n\n") {
            let frame = buf[..idx].to_string();
            buf.drain(..idx + 2);
            let data: String = frame
                .lines()
                .filter_map(|l| l.strip_prefix("data:"))
                .map(|l| l.trim_start())
                .collect::<Vec<_>>()
                .join("\n");
            if data.is_empty() {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(&data) else {
                continue;
            };
            let topic = v.get("topic").and_then(|t| t.as_str()).unwrap_or("");
            if wanted.is_none_or(|w| w.iter().any(|t| t == topic)) {
                println!("{v}");
            }
        }
    }
    Ok(())
}
