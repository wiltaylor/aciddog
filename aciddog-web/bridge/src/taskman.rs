//! Task manager routes backed by the `aciddog-task` daemon's unix socket
//! (newline-delimited JSON-RPC 2.0). Requests use a short-lived connection
//! per call; a long-lived subscriber task re-publishes daemon change events
//! on the forge event bus as `task_changed` so the UI refetches live.
//! The daemon may simply not be running — that's a clean 503
//! (`taskd_unavailable`) and the UI shows an offline hint.

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::Json;
use forge_server::EventBus;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::watch;

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::routes::AppState;

/// Where the aciddog-task daemon listens. `HERDR_WEB_TASKD_SOCK` overrides;
/// otherwise mirrors `aciddog-task/src/dirs.rs`: `$ACIDDOG_TASK_SOCKET`, else
/// `$ACIDDOG_TASK_RUNTIME_DIR`, else `$XDG_RUNTIME_DIR/aciddog-task`, else
/// `/tmp/aciddog-task-<uid>` — joined with `daemon.sock`.
pub fn socket_path() -> PathBuf {
    for var in ["HERDR_WEB_TASKD_SOCK", "ACIDDOG_TASK_SOCKET"] {
        if let Some(p) = std::env::var_os(var).filter(|v| !v.is_empty()) {
            return PathBuf::from(p);
        }
    }
    let dir =
        if let Some(d) = std::env::var_os("ACIDDOG_TASK_RUNTIME_DIR").filter(|v| !v.is_empty()) {
            PathBuf::from(d)
        } else {
            match std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
                Some(d) => PathBuf::from(d).join("aciddog-task"),
                None => PathBuf::from(format!("/tmp/aciddog-task-{}", unsafe { libc::getuid() })),
            }
        };
    dir.join("daemon.sock")
}

#[derive(Debug)]
pub enum TaskdError {
    /// Daemon not running / socket refused.
    Unavailable,
    Timeout,
    Protocol(String),
    /// The daemon rejected the request (validation, transition rules, …).
    Rpc {
        code: i64,
        message: String,
    },
}

const CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// One RPC over a fresh connection (unix connect is microseconds; this keeps
/// the request path free of shared mutable connection state).
pub async fn call(sock: &Path, method: &str, params: Value) -> Result<Value, TaskdError> {
    let stream = tokio::time::timeout(CONNECT_TIMEOUT, UnixStream::connect(sock))
        .await
        .map_err(|_| TaskdError::Unavailable)?
        .map_err(|_| TaskdError::Unavailable)?;
    let work = async {
        let (read_half, mut write_half) = stream.into_split();
        let request = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        write_half
            .write_all(format!("{request}\n").as_bytes())
            .await
            .map_err(|e| TaskdError::Protocol(e.to_string()))?;
        let mut lines = BufReader::new(read_half).lines();
        loop {
            let line = lines
                .next_line()
                .await
                .map_err(|e| TaskdError::Protocol(e.to_string()))?
                .ok_or_else(|| TaskdError::Protocol("daemon closed the connection".into()))?;
            let v: Value = match serde_json::from_str(&line) {
                Ok(v) => v,
                Err(_) => continue,
            };
            if v.get("id").and_then(Value::as_u64) != Some(1) {
                continue; // notification
            }
            if let Some(err) = v.get("error").filter(|e| !e.is_null()) {
                return Err(TaskdError::Rpc {
                    code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                    message: err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unknown error")
                        .to_string(),
                });
            }
            return Ok(v.get("result").cloned().unwrap_or(Value::Null));
        }
    };
    tokio::time::timeout(CALL_TIMEOUT, work)
        .await
        .map_err(|_| TaskdError::Timeout)?
}

