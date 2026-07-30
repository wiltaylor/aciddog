//! Task manager routes backed by the `aciddog-task` daemon's unix socket
//! (newline-delimited JSON-RPC 2.0, spoken by the shared `jsonrpc` client —
//! this module was where that client grew up). Requests use a short-lived
//! connection per call; a long-lived subscriber task re-publishes daemon
//! change events on the forge event bus as `task_changed` so the UI refetches
//! live.
//! The daemon may simply not be running — that's a clean 503
//! (`taskd_unavailable`) and the UI shows an offline hint.

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::Json;
use forge_server::EventBus;
use serde::{Deserialize, Serialize};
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

/// How a task daemon call failed. The four modes — not there / too slow /
/// spoke badly / refused the call — are the shared ones (`jsonrpc::RpcError`),
/// so this is an alias rather than a copy: `error.rs` maps the *same* type it
/// always did, and the 503/504/502/400 split is unchanged by #15. #29 hands
/// memory and remote control the same four, which is how those two stop
/// collapsing everything into a 500.
pub type TaskdError = crate::jsonrpc::RpcError;

/// One RPC to the task daemon. The daemon takes no credential, so this is the
/// bare endpoint; everything else (connect budget, call budget, NDJSON
/// framing, id matching, notification skipping) lives in `jsonrpc` and is
/// shared with the other socket siblings.
pub async fn call(sock: &Path, method: &str, params: Value) -> Result<Value, TaskdError> {
    crate::jsonrpc::Rpc::at(sock).call(method, params).await
}

/// Column automation extracted from a daemon entry event.
///
/// Serializable because a self-update drain parks pending dispatches on disk
/// and the bridge that boots after the swap replays them — the daemon emits
/// each entry event once, so anything dropped in that window is dropped for
/// good (see `selfupdate::defer_dispatch`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DispatchRequest {
    Agent {
        task: String,
        definition: String,
    },
    Script {
        task: String,
        script: String,
        column: String,
    },
    /// A card moved into a column that may be its board's done column — if it
    /// is, the instances spawned for that ticket have finished and are reaped.
    Done {
        task: String,
        board: String,
        column: String,
    },
}

/// Long-lived subscription: connect (forever, with capped backoff — the
/// daemon may not be installed at all), subscribe, and re-publish every
/// daemon event on the bus as `task_changed {kind, seq, board?}`.
/// Connect/disconnect themselves publish `{kind: "daemon", available}` so
/// open UIs flip their offline hint immediately. Events carrying a column
/// automation binding for an unassigned task are forwarded on `dispatch` —
/// the worker holding `AppState` performs the agent launch or script run.
pub async fn subscriber(
    sock: PathBuf,
    bus: EventBus,
    available: watch::Sender<bool>,
    agent_supervisor: std::sync::Arc<tokio::sync::Notify>,
    dispatch: tokio::sync::mpsc::UnboundedSender<DispatchRequest>,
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
        // The one request this connection makes, framed by the shared client
        // even though the rest of the connection is not a `call` (#15) — a
        // hand-written line is exactly how remote control ended up omitting
        // `"jsonrpc"` entirely.
        let subscribe = crate::jsonrpc::request_line(1, "subscribe", json!({}), None);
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
                if event["kind"].as_str().is_some_and(|kind| {
                    // Mail may need a worker spawned; chat lifecycle changes
                    // may need participant instances spawned or reaped.
                    kind.starts_with("message.") || kind.starts_with("chat.")
                }) {
                    agent_supervisor.notify_one();
                }
                if let Some(req) = dispatch_request(&line) {
                    let _ = dispatch.send(req);
                }
                if let Some(req) = done_request(&line) {
                    let _ = dispatch.send(req);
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
/// intentionally shrunk to `{kind, seq, board?}` — the UI refetches by kind
/// (scoped to its active board), so there's no reason to fan whole objects
/// out to every client.
fn notification_event(line: &str) -> Option<Value> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.get("method").and_then(Value::as_str) != Some("event") {
        return None;
    }
    let kind = v.pointer("/params/kind").and_then(Value::as_str)?;
    let payload = v.pointer("/params/payload");
    let board = payload.and_then(|p| {
        p.pointer("/task/board")
            .and_then(Value::as_str)
            .or_else(|| p.pointer("/column/board").and_then(Value::as_str))
            .or_else(|| p.pointer("/tag/board").and_then(Value::as_str))
            .or_else(|| p.pointer("/board/id").and_then(Value::as_str))
            .or_else(|| p.get("board").and_then(Value::as_str))
    });
    Some(json!({
        "kind": kind,
        "seq": v.pointer("/params/seq").and_then(Value::as_u64),
        "board": board,
    }))
}

/// A task actively entering an automation-bound column wants its agent or
/// script launched. Queued entries carry no binding until they dequeue;
/// an unblock is a fresh column entry (the daemon stamps the binding only
/// when the card comes out active and unassigned).
fn dispatch_request(line: &str) -> Option<DispatchRequest> {
    let v: Value = serde_json::from_str(line).ok()?;
    let kind = v.pointer("/params/kind").and_then(Value::as_str)?;
    if kind != "task.moved"
        && kind != "task.created"
        && kind != "task.dequeued"
        && kind != "task.unblocked"
    {
        return None;
    }
    let payload = v.pointer("/params/payload")?;
    if !payload.pointer("/task/assignee")?.is_null() {
        return None;
    }
    if payload
        .pointer("/task/blocked")
        .is_some_and(|blocked| !blocked.is_null())
    {
        return None;
    }
    let task_id = payload.pointer("/task/id").and_then(Value::as_str)?;
    if let Some(definition) = payload.get("column_agent").and_then(Value::as_str) {
        return Some(DispatchRequest::Agent {
            task: task_id.to_string(),
            definition: definition.to_string(),
        });
    }
    let script = payload.get("column_script").and_then(Value::as_str)?;
    let column = payload.pointer("/task/column").and_then(Value::as_str)?;
    Some(DispatchRequest::Script {
        task: task_id.to_string(),
        script: script.to_string(),
        column: column.to_string(),
    })
}

/// A card changing column may have just completed. Whether the destination is
/// the board's *done* column needs the board's column list, which the event
/// does not carry, so that check happens in the worker (`reap_ticket_agents`);
/// this only pulls out the coordinates.
///
/// A column that binds an agent is skipped: the worker's `Agent` dispatch for
/// this very move is about to spawn an instance for the ticket, and reaping
/// would kill it the moment it registered.
fn done_request(line: &str) -> Option<DispatchRequest> {
    let v: Value = serde_json::from_str(line).ok()?;
    if v.pointer("/params/kind").and_then(Value::as_str)? != "task.moved" {
        return None;
    }
    let payload = v.pointer("/params/payload")?;
    if payload
        .get("column_agent")
        .and_then(Value::as_str)
        .is_some()
    {
        return None;
    }
    Some(DispatchRequest::Done {
        task: payload
            .pointer("/task/id")
            .and_then(Value::as_str)?
            .to_string(),
        board: payload
            .pointer("/task/board")
            .and_then(Value::as_str)?
            .to_string(),
        column: payload
            .pointer("/task/column")
            .and_then(Value::as_str)?
            .to_string(),
    })
}

/// The board's done column is its rightmost by `order` — the daemon's
/// `Store::done_column`, which the event stream doesn't expose.
async fn done_column(sock: &Path, board: &str) -> Option<String> {
    let columns = call(sock, "column.list", json!({"board": board}))
        .await
        .ok()?;
    columns["columns"]
        .as_array()?
        .iter()
        .max_by_key(|c| c["order"].as_i64().unwrap_or(i64::MIN))
        .and_then(|c| c["id"].as_str())
        .map(str::to_string)
}

/// Stop the agent instances spawned for a ticket that just reached its board's
/// done column. Nothing else ever stops them: a per-ticket instance outlives
/// its work, usually parked at a permission prompt, and the daemon keeps
/// reporting it as `blocked` — which is what the topbar notification bell
/// showed for long-finished tickets.
///
/// Only instances carrying `Agent::task` (set once at registration, for
/// ticket spawns alone) are touched, so a workspace definition's long-lived
/// mailbox agent is never reaped. Idempotent: an instance already stopped is
/// offline or has no pid and is skipped, and `aciddog-run stop` on a session
/// whose process is gone is a no-op. Every kill is logged — the ticket may be
/// done, but this ends a live process.
pub async fn reap_ticket_agents(state: &AppState, task_id: &str, board: &str, column: &str) {
    match done_column(&state.cfg.taskd_sock, board).await {
        Some(done) if done == column => {}
        Some(_) => return,
        None => {
            tracing::warn!(
                task = task_id,
                board,
                "could not resolve the board's done column; no ticket reap"
            );
            return;
        }
    }
    let agents = match call(&state.cfg.taskd_sock, "agent.list", json!({})).await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(task = task_id, error = ?e, "agent list unavailable; no ticket reap");
            return;
        }
    };
    let Some(agents) = agents["agents"].as_array() else {
        return;
    };
    for agent in agents {
        if agent["task"].as_str() != Some(task_id) {
            continue;
        }
        // Belt and braces around the daemon's own rule that a definition
        // mailbox never takes a ticket: those instances must stay up.
        if agent["mailbox_status"].as_str().is_some() {
            continue;
        }
        if agent["status"].as_str() == Some("offline") {
            continue;
        }
        let Some(pid) = agent["run_pid"].as_u64().map(|pid| pid as u32) else {
            continue;
        };
        let id = agent["id"].as_str().unwrap_or_default();
        let name = agent["name"].as_str().unwrap_or_default();
        match crate::routes::stop_runner_session(state, pid).await {
            Ok(()) => tracing::info!(
                agent = id,
                name,
                pid,
                task = task_id,
                "stopped ticket agent — its ticket reached the done column"
            ),
            Err(e) => tracing::warn!(
                agent = id,
                name,
                pid,
                task = task_id,
                error = ?e,
                "could not stop ticket agent on ticket completion"
            ),
        }
    }
}

