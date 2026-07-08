//! A stub herdr socket server for exercising the bridge without a real herdr.
//!
//!   cargo run --bin mockherdr -- /tmp/mock-herdr.sock
//!
//! Speaks just enough of the NDJSON API: ping, workspace/tab/pane/agent list,
//! pane.read, and events.subscribe (replays a couple of created events, then
//! emits a focus event every few seconds so live updates are visible).

use std::path::PathBuf;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;

#[tokio::main]
async fn main() {
    let path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp/mock-herdr.sock"));
    let _ = std::fs::remove_file(&path);
    let listener = UnixListener::bind(&path).expect("bind mock socket");
    eprintln!("mockherdr listening at {}", path.display());

    loop {
        let (stream, _) = listener.accept().await.expect("accept");
        tokio::spawn(handle(stream));
    }
}

async fn handle(stream: tokio::net::UnixStream) {
    let (read_half, mut write_half) = stream.into_split();
    let mut lines = BufReader::new(read_half).lines();

    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => continue,
        };
        let id = req.get("id").cloned().unwrap_or(json!("0"));
        let method = req.get("method").and_then(Value::as_str).unwrap_or("");

        if method == "events.subscribe" {
            // Replay two "created" events, then stream a focus event on a timer.
            for ev in [
                json!({"data": {"type":"workspace_created","workspace": ws("wMOCK1","alpha",2,1)}, "event":"workspace_created"}),
                json!({"data": {"type":"pane_created","pane": pane("wMOCK1:p1","alpha")}, "event":"pane_created"}),
            ] {
                if send(&mut write_half, &ev).await.is_err() {
                    return;
                }
            }
            let _ = send(
                &mut write_half,
                &json!({"id": id, "result": {"type":"subscription_started"}}),
            )
            .await;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                let ev = json!({"data": {"type":"pane_focused","pane_id":"wMOCK1:p1","workspace_id":"wMOCK1"}, "event":"pane_focused"});
                if send(&mut write_half, &ev).await.is_err() {
                    return;
                }
            }
        }

        let result = respond(method);
        let frame = match result {
            Some(r) => json!({ "id": id, "result": r }),
            None => {
                json!({ "id": id, "error": {"code":"unknown","message": format!("mock has no {method}")} })
            }
        };
        if send(&mut write_half, &frame).await.is_err() {
            return;
        }
    }
}

fn respond(method: &str) -> Option<Value> {
    match method {
        "ping" => Some(json!({"type":"pong","version":"mock","protocol":14})),
        "workspace.list" => Some(json!({"type":"workspace_list","workspaces":[
            ws("wMOCK1","alpha",2,1), ws("wMOCK2","beta",1,1)
        ]})),
        "tab.list" => Some(json!({"type":"tab_list","tabs":[
            {"tab_id":"wMOCK1:t1","workspace_id":"wMOCK1","number":1,"label":"1","focused":true,"pane_count":2,"agent_status":"working"}
        ]})),
        "pane.list" => Some(json!({"type":"pane_list","panes":[
            pane("wMOCK1:p1","alpha"), pane("wMOCK1:p2","alpha")
        ]})),
        "agent.list" => Some(json!({"type":"agent_list","agents":[
            {"terminal_id":"term_mock","agent":"claude","agent_status":"working","workspace_id":"wMOCK1","tab_id":"wMOCK1:t1","pane_id":"wMOCK1:p1","focused":true,"cwd":"/tmp/alpha","revision":0}
        ]})),
        "pane.read" => Some(json!({"type":"pane_read","read":{
            "pane_id":"wMOCK1:p1","source":"recent","format":"text",
            "text":"$ echo hello from mockherdr\nhello from mockherdr\n$ ",
            "revision":0,"truncated":false
        }})),
        _ => None,
    }
}

fn ws(id: &str, label: &str, panes: u32, tabs: u32) -> Value {
    json!({
        "workspace_id": id, "number": 1, "label": label, "focused": id == "wMOCK1",
        "pane_count": panes, "tab_count": tabs,
        "active_tab_id": format!("{id}:t1"), "agent_status": "working"
    })
}

fn pane(id: &str, ws: &str) -> Value {
    json!({
        "pane_id": id, "terminal_id": format!("term_{id}"),
        "workspace_id": id.split(':').next().unwrap_or(ws),
        "tab_id": format!("{}:t1", id.split(':').next().unwrap_or(ws)),
        "focused": id.ends_with("p1"), "cwd": "/tmp/alpha",
        "agent": "claude", "agent_status": "working", "revision": 0
    })
}

async fn send(w: &mut tokio::net::unix::OwnedWriteHalf, v: &Value) -> std::io::Result<()> {
    let mut line = serde_json::to_vec(v).unwrap();
    line.push(b'\n');
    w.write_all(&line).await
}