/// Long-lived subscription: connect (forever, with capped backoff — the
/// daemon may not be installed at all), subscribe, and re-publish every
/// daemon event on the bus as `task_changed {kind, seq}`. Connect/disconnect
/// themselves publish `{kind: "daemon", available}` so open UIs flip their
/// offline hint immediately.
pub async fn subscriber(
    sock: PathBuf,
    bus: EventBus,
    available: watch::Sender<bool>,
    agent_supervisor: std::sync::Arc<tokio::sync::Notify>,
) {
    let mut delay = Duration::from_millis(100);
    loop {
        let stream = match UnixStream::connect(&sock).await {
            Ok(s) => s,
            Err(_) => {
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(5));
                continue;
            }
        };
        delay = Duration::from_millis(100);
        let (read_half, mut write_half) = stream.into_split();
        let subscribe = "{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"subscribe\",\"params\":{}}\n";
        if write_half.write_all(subscribe.as_bytes()).await.is_err() {
            continue;
        }
        tracing::info!(sock = %sock.display(), "connected to aciddog-task daemon");
        let _ = available.send(true);
        agent_supervisor.notify_one();
        bus.publish("task_changed", json!({"kind": "daemon", "available": true}));
        let mut lines = BufReader::new(read_half).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(event) = notification_event(&line) {
                if event["kind"]
                    .as_str()
                    .is_some_and(|kind| kind.starts_with("message."))
                {
                    agent_supervisor.notify_one();
                }
                bus.publish("task_changed", event);
            }
        }
        tracing::info!("aciddog-task daemon connection lost");
        let _ = available.send(false);
        bus.publish(
            "task_changed",
            json!({"kind": "daemon", "available": false}),
        );
    }
}

/// Map a daemon `event` notification line to the bus payload. The payload is
/// intentionally shrunk to `{kind, seq}` — the UI refetches by kind, so
/// there's no reason to fan whole objects out to every client.
fn notification_event(line: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.get("method").and_then(Value::as_str) != Some("event") {
        return None;
    }
    let kind = v.pointer("/params/kind").and_then(Value::as_str)?;
    Some(json!({
        "kind": kind,
        "seq": v.pointer("/params/seq").and_then(Value::as_u64),
    }))
}

/* ------------------------------- handlers ------------------------------- */

/// Copy a whitelist of fields from the request body into daemon params. The
/// daemon owns semantic validation; the whitelist keeps arbitrary fields from
/// travelling through.
fn pick(body: &Value, fields: &[&str]) -> Value {
    let mut out = serde_json::Map::new();
    for f in fields {
        if let Some(v) = body.get(*f) {
            out.insert((*f).to_string(), v.clone());
        }
    }
    Value::Object(out)
}

/// Like `pick`, plus the HTTP body's `workspace` travelling as the daemon's
/// `board` param (the bridge API speaks "workspace" consistently).
fn pick_with_board(body: &Value, fields: &[&str]) -> Value {
    let mut out = pick(body, fields);
    if let Some(ws) = body.get("workspace") {
        out["board"] = ws.clone();
    }
    out
}

async fn proxy(state: &AppState, method: &str, params: Value) -> Result<Json<Value>, ApiError> {
    Ok(Json(call(&state.cfg.taskd_sock, method, params).await?))
}

pub async fn info_handler(_auth: AuthUser, State(state): State<AppState>) -> Json<Value> {
    Json(json!({"available": *state.taskd_available.borrow()}))
}

#[derive(Deserialize)]
pub struct WorkspaceQuery {
    workspace: String,
}

pub async fn board_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<WorkspaceQuery>,
) -> Result<Json<Value>, ApiError> {
    let repos: Vec<String> = state
        .sessions
        .snapshot()
        .workspaces
        .iter()
        .find(|w| w.id == q.workspace)
        .map(|w| w.repos.iter().map(|r| r.name.clone()).collect())
        .unwrap_or_default();
    let _ = call(
        &state.cfg.taskd_sock,
        "repository.reconcile",
        json!({
            "board": q.workspace, "repositories": repos
        }),
    )
    .await;
    proxy(&state, "board.get", json!({"board": q.workspace})).await
}

/// All registered agents (each carrying its `workspace`) — the mail views
/// and per-workspace unread badges need the global list.
pub async fn agents_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    proxy(&state, "agent.list", json!({})).await
}

pub async fn defaults_get_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    proxy(&state, "defaults.get", json!({})).await
}