/// Auto-dispatch worker body: launch+assign the column's agent onto the task.
/// A task that got assigned in the meantime (or a stale definition name) is
/// logged and skipped — column automation must never wedge the subscriber.
pub async fn auto_dispatch(state: &AppState, task_id: &str, definition: &str) {
    match assign_definition(state, task_id, definition).await {
        Ok(()) => {
            tracing::info!(task = task_id, definition, "column agent auto-assigned")
        }
        Err(e) => tracing::warn!(
            task = task_id,
            definition,
            error = ?e,
            "column agent auto-assignment skipped"
        ),
    }
}

#[derive(Debug)]
enum ScriptCompletion {
    Exit(Option<i32>),
    Timeout,
    /// The run produced no exit status at all, already phrased for the
    /// worklog — since #23 this is `workspace_spawn::RunError`'s own wording
    /// ("could not start: …"), so the arm below reads it out rather than
    /// prefixing a second copy of the same clause.
    Error(String),
}

fn script_failure(
    completion: &ScriptCompletion,
    timeout_secs: u64,
    task: &Value,
    expected_column: &str,
) -> Option<String> {
    match completion {
        ScriptCompletion::Exit(Some(0))
            if task["column"].as_str() != Some(expected_column)
                || !task["blocked"].is_null()
                || !task["queued_at"].is_null() =>
        {
            None
        }
        ScriptCompletion::Exit(Some(0)) => {
            Some("completed without moving or blocking the task".into())
        }
        ScriptCompletion::Exit(Some(code)) => Some(format!("failed (exit {code})")),
        ScriptCompletion::Exit(None) => Some("failed (terminated by signal)".into()),
        ScriptCompletion::Timeout => Some(format!("timed out after {timeout_secs}s")),
        ScriptCompletion::Error(error) => Some(error.clone()),
    }
}

fn script_task_is_current(task: &Value, expected_column: &str) -> bool {
    task["column"].as_str() == Some(expected_column)
        && task["assignee"].is_null()
        && task["blocked"].is_null()
        && task["queued_at"].is_null()
}

fn output_tail(stdout: &[u8], stderr: &[u8], max_chars: usize) -> String {
    let mut combined = String::new();
    if !stdout.is_empty() {
        combined.push_str(&String::from_utf8_lossy(stdout));
    }
    if !stderr.is_empty() {
        if !combined.is_empty() && !combined.ends_with('\n') {
            combined.push('\n');
        }
        combined.push_str(&String::from_utf8_lossy(stderr));
    }
    let chars: Vec<char> = combined.chars().collect();
    chars[chars.len().saturating_sub(max_chars)..]
        .iter()
        .collect()
}

async fn script_worklog(state: &AppState, task: &str, text: String) {
    if let Err(error) = call(
        &state.cfg.taskd_sock,
        "task.worklog.append",
        json!({"id": task, "author": "system", "text": text}),
    )
    .await
    {
        tracing::warn!(task, error = ?error, "could not append column script worklog");
    }
}