pub async fn defaults_set_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    if body.get("columns").is_some() {
        proxy(&state, "defaults.set", pick(&body, &["columns"])).await
    } else {
        proxy(&state, "defaults.tags.set", pick(&body, &["tags"])).await
    }
}

#[derive(Deserialize)]
pub struct IdQuery {
    id: String,
}

pub async fn task_get_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<IdQuery>,
) -> Result<Json<Value>, ApiError> {
    proxy(
        &state,
        "task.get",
        json!({"id": q.id, "with_children": true}),
    )
    .await
}

pub async fn mailboxes_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    proxy(&state, "mail.unread", json!({})).await
}

#[derive(Deserialize)]
pub struct MailboxQuery {
    /// `user` or an agent id.
    r#box: String,
}

pub async fn mailbox_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<MailboxQuery>,
) -> Result<Json<Value>, ApiError> {
    if q.r#box == "user" {
        // The user's inbox: everything addressed to the human.
        proxy(&state, "mail.list", json!({"mailbox": "user"})).await
    } else {
        // Agent view: the whole user↔agent conversation, both directions.
        proxy(&state, "mail.thread", json!({"agent": q.r#box})).await
    }
}

macro_rules! post_proxy {
    ($name:ident, $method:literal, $fields:expr) => {
        pub async fn $name(
            _auth: AuthUser,
            State(state): State<AppState>,
            Json(body): Json<Value>,
        ) -> Result<Json<Value>, ApiError> {
            proxy(&state, $method, pick(&body, $fields)).await
        }
    };
}

post_proxy!(
    task_update_handler,
    "task.update",
    &["id", "title", "description", "repository", "tags"]
);
post_proxy!(task_delete_handler, "task.delete", &["id", "recurse"]);
post_proxy!(task_move_handler, "task.move", &["id", "to"]);
post_proxy!(task_unassign_handler, "task.unassign", &["id"]);
post_proxy!(tag_update_handler, "tag.update", &["id", "name", "color"]);
post_proxy!(tag_delete_handler, "tag.delete", &["id"]);
post_proxy!(
    column_update_handler,
    "column.update",
    &["id", "name", "status", "order"]
);
post_proxy!(column_delete_handler, "column.delete", &["id"]);
post_proxy!(agent_deregister_handler, "agent.deregister", &["id"]);
post_proxy!(agent_remove_handler, "agent.remove", &["id"]);
post_proxy!(mail_ack_handler, "mail.ack", &["ids"]);

/// Web assignment launches a fresh ticket instance for ordinary definitions;
/// pinned definitions keep their stable instance and receive a durable system
/// mailbox notice instead.
pub async fn task_assign_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let id = body
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("missing task id"))?;
    let definition = body
        .get("agent")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("missing agent definition"))?;
    let current = call(
        &state.cfg.taskd_sock,
        "task.get",
        json!({"id": id, "with_children": false}),
    )
    .await?;
    let task = &current["task"];
    if !task["assignee"].is_null() {
        return Err(ApiError::bad_request(format!(
            "task {id} is already assigned"
        )));
    }
    let workspace = task["board"]
        .as_str()
        .ok_or_else(|| ApiError::internal("task response missing board"))?;
    let def = crate::routes::agent_defs(&state, workspace)?
        .into_iter()
        .find(|def| def.name == definition)
        .ok_or_else(|| ApiError::not_found(format!("agent definition {definition}")))?;
    if def.pinned {
        let names = crate::routes::agent_defs(&state, workspace)?
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        call(
            &state.cfg.taskd_sock,
            "agent.definitions.reconcile",
            json!({"workspace": workspace, "definitions": names}),
        )
        .await?;
        let pinned = crate::routes::ensure_pinned_agent(&state, workspace, &def)
            .await
            .map_err(|_| {
                ApiError::internal(format!(
                    "pinned agent '{definition}' is unavailable; ticket remains unassigned"
                ))
            })?;
        let agents = call(
            &state.cfg.taskd_sock,
            "agent.list",
            json!({"workspace": workspace}),
        )
        .await?;
        let mailbox = agents["agents"]
            .as_array()
            .and_then(|agents| {
                agents.iter().find(|agent| {
                    agent["name"].as_str() == Some(definition)
                        && agent["mailbox_status"].as_str() == Some("active")
                        && agent["run_pid"].as_u64() == Some(u64::from(pinned.pid))
                })
            })
            .and_then(|agent| agent["id"].as_str())
            .ok_or_else(|| ApiError::internal("pinned agent mailbox is not registered"))?;
        let notice = pinned_ticket_notice(id);
        call(
            &state.cfg.taskd_sock,
            "task.assign_with_notice",
            json!({"id": id, "agent": mailbox, "notice": notice}),
        )
        .await?;
        return proxy(
            &state,
            "task.get",
            json!({"id": id, "with_children": false}),
        )
        .await;
    }
    let root = state
        .sessions
        .workspace_root(workspace)
        .ok_or_else(|| ApiError::not_found(format!("workspace {workspace}")))?;
    let root = std::fs::canonicalize(root)
        .map_err(|e| ApiError::internal(format!("canonicalize workspace root: {e}")))?;
    let cwd =
        crate::gitrepo::resolve_ticket_dir(&state, &root, task["repository"].as_str(), id).await?;
    crate::routes::spawn_agent_definition(
        &state,
        workspace,
        &def,
        &cwd,
        crate::routes::AgentSpawnPurpose::Ticket(id),
    )
    .await?;
    proxy(
        &state,
        "task.get",
        json!({"id": id, "with_children": false}),
    )
    .await
}