async fn report_script_failure(
    state: &AppState,
    task: &str,
    script: &str,
    detail: &str,
    output: &str,
    already_blocked: bool,
) {
    let reason = format!("script '{script}' {detail} — see worklog");
    let text = if output.trim().is_empty() {
        reason.clone()
    } else {
        format!("{reason}\n\n{output}")
    };
    script_worklog(state, task, text).await;
    if already_blocked {
        return;
    }
    if let Err(error) = call(
        &state.cfg.taskd_sock,
        "task.block",
        json!({"id": task, "author": "system", "reason": reason}),
    )
    .await
    {
        tracing::warn!(task, script, error = ?error, "could not block task after column script failure");
    }
}

pub(crate) fn script_path(state: &AppState) -> String {
    let current = std::env::var("PATH").unwrap_or_default();
    let mut prepend = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        prepend.push(format!("{home}/.local/bin"));
    }
    if let Some(parent) = Path::new(&state.cfg.aciddog_task_bin)
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        prepend.push(parent.display().to_string());
    }
    prepend.extend(
        current
            .split(':')
            .filter(|part| !part.is_empty())
            .map(str::to_string),
    );
    let mut seen = std::collections::HashSet::new();
    prepend.retain(|part| seen.insert(part.clone()));
    prepend.join(":")
}

/// Assemble the column script's child. Returns the still-unsealed
/// [`workspace_spawn::Child`] rather than a `Command`, so the git-config guard
/// stays where the module puts it — on the way out — and so this, the half of
/// the spawn worth asserting on, is reachable from a test without starting a
/// process. Before #23 it was not: the command was built inline in
/// `run_script_on_task`, between two daemon round-trips.
///
/// `taskd_sock` is a parameter rather than something [`WorkspaceEnv`] applies.
/// `ACIDDOG_TASK_SOCKET` is not a property of a workspace — it is one
/// installation-wide path, and it is set by the sites whose children are
/// *expected to drive the daemon* (this one, the mailbox script, cron). The
/// agent spawn deliberately does not set it, so folding it into the workspace
/// environment would hand it — and everything a harness starts, which inherits
/// it — a variable it has never had, for no gain here.
fn column_script_command(
    workspace: &crate::workspace_spawn::WorkspaceEnv,
    cwd: &Path,
    script: &crate::workspace_store::ScriptDef,
    task_id: &str,
    taskd_sock: &Path,
) -> Result<crate::workspace_spawn::Child<tokio::process::Command>, String> {
    let mut child = workspace.child(
        tokio::process::Command::new("/bin/sh"),
        cwd,
        crate::workspace_spawn::Purpose::new("column script", Some(&script.name)).on_task(task_id),
    )?;
    child
        .command()
        .arg("-c")
        .arg(&script.command)
        // The card the script must move, queue or block, and the daemon to
        // say so to — the whole contract a column script is written against.
        .env("ACIDDOG_TASK_TASK", task_id)
        .env("ACIDDOG_TASK_SOCKET", taskd_sock)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // A timed-out run drops the output future; without this the script
        // would outlive the deadline it was given.
        .kill_on_drop(true);
    Ok(child)
}

async fn run_script_on_task(state: &AppState, task_id: &str, script_name: &str, column_id: &str) {
    let current = match call(
        &state.cfg.taskd_sock,
        "task.get",
        json!({"id": task_id, "with_children": false}),
    )
    .await
    {
        Ok(current) => current,
        Err(error) => {
            tracing::warn!(task = task_id, script = script_name, error = ?error, "column script start check failed");
            return;
        }
    };
    let task = &current["task"];
    if !script_task_is_current(task, column_id) {
        tracing::info!(
            task = task_id,
            script = script_name,
            "stale column script dispatch skipped"
        );
        return;
    }
    let workspace = current["workspace"]
        .as_str()
        .or_else(|| task["board"].as_str());
    let Some(workspace) = workspace else {
        report_script_failure(
            state,
            task_id,
            script_name,
            "failed because the task response has no workspace",
            "",
            false,
        )
        .await;
        return;
    };
    let definition = match crate::routes::script_defs(state, workspace) {
        Ok(defs) => defs
            .into_iter()
            .find(|definition| definition.name == script_name),
        Err(error) => {
            report_script_failure(
                state,
                task_id,
                script_name,
                &format!("could not load workspace.wcl: {error:?}"),
                "",
                false,
            )
            .await;
            return;
        }
    };
    let Some(definition) = definition else {
        report_script_failure(
            state,
            task_id,
            script_name,
            "is not defined in workspace.wcl",
            "",
            false,
        )
        .await;
        return;
    };
    // Resolves the workspace and starts its desktop; from here the whole
    // workspace half of the spawn is this value's to apply. The desktop is new
    // for a column script — it used to point DISPLAY at an X server it never
    // ensured was up, so a script launching a headed browser found nothing
    // there.
    let workspace_env = match crate::workspace_spawn::WorkspaceEnv::resolve(state, workspace).await
    {
        Ok(env) => env,
        Err(error) => {
            report_script_failure(
                state,
                task_id,
                script_name,
                &format!("could not resolve its workspace: {error:?}"),
                "",
                false,
            )
            .await;
            return;
        }
    };
    let cwd = match crate::gitrepo::resolve_ticket_dir(
        state,
        workspace_env.root(),
        task["repository"].as_str(),
        task["worktree"].as_str().unwrap_or(task_id),
    )
    .await
    {
        Ok(cwd) => cwd,
        Err(error) => {
            report_script_failure(
                state,
                task_id,
                script_name,
                &format!("could not resolve its ticket directory: {error:?}"),
                "",
                false,
            )
            .await;
            return;
        }
    };

    // Confinement is the module's, and unconditional: a ticket directory is
    // trusted input only as far as `resolve_ticket_dir` proves it, and its
    // no-repository arm returns the workspace root itself, so a legitimate
    // card still passes. A refusal is a blocked card with the reason in the
    // worklog, never a script run somewhere unintended.
    let child = match column_script_command(
        &workspace_env,
        &cwd,
        &definition,
        task_id,
        &state.cfg.taskd_sock,
    ) {
        Ok(child) => child,
        Err(reason) => {
            report_script_failure(
                state,
                task_id,
                script_name,
                &format!("could not run in {}: {reason}", cwd.display()),
                "",
                false,
            )
            .await;
            return;
        }
    };

    let (completion, output) = match child
        .output(Duration::from_secs(definition.timeout_secs))
        .await
    {
        Ok(output) => (
            ScriptCompletion::Exit(output.status.code()),
            output_tail(&output.stdout, &output.stderr, 4000),
        ),
        Err(crate::workspace_spawn::RunError::TimedOut(_)) => {
            (ScriptCompletion::Timeout, String::new())
        }
        Err(error) => (ScriptCompletion::Error(error.to_string()), String::new()),
    };

    let after = match call(
        &state.cfg.taskd_sock,
        "task.get",
        json!({"id": task_id, "with_children": false}),
    )
    .await
    {
        Ok(after) => after,
        Err(TaskdError::Rpc { message, .. }) if message.contains("no task") => {
            tracing::info!(
                task = task_id,
                script = script_name,
                "task disappeared while column script ran"
            );
            return;
        }
        Err(error) => {
            tracing::warn!(task = task_id, script = script_name, error = ?error, "column script result check failed");
            return;
        }
    };
    let after_task = &after["task"];
    match script_failure(&completion, definition.timeout_secs, after_task, column_id) {
        None => {
            script_worklog(
                state,
                task_id,
                format!("script '{script_name}' completed (exit 0)"),
            )
            .await;
            tracing::info!(
                task = task_id,
                script = script_name,
                "column script completed"
            );
        }
        Some(detail) => {
            report_script_failure(
                state,
                task_id,
                script_name,
                &detail,
                &output,
                !after_task["blocked"].is_null(),
            )
            .await;
        }
    }
}

/// Start a script dispatch if this task+column is not already in flight.
pub async fn start_script_dispatch(state: &AppState, task: String, script: String, column: String) {
    let key = format!("{task}:{column}");
    if !state.script_runs.lock().await.insert(key.clone()) {
        tracing::info!(task, script, "duplicate column script dispatch skipped");
        return;
    }
    let state = state.clone();
    tokio::spawn(async move {
        run_script_on_task(&state, &task, &script, &column).await;
        state.script_runs.lock().await.remove(&key);
    });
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

/// Like `pick`, plus the daemon's `board` param: an explicit `board` id in
/// the HTTP body wins; otherwise `workspace` travels as the board, which
/// addresses the workspace's default board (the bridge API spoke only
/// "workspace" before multi-board).
fn pick_with_board(body: &Value, fields: &[&str]) -> Value {
    let mut out = pick(body, fields);
    if let Some(b) = body.get("board").filter(|b| b.is_string()) {
        out["board"] = b.clone();
    } else if let Some(ws) = body.get("workspace") {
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
    /// Explicit board id; defaults to the workspace's default board.
    #[serde(default)]
    board: Option<String>,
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
    // Only the workspace's default board is created lazily; an explicit
    // board id must already exist (a stale id is a clean 400, not a phantom).
    let (board, create) = match &q.board {
        Some(b) => (b.clone(), false),
        None => (q.workspace.clone(), true),
    };
    let _ = call(
        &state.cfg.taskd_sock,
        "repository.reconcile",
        json!({
            "board": board, "repositories": repos
        }),
    )
    .await;
    proxy(
        &state,
        "board.get",
        json!({"board": board, "create": create}),
    )
    .await
}

/// A workspace's boards (the default board materializes on first list).
pub async fn boards_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<WorkspaceQuery>,
) -> Result<Json<Value>, ApiError> {
    proxy(&state, "board.list", json!({"workspace": q.workspace})).await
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

/// A board's archived cards, newest filed first (the daemon sorts them).
/// Board-else-workspace resolution mirrors `board_handler`, minus its
/// `repository.reconcile` — that is the board fetch's job, not the archive
/// view's.
pub async fn archived_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<WorkspaceQuery>,
) -> Result<Json<Value>, ApiError> {
    let board = q.board.clone().unwrap_or_else(|| q.workspace.clone());
    proxy(
        &state,
        "task.list",
        json!({"board": board, "archived": true}),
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
post_proxy!(
    task_archive_column_handler,
    "task.archive_column",
    &["column", "board"]
);
post_proxy!(task_unarchive_handler, "task.unarchive", &["id"]);
post_proxy!(task_unassign_handler, "task.unassign", &["id"]);
post_proxy!(tag_update_handler, "tag.update", &["id", "name", "color"]);
post_proxy!(tag_delete_handler, "tag.delete", &["id"]);
post_proxy!(
    column_update_handler,
    "column.update",
    // Nullable fields travel through to clear transition/automation/WIP state.
    &[
        "id",
        "name",
        "description",
        "transitions",
        "order",
        "agent",
        "script",
        "max_tasks"
    ]
);
post_proxy!(column_delete_handler, "column.delete", &["id"]);
post_proxy!(board_create_handler, "board.create", &["workspace", "name"]);
post_proxy!(board_rename_handler, "board.update", &["id", "name"]);
post_proxy!(board_delete_handler, "board.delete", &["board"]);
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
    assign_definition(&state, id, definition).await?;
    proxy(
        &state,
        "task.get",
        json!({"id": id, "with_children": false}),
    )
    .await
}

/// Which directory a `Ticket`-purpose spawn runs in.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum TicketSpawnTarget {
    /// The card names no repository: the workspace root.
    WorkspaceRoot,
    /// `<repo>/.tree/<worktree>` — the card's own checkout.
    Worktree,
    /// The repo's main checkout, for a definition with
    /// `task_worktree = false` (merge/review agents work from main).
    MainCheckout,
}

/// The target for a ticket pickup. A spawn always resolves to one of these
/// three directories inside the workspace — never the bridge's own cwd, which
/// is `/` under supervisord (t-5fc2a90076df).
pub(crate) fn ticket_spawn_target(
    repository: Option<&str>,
    task_worktree: bool,
) -> TicketSpawnTarget {
    match repository {
        None => TicketSpawnTarget::WorkspaceRoot,
        Some(_) if task_worktree => TicketSpawnTarget::Worktree,
        Some(_) => TicketSpawnTarget::MainCheckout,
    }
}

/// Launch a workspace agent definition onto an unassigned task. Shared by
/// the web assign endpoint and the column-agent auto-dispatch worker.
async fn assign_definition(state: &AppState, id: &str, definition: &str) -> Result<(), ApiError> {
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
    // The board's workspace (board id != workspace id for extra boards).
    let workspace = current["workspace"]
        .as_str()
        .or_else(|| task["board"].as_str())
        .ok_or_else(|| ApiError::internal("task response missing board"))?;
    let def = crate::routes::agent_defs(state, workspace)?
        .into_iter()
        .find(|def| def.name == definition)
        .ok_or_else(|| ApiError::not_found(format!("agent definition {definition}")))?;
    let root = state
        .sessions
        .workspace_root(workspace)
        .ok_or_else(|| ApiError::not_found(format!("workspace {workspace}")))?;
    let root = std::fs::canonicalize(root)
        .map_err(|e| ApiError::internal(format!("canonicalize workspace root: {e}")))?;
    let repository = task["repository"].as_str();
    let worktree = task["worktree"].as_str().unwrap_or(id);
    // Repository cards reserve a worktree as soon as the repo is assigned,
    // but the checkout itself is intentionally lazy. Every pickup ensures it
    // exists, including main-checkout merge agents and pinned agents.
    let task_cwd = crate::gitrepo::resolve_ticket_dir(state, &root, repository, worktree).await?;
    if def.pinned {
        let names = crate::routes::agent_defs(state, workspace)?
            .into_iter()
            .map(|definition| definition.name)
            .collect::<Vec<_>>();
        call(
            &state.cfg.taskd_sock,
            "agent.definitions.reconcile",
            json!({"workspace": workspace, "definitions": names}),
        )
        .await?;
        let pinned = crate::routes::ensure_pinned_agent(state, workspace, &def)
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
        return Ok(());
    }
    let cwd = match ticket_spawn_target(repository, def.task_worktree) {
        TicketSpawnTarget::MainCheckout => {
            crate::gitrepo::resolve_spawn_dir(state, &root, repository, None, None).await?
        }
        // `resolve_ticket_dir` already returned the workspace root for a card
        // with no repository, so both remaining arms are `task_cwd`.
        TicketSpawnTarget::Worktree | TicketSpawnTarget::WorkspaceRoot => task_cwd,
    };
    crate::routes::spawn_agent_definition(
        state,
        workspace,
        &def,
        &cwd,
        crate::routes::AgentSpawnPurpose::Ticket(id),
    )
    .await?;
    Ok(())
}

/// The `aciddog-task` contract every ticket-assigned agent is held to, minus
/// the opening "you have the ticket" sentence each caller phrases its own way.
/// Single source of truth: `routes::agents::ticket_prompt` and
/// `pinned_ticket_notice` below both emit this verbatim, so the question
/// guidance can never drift between a freshly spawned and a pinned agent.
pub(crate) fn ticket_cli_contract(id: &str) -> String {
    format!(
        "Run `aciddog-task task show {id}` now to read the full ticket (it lists the columns the card can move to and what each stage means). Work only on this ticket and record useful progress with `aciddog-task task log {id} \"<summary>\"`. When your stage is complete, hand the card on with `aciddog-task task move {id} <column-id>` (the board's rightmost column completes it). If you are stuck and need a human, run `aciddog-task task block {id} --reason \"<why>\"`. To put a decision to the user, run `aciddog-task task ask {id} \"<question>\" [--kind single|multi|bool] [--option \"<choice>\"]...` — asking blocks the card until the user answers. Ask one question per call: run `ask` once for each decision and then wait, because each call returns immediately and queues its question, and the user answers all of the open ones together in a single form. Prefer a structured kind over freetext whenever the answer is a choice — `--kind single` (pick one), `--kind multi` (pick any) or `--kind bool` (yes/no), with one `--option \"<choice>\"` per choice; freetext is the fallback for genuinely open answers. Keep the question itself to one short sentence, ideally under 200 characters, on a single line: it is rendered as plain text, so no newlines, markdown, lists or code blocks. Put the analysis, evidence, trade-offs and your recommendation in `aciddog-task task log {id} \"<summary>\"` (or an attachment) before you ask, and leave only the decision in the question. Do not ask what you can work out yourself — ask only where a wrong assumption would waste or invalidate the work. For example: `aciddog-task task ask {id} \"How should stale notifications be cleared?\" --kind single --option \"Reap agents on Done\" --option \"Filter the UI by ticket\" --option \"Add a Clear all button\"`. The ticket may carry file attachments: `aciddog-task task attach list {id}` shows them, `aciddog-task task attach get {id} <name>` fetches one, and `aciddog-task task attach add {id} <path>` (or `task log {id} \"<summary>\" --attach <path>`) shares files back."
    )
}

fn pinned_ticket_notice(id: &str) -> String {
    format!(
        "You have been assigned ticket {id}. {}",
        ticket_cli_contract(id)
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
    let params = pick_with_board(
        &body,
        &[
            "name",
            "after",
            "description",
            "transitions",
            "agent",
            "script",
            "max_tasks",
        ],
    );
    proxy(&state, "column.create", params).await
}

/// Move a task to another board — `board` targets any board id, `workspace`
/// targets that workspace's default board. Always attributed to the human.
pub async fn task_reassign_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick_with_board(&body, &["id"]);
    params["author"] = json!("user");
    proxy(&state, "task.reassign", params).await
}

/// Blocking from the web is a human action. The daemon requires a non-empty
/// reason, so a missing or blank one gets the default — the card toggle
/// sends none, the detail drawer's reason field is optional.
pub async fn task_block_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick(&body, &["id", "reason"]);
    if params
        .get("reason")
        .and_then(Value::as_str)
        .is_none_or(|r| r.trim().is_empty())
    {
        params["reason"] = json!("Blocked by user");
    }
    params["author"] = json!("user");
    proxy(&state, "task.block", params).await
}