fn pinned_ticket_notice(id: &str) -> String {
    format!(
        "You have been assigned ticket {id}. Run `aciddog-task task show {id}` now to read the full ticket. Work only on this ticket, record useful progress with `aciddog-task task log {id} \"<summary>\"`, and when complete run `aciddog-task task done {id}`. If handing it off, unassign or reassign the ticket."
    )
}

/// Workspace-scoped creations: the HTTP body says `workspace`, the daemon
/// wants `board`.
pub async fn task_create_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let params = pick_with_board(
        &body,
        &[
            "title",
            "description",
            "parent",
            "column",
            "repository",
            "tags",
        ],
    );
    proxy(&state, "task.create", params).await
}

pub async fn tag_create_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    proxy(
        &state,
        "tag.create",
        pick_with_board(&body, &["name", "color"]),
    )
    .await
}

pub async fn tag_add_defaults_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    proxy(&state, "tag.add_defaults", pick_with_board(&body, &[])).await
}

pub async fn column_create_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let params = pick_with_board(&body, &["name", "after", "status"]);
    proxy(&state, "column.create", params).await
}

/// Move a task to another workspace's board. Always attributed to the human.
pub async fn task_reassign_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick_with_board(&body, &["id"]);
    params["author"] = json!("user");
    proxy(&state, "task.reassign", params).await
}

/// Worklog entries and messages written from the web are always authored by
/// the human — the browser never speaks for an agent.
pub async fn worklog_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick(&body, &["id", "text"]);
    params["author"] = json!("user");
    proxy(&state, "task.worklog.append", params).await
}

pub async fn mail_send_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick(&body, &["to", "body", "task"]);
    params["from"] = json!("user");
    proxy(&state, "mail.send", params).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::UnixListener;

    #[test]
    fn socket_path_honours_env_overrides() {
        unsafe { std::env::set_var("HERDR_WEB_TASKD_SOCK", "/tmp/taskman-test.sock") };
        assert_eq!(socket_path(), PathBuf::from("/tmp/taskman-test.sock"));
        unsafe { std::env::remove_var("HERDR_WEB_TASKD_SOCK") };
    }

    #[test]
    fn notification_event_maps_kinds() {
        let ev = notification_event(
            r#"{"jsonrpc":"2.0","method":"event","params":{"seq":7,"kind":"task.moved","payload":{"task":{}}}}"#,
        )
        .unwrap();
        assert_eq!(ev["kind"], "task.moved");
        assert_eq!(ev["seq"], 7);
        assert!(notification_event(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#).is_none());
        assert!(notification_event("not json").is_none());
    }

    #[test]
    fn pinned_notice_explains_ticket_cli_contract() {
        let notice = pinned_ticket_notice("t-123");
        assert!(notice.contains("aciddog-task task show t-123"));
        assert!(notice.contains("aciddog-task task log t-123"));
        assert!(notice.contains("aciddog-task task done t-123"));
    }

    #[test]
    fn pick_whitelists_fields() {
        let body = json!({"title": "x", "evil": true, "column": "c-1"});
        let picked = pick(&body, &["title", "column"]);
        assert_eq!(picked, json!({"title": "x", "column": "c-1"}));
    }

    #[test]
    fn pick_with_board_maps_workspace() {
        let body = json!({"title": "x", "workspace": "ws1", "evil": true});
        let picked = pick_with_board(&body, &["title"]);
        assert_eq!(picked, json!({"title": "x", "board": "ws1"}));
        // Absent workspace stays absent — the daemon reports the missing param.
        assert_eq!(pick_with_board(&json!({}), &["title"]), json!({}));
    }

    #[tokio::test]
    async fn call_roundtrips_and_maps_errors() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("taskd.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let req: Value = serde_json::from_str(&line).unwrap();
                        let resp = match req["method"].as_str() {
                            // Interleave a notification before the response.
                            Some("board.get") => {
                                let note =
                                    "{\"jsonrpc\":\"2.0\",\"method\":\"event\",\"params\":{}}\n";
                                let _ = w.write_all(note.as_bytes()).await;
                                json!({"jsonrpc": "2.0", "id": req["id"], "result": {"columns": []}})
                            }
                            _ => json!({"jsonrpc": "2.0", "id": req["id"],
                                        "error": {"code": -32020, "message": "transition not allowed"}}),
                        };
                        let _ = w.write_all(format!("{resp}\n").as_bytes()).await;
                    }
                });
            }
        });

        let ok = call(&sock, "board.get", json!({})).await.unwrap();
        assert_eq!(ok["columns"], json!([]));
        match call(&sock, "task.move", json!({})).await {
            Err(TaskdError::Rpc { code, message }) => {
                assert_eq!(code, -32020);
                assert!(message.contains("transition"));
            }
            other => panic!("expected rpc error, got {other:?}"),
        }
        // Unbound socket → Unavailable.
        match call(&dir.path().join("nope.sock"), "x", json!({})).await {
            Err(TaskdError::Unavailable) => {}
            other => panic!("expected unavailable, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn subscriber_republishes_events() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("taskd.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let (r, mut w) = stream.into_split();
            let mut lines = BufReader::new(r).lines();
            let _ = lines.next_line().await; // subscribe request
            let _ = w
                .write_all(
                    b"{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"subscribed\":true,\"seq\":0}}\n\
                      {\"jsonrpc\":\"2.0\",\"method\":\"event\",\"params\":{\"seq\":1,\"kind\":\"task.created\",\"payload\":{}}}\n",
                )
                .await;
            // Hold the connection open briefly, then drop (disconnect event).
            tokio::time::sleep(Duration::from_millis(200)).await;
        });

        let bus = EventBus::new();
        let mut rx = bus.subscribe();
        let (tx, mut available) = watch::channel(false);
        tokio::spawn(subscriber(
            sock,
            bus,
            tx,
            std::sync::Arc::new(tokio::sync::Notify::new()),
        ));

        // Connected → available flips true and the daemon event arrives.
        tokio::time::timeout(Duration::from_secs(5), available.wait_for(|v| *v))
            .await
            .expect("available never flipped")
            .unwrap();
        let mut kinds = Vec::new();
        for _ in 0..2 {
            let ev = tokio::time::timeout(Duration::from_secs(5), rx.recv())
                .await
                .expect("no bus event")
                .unwrap();
            assert_eq!(ev.topic, "task_changed");
            let data: Value = serde_json::from_str(&ev.json).unwrap();
            kinds.push(data["kind"].as_str().unwrap_or("").to_string());
        }
        assert_eq!(
            kinds,
            vec!["daemon".to_string(), "task.created".to_string()]
        );
    }
}