/// Unblocking from the web is a human action. The daemon refuses while
/// unanswered questions remain (answering them is the unblock).
pub async fn task_unblock_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick(&body, &["id"]);
    params["author"] = json!("user");
    proxy(&state, "task.unblock", params).await
}

/// Submit the user's answers to a card's questions. Answering the last open
/// question unblocks the card and the daemon mails the assigned agent the
/// full Q&A.
pub async fn task_answer_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick(&body, &["id", "answers"]);
    params["author"] = json!("user");
    proxy(&state, "task.question.answer", params).await
}

/// Worklog entries and messages written from the web are always authored by
/// the human — the browser never speaks for an agent. An optional
/// `attachment` object travels through (`{file}` referencing an existing
/// attachment or `{name, mime?, data}` carrying a new one).
pub async fn worklog_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick(&body, &["id", "text", "attachment"]);
    if let Some(att) = params.get_mut("attachment") {
        if let Some(data) = att.get("data").and_then(Value::as_str) {
            att["data"] = json!(strip_data_url(data));
        }
    }
    params["author"] = json!("user");
    proxy(&state, "task.worklog.append", params).await
}

/// Uploads may arrive as `data:*;base64,<payload>` from FileReader — the
/// daemon wants pure base64 (same normalization as `agent_image`).
fn strip_data_url(data: &str) -> &str {
    match data.split_once(";base64,") {
        Some((prefix, payload)) if prefix.starts_with("data:") => payload,
        _ => data,
    }
}

/// Attach a file to a task. Body: `{id, name, mime?, data_base64}`; the
/// daemon owns validation (name charset, size cap, duplicate names).
pub async fn attachment_add_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick(&body, &["id", "name", "mime"]);
    let data = body
        .get("data_base64")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("missing data_base64"))?;
    params["data"] = json!(strip_data_url(data));
    params["author"] = json!("user");
    proxy(&state, "task.attachment.add", params).await
}

/// Fetch an attachment's metadata and base64 payload. Body: `{id, file}`
/// (`file` = attachment id or name). The frontend builds `blob:` URLs from
/// the payload — bearer auth means raw `<img src>` GETs can't authenticate.
pub async fn attachment_get_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    proxy(&state, "task.attachment.get", pick(&body, &["id", "file"])).await
}

/// Replace an attachment's bytes and/or rename it. Body:
/// `{id, file, name?, mime?, data_base64?}` — the markdown editor's save path.
pub async fn attachment_update_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick(&body, &["id", "file", "name", "mime"]);
    if let Some(data) = body.get("data_base64").and_then(Value::as_str) {
        params["data"] = json!(strip_data_url(data));
    }
    params["author"] = json!("user");
    proxy(&state, "task.attachment.update", params).await
}

pub async fn attachment_remove_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick(&body, &["id", "file"]);
    params["author"] = json!("user");
    proxy(&state, "task.attachment.remove", params).await
}

/// Send mail as the user. Body: `{to, body, subject?, task?, attachments?:
/// [{name, mime?, data_base64}]}` — the daemon owns attachment validation
/// (name charset, size cap, per-message count).
pub async fn mail_send_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick(&body, &["to", "body", "subject", "task"]);
    let entries = body
        .get("attachments")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty());
    if let Some(entries) = entries {
        let mut attachments = Vec::with_capacity(entries.len());
        for entry in entries {
            let name = entry
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::bad_request("attachment missing name"))?;
            let data = entry
                .get("data_base64")
                .and_then(Value::as_str)
                .ok_or_else(|| ApiError::bad_request("attachment missing data_base64"))?;
            let mut att = json!({"name": name, "data": strip_data_url(data)});
            if let Some(mime) = entry.get("mime").and_then(Value::as_str) {
                att["mime"] = json!(mime);
            }
            attachments.push(att);
        }
        params["attachments"] = json!(attachments);
    }
    params["from"] = json!("user");
    proxy(&state, "mail.send", params).await
}

/// File user-inbox messages out of the main view. Body: `{ids}`.
pub async fn mail_archive_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    proxy(&state, "mail.archive", pick(&body, &["ids"])).await
}

pub async fn mail_unarchive_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    proxy(&state, "mail.unarchive", pick(&body, &["ids"])).await
}

/// Fetch a mail attachment's metadata and base64 payload. Body:
/// `{message, file}` (`file` = attachment id or name).
pub async fn mail_attachment_get_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    proxy(
        &state,
        "mail.attachment.get",
        pick(&body, &["message", "file"]),
    )
    .await
}

/* ------------------------------- chat ----------------------------------- */

/// A workspace's chat sessions (open and closed; the UI splits them).
pub async fn chats_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<WorkspaceQuery>,
) -> Result<Json<Value>, ApiError> {
    proxy(&state, "chat.list", json!({"workspace": q.workspace})).await
}

pub async fn chat_get_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<IdQuery>,
) -> Result<Json<Value>, ApiError> {
    proxy(&state, "chat.get", json!({"id": q.id})).await
}

/// Create a chat session. Body: `{workspace, title, participants}` where
/// participants are agent *definition names* — chat has its own delivery
/// channel keyed by definition name, so no mailbox is required and the
/// daemon needs no id mapping. The daemon can't see workspace.wcl, so
/// definition existence is checked here.
pub async fn chat_create_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let workspace = body
        .get("workspace")
        .and_then(Value::as_str)
        .ok_or_else(|| ApiError::bad_request("missing workspace"))?;
    let names: Vec<String> = body
        .get("participants")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let defs = crate::routes::agent_defs(&state, workspace)?;
    for name in &names {
        if !defs.iter().any(|def| def.name == *name) {
            return Err(ApiError::bad_request(format!(
                "no agent definition '{name}' in this workspace"
            )));
        }
    }
    let result = proxy(
        &state,
        "chat.create",
        json!({
            "workspace": workspace,
            "title": body.get("title").cloned().unwrap_or_default(),
            "participants": names,
        }),
    )
    .await?;
    // Spawn participant instances promptly (the chat.created event notifies
    // the supervisor too; this just skips the round-trip).
    state.agent_supervisor_notify.notify_one();
    Ok(result)
}

/// Post to a chat. The browser always speaks as the human.
pub async fn chat_post_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let mut params = pick(&body, &["id", "body"]);
    params["from"] = json!("user");
    proxy(&state, "chat.post", params).await
}

pub async fn chat_close_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<Value>,
) -> Result<Json<Value>, ApiError> {
    let result = proxy(&state, "chat.close", pick(&body, &["id"])).await?;
    // Reap chat-purpose instances promptly.
    state.agent_supervisor_notify.notify_one();
    Ok(result)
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

    /// Where a ticket pickup runs. Every arm resolves to a directory inside
    /// the workspace — the fault this pins is a spawn landing in `/`, the
    /// bridge's own cwd under supervisord (t-5fc2a90076df).
    #[test]
    fn ticket_spawn_targets_resolve_inside_the_workspace() {
        let root = PathBuf::from("/home/overseer/workspaces/aciddog");
        let repo_dir = root.join("aciddog");

        // A repository card: the definition's own worktree for the ticket…
        assert_eq!(
            ticket_spawn_target(Some("aciddog"), true),
            TicketSpawnTarget::Worktree
        );
        let worktree = crate::gitrepo::worktree_path(&repo_dir, "t-5fc2a90076df");
        assert_eq!(
            worktree,
            root.join("aciddog/.tree/t-5fc2a90076df"),
            "a ticket agent works in its card's worktree"
        );
        // …and the repo's main checkout for a merge/review definition.
        assert_eq!(
            ticket_spawn_target(Some("aciddog"), false),
            TicketSpawnTarget::MainCheckout
        );
        // A card with no repository has no worktree: the workspace root.
        assert_eq!(
            ticket_spawn_target(None, true),
            TicketSpawnTarget::WorkspaceRoot
        );
        assert_eq!(
            ticket_spawn_target(None, false),
            TicketSpawnTarget::WorkspaceRoot
        );

        for dir in [&worktree, &repo_dir, &root] {
            assert!(dir.is_absolute(), "{} is not absolute", dir.display());
            assert!(
                dir.starts_with(&root),
                "{} escaped the workspace",
                dir.display()
            );
            assert_ne!(dir, Path::new("/"));
        }
    }

    #[test]
    fn data_url_prefix_is_stripped() {
        assert_eq!(strip_data_url("data:image/png;base64,AAAA"), "AAAA");
        assert_eq!(strip_data_url("AAAA"), "AAAA");
        // A payload that merely contains the marker is left alone.
        assert_eq!(strip_data_url("x;base64,AAAA"), "x;base64,AAAA");
    }

    #[test]
    fn notification_event_maps_kinds() {
        let ev = notification_event(
            r#"{"jsonrpc":"2.0","method":"event","params":{"seq":7,"kind":"task.moved","payload":{"task":{"board":"b-1"}}}}"#,
        )
        .unwrap();
        assert_eq!(ev["kind"], "task.moved");
        assert_eq!(ev["seq"], 7);
        assert_eq!(ev["board"], "b-1");
        assert!(notification_event(r#"{"jsonrpc":"2.0","id":1,"result":{}}"#).is_none());
        assert!(notification_event("not json").is_none());
    }

    #[test]
    fn dispatch_request_fires_only_for_unassigned_entry_into_bound_column() {
        let line = |kind: &str, agent: &str, script: &str, assignee: &str, blocked: &str| {
            format!(
                r#"{{"jsonrpc":"2.0","method":"event","params":{{"seq":1,"kind":"{kind}","payload":{{"task":{{"id":"t-1","board":"b-1","column":"c-1","assignee":{assignee},"blocked":{blocked}}},"column_agent":{agent},"column_script":{script},"workspace":"ws1"}}}}}}"#
            )
        };
        assert_eq!(
            dispatch_request(&line("task.moved", "\"worker\"", "null", "null", "null")),
            Some(DispatchRequest::Agent {
                task: "t-1".into(),
                definition: "worker".into(),
            })
        );
        assert_eq!(
            dispatch_request(&line("task.created", "null", "\"lint\"", "null", "null")),
            Some(DispatchRequest::Script {
                task: "t-1".into(),
                script: "lint".into(),
                column: "c-1".into(),
            })
        );
        // A dequeued card entering a free WIP slot dispatches like a move.
        assert_eq!(
            dispatch_request(&line("task.dequeued", "\"worker\"", "null", "null", "null")),
            Some(DispatchRequest::Agent {
                task: "t-1".into(),
                definition: "worker".into(),
            })
        );
        // An unblock into a free slot is a fresh entry and dispatches too;
        // a queued or assigned re-entry carries no binding.
        assert_eq!(
            dispatch_request(&line(
                "task.unblocked",
                "\"worker\"",
                "null",
                "null",
                "null"
            )),
            Some(DispatchRequest::Agent {
                task: "t-1".into(),
                definition: "worker".into(),
            })
        );
        assert_eq!(
            dispatch_request(&line("task.unblocked", "null", "null", "null", "null")),
            None
        );
        assert_eq!(
            dispatch_request(&line(
                "task.unblocked",
                "\"worker\"",
                "null",
                "\"a-1\"",
                "null"
            )),
            None
        );
        // No binding, already assigned, or an unrelated kind → no dispatch.
        assert_eq!(
            dispatch_request(&line("task.moved", "null", "null", "null", "null")),
            None
        );
        assert_eq!(
            dispatch_request(&line("task.moved", "\"worker\"", "null", "\"a-1\"", "null")),
            None
        );
        assert_eq!(
            dispatch_request(&line("task.updated", "\"worker\"", "null", "null", "null")),
            None
        );
        assert_eq!(
            dispatch_request(&line(
                "task.moved",
                "null",
                "\"lint\"",
                "null",
                "{\"reason\":\"stop\"}"
            )),
            None
        );
    }

    #[test]
    fn done_request_reports_every_move_except_agent_bound_columns() {
        let line = |kind: &str, agent: &str| {
            format!(
                r#"{{"jsonrpc":"2.0","method":"event","params":{{"seq":1,"kind":"{kind}","payload":{{"task":{{"id":"t-1","board":"b-1","column":"c-9","assignee":null,"blocked":null}},"column_agent":{agent},"column_script":null}}}}}}"#
            )
        };
        // Whether c-9 is actually the done column is the worker's call — the
        // event carries no column list, so every move is a candidate.
        assert_eq!(
            done_request(&line("task.moved", "null")),
            Some(DispatchRequest::Done {
                task: "t-1".into(),
                board: "b-1".into(),
                column: "c-9".into(),
            })
        );
        // Assigned cards move to done too (the agent that finished the work
        // usually still owns the card), so unlike dispatch this ignores it.
        let assigned =
            line("task.moved", "null").replace("\"assignee\":null", "\"assignee\":\"a-1\"");
        assert!(done_request(&assigned).is_some());
        // A column that spawns its own agent for the ticket is left alone —
        // the same move's Agent dispatch is about to start that instance.
        assert_eq!(done_request(&line("task.moved", "\"reviewer\"")), None);
        // Only moves: a create or an unblock is not a completion.
        assert_eq!(done_request(&line("task.created", "null")), None);
        assert_eq!(done_request(&line("task.unblocked", "null")), None);
        assert_eq!(done_request("not json"), None);
    }

    #[tokio::test]
    async fn done_column_is_the_boards_rightmost() {
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("d.sock");
        let listener = UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let req: Value = serde_json::from_str(&line).unwrap();
                        // Deliberately out of order: the done column is the
                        // highest `order`, not the last element.
                        let resp = json!({"jsonrpc": "2.0", "id": req["id"], "result": {
                        "columns": [
                            {"id": "c-done", "order": 4},
                            {"id": "c-todo", "order": 0},
                            {"id": "c-wip", "order": 2},
                        ]}});
                        let _ = w.write_all(format!("{resp}\n").as_bytes()).await;
                    }
                });
            }
        });
        assert_eq!(done_column(&sock, "b-1").await.as_deref(), Some("c-done"));
        // A daemon that isn't there resolves to nothing rather than guessing.
        assert_eq!(
            done_column(&dir.path().join("gone.sock"), "b-1").await,
            None
        );
    }

    #[test]
    fn script_verdict_requires_a_successful_transition() {
        let still = json!({"column": "c-1", "blocked": null, "queued_at": null});
        assert_eq!(
            script_failure(&ScriptCompletion::Exit(Some(0)), 60, &still, "c-1").as_deref(),
            Some("completed without moving or blocking the task")
        );
        let moved = json!({"column": "c-2", "blocked": null, "queued_at": null});
        assert!(script_failure(&ScriptCompletion::Exit(Some(0)), 60, &moved, "c-1").is_none());
        let blocked = json!({"column": "c-1", "blocked": {"reason": "custom"}, "queued_at": null});
        assert!(script_failure(&ScriptCompletion::Exit(Some(0)), 60, &blocked, "c-1").is_none());
        assert_eq!(
            script_failure(&ScriptCompletion::Exit(Some(2)), 60, &moved, "c-1").as_deref(),
            Some("failed (exit 2)")
        );
        assert_eq!(
            script_failure(&ScriptCompletion::Timeout, 60, &moved, "c-1").as_deref(),
            Some("timed out after 60s")
        );
    }

    /// A workspace root with a repo checkout holding the card's worktree —
    /// what `gitrepo::resolve_ticket_dir` hands the spawn.
    fn ticket_workspace(temp: &Path) -> (PathBuf, PathBuf) {
        let root = temp.join("workspaces/aciddog");
        let worktree = crate::gitrepo::worktree_path(&root.join("aciddog"), "t-5fc2a90076df");
        std::fs::create_dir_all(&worktree).unwrap();
        (std::fs::canonicalize(root).unwrap(), worktree)
    }

    fn script_def(name: &str, command: &str) -> crate::workspace_store::ScriptDef {
        crate::workspace_store::ScriptDef {
            name: name.into(),
            command: command.into(),
            timeout_secs: 600,
            mailbox: false,
        }
    }

    fn env_of(command: &tokio::process::Command) -> std::collections::HashMap<String, String> {
        command
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect()
    }

    /// The contract a column script is written against: it runs in the card's
    /// worktree and finds the three `ACIDDOG_TASK_*` variables it needs to
    /// move, queue or block the card. The workspace half — PATH, DISPLAY, the
    /// repo credentials, the workspace registration — arrives because the
    /// spawn goes through `workspace_spawn`, not because this builder
    /// remembers it, which is exactly why it is asserted here.
    #[test]
    fn a_column_script_runs_in_the_cards_worktree_with_the_task_environment() {
        let temp = tempfile::tempdir().unwrap();
        let (root, worktree) = ticket_workspace(temp.path());
        let workspace = crate::workspace_spawn::WorkspaceEnv::new(
            "aciddog",
            root,
            Some(7),
            vec![("GIT_SSH_COMMAND".into(), "ssh -F /store/ws.config".into())],
            "/home/overseer/.local/bin:/usr/bin",
        );
        let command = column_script_command(
            &workspace,
            &worktree,
            &script_def("deploy", "just deploy"),
            "t-5fc2a90076df",
            Path::new("/run/aciddog-task/daemon.sock"),
        )
        .unwrap()
        .finish();

        assert_eq!(
            command.as_std().get_current_dir(),
            Some(std::fs::canonicalize(&worktree).unwrap().as_path())
        );
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(args, vec!["-c".to_string(), "just deploy".to_string()]);

        let env = env_of(&command);
        let get = |key: &str| env.get(key).map(String::as_str);
        assert_eq!(get("ACIDDOG_TASK_TASK"), Some("t-5fc2a90076df"));
        assert_eq!(
            get("ACIDDOG_TASK_SOCKET"),
            Some("/run/aciddog-task/daemon.sock")
        );
        assert_eq!(get("ACIDDOG_TASK_WORKSPACE"), Some("aciddog"));
        assert_eq!(get("DISPLAY"), Some(":7"));
        assert_eq!(get("PATH"), Some("/home/overseer/.local/bin:/usr/bin"));
        assert_eq!(get("GIT_SSH_COMMAND"), Some("ssh -F /store/ws.config"));
    }

    /// The refusal this site did not have before #23: it trusted whatever
    /// directory the ticket resolver returned, and the bridge's own cwd under
    /// supervisord is `/`, so a card whose worktree quietly failed to resolve
    /// used to run its script in the root of the container (t-5fc2a90076df).
    /// A legitimate ticket directory — the worktree, the repo's main checkout,
    /// or the workspace root for a card with no repository — still passes.
    #[test]
    fn a_column_script_outside_the_workspace_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let (root, worktree) = ticket_workspace(temp.path());
        let workspace = crate::workspace_spawn::WorkspaceEnv::new(
            "aciddog",
            root.clone(),
            None,
            Vec::new(),
            "/usr/bin",
        );
        let start = |cwd: &Path| {
            column_script_command(
                &workspace,
                cwd,
                &script_def("deploy", "just deploy"),
                "t-5fc2a90076df",
                Path::new("/run/daemon.sock"),
            )
            .map(|child| child.cwd().to_path_buf())
        };

        assert!(start(&worktree).is_ok());
        assert!(start(&root.join("aciddog")).is_ok());
        assert!(start(&root).is_ok());

        assert!(start(Path::new("/")).is_err());
        assert!(start(&root.join("aciddog/.tree/t-gone")).is_err());
        let sibling = temp.path().join("workspaces/aciddog-copy");
        std::fs::create_dir_all(&sibling).unwrap();
        assert!(start(&sibling).is_err());
    }

    #[test]
    fn pinned_notice_explains_ticket_cli_contract() {
        let notice = pinned_ticket_notice("t-123");
        assert!(notice.contains("aciddog-task task show t-123"));
        assert!(notice.contains("aciddog-task task log t-123"));
        assert!(notice.contains("aciddog-task task move t-123"));
        assert!(notice.contains("aciddog-task task block t-123"));
        assert!(notice.contains("aciddog-task task ask t-123"));
        assert!(notice.contains("aciddog-task task attach list t-123"));
        assert!(notice.contains("aciddog-task task attach add t-123"));

        // Structured questions, one per call — not the old freetext-only line.
        assert!(notice.contains("--kind single|multi|bool"));
        assert!(notice.contains("--option \"<choice>\""));
        assert!(notice.contains("Ask one question per call"));
        assert!(!notice.contains("ask questions with"));

        // …and it says so by emitting the shared contract, not its own prose.
        assert!(notice.contains(&ticket_cli_contract("t-123")));
    }

    #[test]
    fn ticket_cli_contract_teaches_short_structured_questions() {
        let contract = ticket_cli_contract("t-123");
        // A worked example so the shape is unmistakable.
        assert!(contract.contains(
            "`aciddog-task task ask t-123 \"How should stale notifications be cleared?\" \
             --kind single --option \"Reap agents on Done\" --option \"Filter the UI by ticket\" \
             --option \"Add a Clear all button\"`"
        ));
        // Short, plain-text prompts; the reasoning goes in the worklog instead.
        assert!(contract.contains("under 200 characters"));
        assert!(contract.contains("no newlines, markdown, lists or code blocks"));
        assert!(contract.contains("aciddog-task task log t-123"));
        assert!(contract.contains("Do not ask what you can work out yourself"));
        // The contract itself is one line — it is spliced into a prompt.
        assert!(!contract.contains('\n'));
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
        // An explicit board id wins over the workspace fallback.
        let body = json!({"title": "x", "workspace": "ws1", "board": "b-2"});
        assert_eq!(
            pick_with_board(&body, &["title"]),
            json!({"title": "x", "board": "b-2"})
        );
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
        let (dispatch_tx, _dispatch_rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(subscriber(
            sock,
            bus,
            tx,
            std::sync::Arc::new(tokio::sync::Notify::new()),
            dispatch_tx,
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
