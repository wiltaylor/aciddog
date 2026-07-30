use serde::Deserialize;
use serde_json::{Value, json};

use super::store::{
    AnswerInput, CreateColumnParams, CreateTaskParams, NewAttachment, NewMessage,
    RegisterAgentForTaskParams, RegisterAgentParams, StoreError, UpdateColumnParams,
};
use super::{Shared, monitor};
use crate::model::{ACTOR_SYSTEM, ACTOR_USER, DefaultColumn, DefaultTag, QuestionKind, now_iso};

#[derive(Debug, Deserialize)]
pub struct Request {
    #[allow(dead_code)]
    pub jsonrpc: Option<String>,
    pub id: Option<Value>,
    pub method: String,
    pub params: Option<Value>,
}

#[derive(Debug)]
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
    /// Same code as `StoreError::Conflict`: the request is well-formed but
    /// collides with state the daemon will not overwrite.
    pub fn conflict(msg: impl Into<String>) -> Self {
        RpcError {
            code: -32009,
            message: msg.into(),
        }
    }
}

impl From<StoreError> for RpcError {
    fn from(e: StoreError) -> Self {
        let code = match &e {
            StoreError::NotFound(_) => -32004,
            StoreError::Invalid(_) => -32602,
            StoreError::Conflict(_) => -32009,
            StoreError::Io(_) => -32603,
        };
        RpcError {
            code,
            message: e.to_string(),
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

fn p_str(params: &Value, key: &str) -> Option<String> {
    params.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn p_str_req(params: &Value, key: &str) -> Result<String, RpcError> {
    p_str(params, key).ok_or_else(|| RpcError::invalid_params(format!("missing '{key}'")))
}

fn p_bool(params: &Value, key: &str) -> Option<bool> {
    params.get(key).and_then(Value::as_bool)
}

/// A base64 payload param: absent → `Ok(None)`, present → decoded bytes.
fn p_bytes_b64(params: &Value, key: &str) -> Result<Option<Vec<u8>>, RpcError> {
    use base64::Engine;
    match params.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => {
            let s = v.as_str().ok_or_else(|| {
                RpcError::invalid_params(format!("'{key}' must be a base64 string"))
            })?;
            base64::engine::general_purpose::STANDARD
                .decode(s)
                .map(Some)
                .map_err(|e| RpcError::invalid_params(format!("'{key}' is not valid base64: {e}")))
        }
    }
}

fn p_u64(params: &Value, key: &str) -> Option<u64> {
    params.get(key).and_then(Value::as_u64)
}

fn p_str_vec(params: &Value, key: &str) -> Option<Vec<String>> {
    params.get(key).and_then(Value::as_array).map(|a| {
        a.iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    })
}

fn p_nullable_str(params: &Value, key: &str) -> Option<Option<String>> {
    params.get(key).map(|v| v.as_str().map(str::to_owned))
}

/// A set/clear list param: absent → `None`, `null` → `Some(None)` (clear),
/// array of strings → `Some(Some(vec))`.
fn p_nullable_str_vec(params: &Value, key: &str) -> Result<Option<Option<Vec<String>>>, RpcError> {
    match params.get(key) {
        None => Ok(None),
        Some(Value::Null) => Ok(Some(None)),
        Some(Value::Array(a)) => a
            .iter()
            .map(|v| {
                v.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| RpcError::invalid_params(format!("'{key}' must be strings")))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(|v| Some(Some(v))),
        Some(_) => Err(RpcError::invalid_params(format!(
            "'{key}' must be an array of strings or null"
        ))),
    }
}

fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
}

/// Does this register name an existing agent whose recorded route belongs to
/// a *different*, still-live process? Then the caller may not move it: a
/// short-lived child holding a borrowed agent id can otherwise repoint a live
/// agent at itself (see `Store::register_agent`). Returns that incumbent's pid.
///
/// The probe is deliberately here rather than in the store: it does socket
/// I/O, which must never run under `shared.mutate`'s lock. It is skipped
/// entirely unless the incoming pid differs from a recorded one, so the
/// normal reconnect handshake pays nothing.
async fn incumbent_route_live(
    shared: &Shared,
    id: Option<&str>,
    name: Option<&str>,
    workspace: &Option<String>,
    run_pid: Option<u32>,
) -> Option<u32> {
    let incoming = run_pid?;
    let recorded = shared.read(|s| s.registered_route(id, name, workspace.as_deref()));
    let Some((recorded_pid, Some(recorded_socket))) = recorded else {
        return None;
    };
    if recorded_pid == incoming {
        return None; // the same session re-registering
    }
    if !monitor::route_alive(recorded_pid, &recorded_socket).await {
        return None; // the recorded session is gone: reconnect wins
    }
    tracing::warn!(
        agent = id.unwrap_or(name.unwrap_or("?")),
        recorded_pid,
        incoming_pid = incoming,
        "agent.register from another pid while the recorded session is live; keeping its route"
    );
    Some(recorded_pid)
}

/// Dispatch a request. `subscribe` is intercepted by the socket loop (it owns
/// the per-client subscription); everything else lands here.
pub async fn dispatch(shared: &Shared, method: &str, params: Value) -> Result<Value, RpcError> {
    match method {
        "daemon.info" => Ok(json!({
            "version": env!("CARGO_PKG_VERSION"),
            "pid": std::process::id(),
            "data_dir": shared.dirs.data.display().to_string(),
            "seq": shared.read(|s| s.seq()),
            "time": now_iso(),
        })),

        // ----- agents ------------------------------------------------------
        "agent.register" => {
            let id = p_str(&params, "id");
            let name = p_str(&params, "name");
            let task = p_str(&params, "task");
            let workspace = p_str(&params, "workspace");
            let run_pid = p_u64(&params, "run_pid").map(|p| p as u32);
            let live_incumbent =
                incumbent_route_live(shared, id.as_deref(), name.as_deref(), &workspace, run_pid)
                    .await;
            // Registering under an id *alone* against a live incumbent is
            // impersonation, not a reconnect: only that agent's own session
            // knows its id, so a second process presenting nothing else
            // inherited it from somewhere (t-4593a4d222d6). Retaining the route
            // is not enough — the caller would still get the record, go Online
            // under it, and then drain that agent's mailbox and nudge its card.
            // Refuse instead.
            //
            // A register that also carries a `name` keeps today's behaviour
            // (route retained, registration accepted): the bridge legitimately
            // respawns a definition's instance by name while a wedged
            // predecessor is still alive, a name is public anyway, and such a
            // session sends its learned id beside that name on every reconnect
            // so a rename cannot fork a duplicate record.
            if let (Some(id), None, Some(incumbent)) = (&id, &name, live_incumbent) {
                return Err(RpcError::conflict(format!(
                    "agent '{id}' already has a live session (pid {incumbent}); refusing an \
                     id-based registration from pid {} — register by name to take over",
                    run_pid.map_or_else(|| "?".to_string(), |p| p.to_string()),
                )));
            }
            let route_retained = live_incumbent.is_some();
            let agent = shared.mutate(|s| match task.as_deref() {
                Some(task_id) => s.register_agent_for_task(RegisterAgentForTaskParams {
                    id: id.as_deref(),
                    name: name.as_deref(),
                    workspace: workspace.clone().ok_or_else(|| {
                        StoreError::Invalid("task-owned registration needs 'workspace'".into())
                    })?,
                    harness: p_str(&params, "harness"),
                    cwd: p_str(&params, "cwd"),
                    run_pid,
                    run_socket: p_str(&params, "run_socket"),
                    task_id,
                    definition: p_str(&params, "definition"),
                    incumbent_route_live: route_retained,
                }),
                None => s.register_agent(RegisterAgentParams {
                    id: id.as_deref(),
                    name: name.as_deref(),
                    workspace: workspace.clone(),
                    harness: p_str(&params, "harness"),
                    cwd: p_str(&params, "cwd"),
                    run_pid,
                    run_socket: p_str(&params, "run_socket"),
                    incumbent_route_live: route_retained,
                }),
            })?;
            if let Some(socket) = agent.run_socket.clone() {
                tokio::spawn(monitor::monitor_state(
                    shared.clone(),
                    agent.id.clone(),
                    socket,
                ));
            }
            Ok(json!({"agent": agent, "route_retained": route_retained}))
        }
        "agent.deregister" => {
            let key = p_str_req(&params, "id")?;
            let agent = shared.mutate(|s| s.deregister_agent(&key))?;
            Ok(json!({"agent": agent}))
        }
        "agent.remove" => {
            let key = p_str_req(&params, "id")?;
            let agent = shared.read(|s| s.resolve_agent(&key).cloned())?;
            let agent = shared.mutate(|s| s.remove_agent(&agent.id))?;
            Ok(json!({"agent": agent}))
        }
        "agent.release_task" => {
            let id = p_str_req(&params, "id")?;
            let task = p_str_req(&params, "task")?;
            let released = shared.mutate(|s| s.release_task(&task, &id))?;
            Ok(json!({"released": released}))
        }
        "agent.list" => {
            let workspace = p_str(&params, "workspace");
            let agents = shared.read(|s| {
                s.agents()
                    .iter()
                    .filter(|a| {
                        workspace
                            .as_deref()
                            .is_none_or(|w| a.workspace.as_deref() == Some(w))
                    })
                    .cloned()
                    .collect::<Vec<_>>()
            });
            Ok(json!({"agents": agents}))
        }
        "agent.definitions.reconcile" => {
            let workspace = p_str_req(&params, "workspace")?;
            let definitions = p_str_vec(&params, "definitions")
                .ok_or_else(|| RpcError::invalid_params("missing 'definitions'"))?;
            let agents =
                shared.mutate(|s| s.reconcile_definition_mailboxes(&workspace, &definitions))?;
            Ok(json!({"agents": agents}))
        }
        "agent.get" => {
            let key = p_str_req(&params, "id")?;
            let agent = shared.read(|s| s.resolve_agent(&key).cloned())?;
            Ok(json!({"agent": agent}))
        }

        // ----- boards --------------------------------------------------------
        "board.get" => {
            let board = p_str_req(&params, "board")?;
            // Lazily create a workspace's default board on first view (a
            // no-op mutate when it already exists — commit only saves when
            // events are pending). `create:false` looks up strictly, which
            // callers addressing an extra (`b-…`) board should use.
            if p_bool(&params, "create").unwrap_or(true) {
                shared.mutate(|s| s.ensure_board(&board))?;
            }
            Ok(shared.read(|s| s.board(&board))?)
        }
        "board.list" => {
            let workspace = p_str(&params, "workspace");
            // Listing a workspace's boards materializes its default board, so
            // the list is never empty (same laziness as board.get).
            if let Some(w) = &workspace {
                shared.mutate(|s| s.ensure_board(w))?;
            }
            Ok(json!({"boards": shared.read(|s| s.boards(workspace.as_deref()))}))
        }
        "board.create" => {
            let workspace = p_str_req(&params, "workspace")?;
            let name = p_str_req(&params, "name")?;
            let board = shared.mutate(|s| s.create_board(&workspace, &name))?;
            Ok(json!({"board": board}))
        }
        "board.update" => {
            let id = p_str_req(&params, "id")?;
            let name = p_str_req(&params, "name")?;
            let board = shared.mutate(|s| s.rename_board(&id, &name))?;
            Ok(json!({"board": board}))
        }
        "board.delete" => {
            let board = p_str_req(&params, "board")?;
            shared.mutate(|s| s.delete_board(&board))?;
            Ok(json!({"deleted": board}))
        }
        "workspace.delete" => {
            let workspace = p_str_req(&params, "workspace")?;
            let deleted = shared.mutate(|s| s.delete_workspace_boards(&workspace))?;
            Ok(json!({"deleted": deleted}))
        }

        // ----- defaults ------------------------------------------------------
        "defaults.get" => Ok(json!({
            "columns": shared.read(|s| s.default_columns().to_vec()),
            "tags": shared.read(|s| s.default_tags().to_vec()),
        })),
        "defaults.set" => {
            let raw = params
                .get("columns")
                .cloned()
                .ok_or_else(|| RpcError::invalid_params("missing 'columns'"))?;
            let columns: Vec<DefaultColumn> = serde_json::from_value(raw).map_err(|e| {
                RpcError::invalid_params(format!(
                    "invalid 'columns' (want [{{name, description?}}]): {e}"
                ))
            })?;
            shared.mutate(|s| s.set_default_columns(columns))?;
            if let Some(raw) = params.get("tags") {
                let tags: Vec<DefaultTag> = serde_json::from_value(raw.clone())
                    .map_err(|e| RpcError::invalid_params(format!("invalid 'tags': {e}")))?;
                shared.mutate(|s| s.set_default_tags(tags))?;
            }
            Ok(json!({
                "columns": shared.read(|s| s.default_columns().to_vec()),
                "tags": shared.read(|s| s.default_tags().to_vec()),
            }))
        }

        "defaults.tags.set" => {
            let raw = params
                .get("tags")
                .cloned()
                .ok_or_else(|| RpcError::invalid_params("missing 'tags'"))?;
            let tags: Vec<DefaultTag> = serde_json::from_value(raw)
                .map_err(|e| RpcError::invalid_params(format!("invalid 'tags': {e}")))?;
            shared.mutate(|s| s.set_default_tags(tags))?;
            Ok(json!({"tags": shared.read(|s| s.default_tags().to_vec())}))
        }

        // ----- columns -----------------------------------------------------
        "column.list" => {
            let board = p_str_req(&params, "board")?;
            Ok(json!({"columns": shared.read(|s| s.columns(&board))}))
        }
        "column.create" => {
            let board = p_str_req(&params, "board")?;
            let name = p_str_req(&params, "name")?;
            let after = p_str(&params, "after");
            let description = p_str(&params, "description").unwrap_or_default();
            let transitions = p_nullable_str_vec(&params, "transitions")?.flatten();
            let agent = p_str(&params, "agent");
            let script = p_str(&params, "script");
            let max_tasks = p_u64(&params, "max_tasks").map(|m| m as u32);
            let col = shared.mutate(|s| {
                s.create_column(CreateColumnParams {
                    board: &board,
                    name: &name,
                    after: after.as_deref(),
                    description: description.clone(),
                    transitions: transitions.clone(),
                    agent: agent.clone(),
                    script: script.clone(),
                    max_tasks,
                })
            })?;
            Ok(json!({"column": col}))
        }
        "column.update" => {
            let id = p_str_req(&params, "id")?;
            let order = p_u64(&params, "order").map(|o| o as u32);
            // `transitions: null` / `agent: null` / `script: null` /
            // `max_tasks: null` clear;
            // absent leaves alone.
            let transitions = p_nullable_str_vec(&params, "transitions")?;
            let agent = p_nullable_str(&params, "agent");
            let script = p_nullable_str(&params, "script");
            let max_tasks = params
                .get("max_tasks")
                .map(|v| v.as_u64().map(|m| m as u32));
            let col = shared.mutate(|s| {
                s.update_column(
                    &id,
                    UpdateColumnParams {
                        name: p_str(&params, "name"),
                        description: p_str(&params, "description"),
                        transitions: transitions.clone(),
                        order,
                        agent: agent.clone(),
                        script: script.clone(),
                        max_tasks,
                    },
                )
            })?;
            Ok(json!({"column": col}))
        }
        "column.delete" => {
            let id = p_str_req(&params, "id")?;
            let col = shared.mutate(|s| s.delete_column(&id))?;
            Ok(json!({"column": col}))
        }

        // ----- tags --------------------------------------------------------
        "tag.list" => {
            let board = p_str_req(&params, "board")?;
            Ok(json!({"tags": shared.read(|s| s.tags(&board))}))
        }
        "tag.create" => {
            let board = p_str_req(&params, "board")?;
            let name = p_str_req(&params, "name")?;
            let color = p_str_req(&params, "color")?;
            let tag = shared.mutate(|s| s.create_tag(&board, &name, &color))?;
            Ok(json!({"tag": tag}))
        }
        "tag.update" => {
            let id = p_str_req(&params, "id")?;
            let tag = shared
                .mutate(|s| s.update_tag(&id, p_str(&params, "name"), p_str(&params, "color")))?;
            Ok(json!({"tag": tag}))
        }
        "tag.delete" => {
            let id = p_str_req(&params, "id")?;
            let tag = shared.mutate(|s| s.delete_tag(&id))?;
            Ok(json!({"tag": tag}))
        }
        "tag.add_defaults" => {
            let board = p_str_req(&params, "board")?;
            let tags = shared.mutate(|s| s.add_default_tags(&board))?;
            Ok(json!({"tags": tags}))
        }
        "repository.reconcile" => {
            let board = p_str_req(&params, "board")?;
            let repositories = p_str_vec(&params, "repositories").unwrap_or_default();
            let cleared = shared.mutate(|s| s.reconcile_repositories(&board, &repositories))?;
            Ok(json!({"cleared": cleared}))
        }

        // ----- tasks ---------------------------------------------------------
        "task.create" => {
            let board = p_str_req(&params, "board")?;
            let title = p_str_req(&params, "title")?;
            let column = p_str(&params, "column");
            let task = shared.mutate(|s| {
                s.create_task_with_metadata(CreateTaskParams {
                    board: &board,
                    title: &title,
                    description: p_str(&params, "description").unwrap_or_default(),
                    parent: p_str(&params, "parent"),
                    column: column.as_deref(),
                    repository: p_str(&params, "repository"),
                    tags: p_str_vec(&params, "tags").unwrap_or_default(),
                })
            })?;
            Ok(json!({"task": task}))
        }
        "task.get" => {
            let id = p_str_req(&params, "id")?;
            let with_children = p_bool(&params, "with_children").unwrap_or(true);
            shared.read(|s| {
                let task = s
                    .task(&id)
                    .ok_or_else(|| RpcError::from(StoreError::NotFound(format!("no task '{id}'"))))?
                    .clone();
                // The board's workspace, so callers don't have to know the
                // board→workspace mapping (board id != workspace id for
                // extra boards).
                let workspace = s.board_workspace(&task.board);
                let mut out = json!({"task": task, "workspace": workspace});
                if with_children {
                    let children: Vec<_> = s
                        .tasks()
                        .iter()
                        .filter(|t| t.parent.as_deref() == Some(id.as_str()))
                        .cloned()
                        .collect();
                    out["children"] = to_value(&children);
                }
                Ok(out)
            })
        }
        "task.list" => {
            let board = p_str(&params, "board");
            let column = p_str(&params, "column");
            let assignee = p_str(&params, "assignee");
            let parent = p_str(&params, "parent");
            // Archived cards are off the board, so they are out of the default
            // listing: `archived: true` returns only them (newest first),
            // `include_archived: true` returns both and wins over `archived`.
            // The one caller that needs both is the bridge's orphan-worktree
            // sweep, which must keep seeing an archived card's worktree as
            // claimed.
            let archived_only = p_bool(&params, "archived").unwrap_or(false);
            let include_archived = p_bool(&params, "include_archived").unwrap_or(false);
            let tasks = shared.read(|s| {
                // Column keys may be names; they only make sense with a board.
                let column_id = column.as_deref().map(|k| {
                    board
                        .as_deref()
                        .and_then(|b| s.resolve_column(b, k))
                        .map(|c| c.id.clone())
                        .unwrap_or_else(|| k.to_string())
                });
                let assignee_id = assignee.as_deref().map(|k| {
                    s.resolve_agent(k)
                        .map(|a| a.id.clone())
                        .unwrap_or_else(|_| k.to_string())
                });
                let mut tasks = s
                    .tasks()
                    .iter()
                    .filter(|t| board.as_deref().is_none_or(|b| t.board == b))
                    .filter(|t| column_id.as_deref().is_none_or(|c| t.column == c))
                    .filter(|t| {
                        assignee_id
                            .as_deref()
                            .is_none_or(|a| t.assignee.as_deref() == Some(a))
                    })
                    .filter(|t| {
                        parent
                            .as_deref()
                            .is_none_or(|p| t.parent.as_deref() == Some(p))
                    })
                    .filter(|t| include_archived || t.archived_at.is_some() == archived_only)
                    .cloned()
                    .collect::<Vec<_>>();
                // Only the archives view is re-ordered; the default listing's
                // order (store order) must not change.
                if archived_only && !include_archived {
                    tasks.sort_by(|a, b| b.archived_at.cmp(&a.archived_at).then(a.id.cmp(&b.id)));
                }
                tasks
            });
            Ok(json!({"tasks": tasks}))
        }
        "task.archive_column" => {
            // A column id, or a name when `board` is given too — same
            // resolution `task.list` does for its column filter.
            let key = p_str_req(&params, "column")?;
            let board = p_str(&params, "board");
            let outcome = shared.mutate(|s| {
                let column_id = board
                    .as_deref()
                    .and_then(|b| s.resolve_column(b, &key))
                    .map(|c| c.id.clone())
                    .unwrap_or_else(|| key.clone());
                s.archive_column(&column_id)
            })?;
            let skipped: Vec<Value> = outcome
                .skipped
                .iter()
                .map(|s| json!({"task": s.task, "reason": s.reason}))
                .collect();
            Ok(json!({"archived": outcome.archived.len(), "skipped": skipped}))
        }
        "task.unarchive" => {
            let id = p_str_req(&params, "id")?;
            let tasks = shared.mutate(|s| s.unarchive_task(&id))?;
            Ok(json!({"unarchived": tasks.len(), "tasks": tasks}))
        }
        "task.update" => {
            let id = p_str_req(&params, "id")?;
            let task = shared.mutate(|s| {
                s.update_task(
                    &id,
                    p_str(&params, "title"),
                    p_str(&params, "description"),
                    p_nullable_str(&params, "repository"),
                    p_str_vec(&params, "tags"),
                )
            })?;
            Ok(json!({"task": task}))
        }
        "task.move" => {
            let id = p_str_req(&params, "id")?;
            let to = p_str_req(&params, "to")?;
            let task = shared.mutate(|s| s.move_task(&id, &to))?;
            Ok(json!({"task": task}))
        }
        "task.done" => {
            let id = p_str_req(&params, "id")?;
            let task = shared.mutate(|s| s.complete_task(&id))?;
            Ok(json!({"task": task}))
        }
        "task.block" => {
            let id = p_str_req(&params, "id")?;
            let reason = p_str_req(&params, "reason")?;
            let author = p_str(&params, "author").unwrap_or_else(|| ACTOR_USER.into());
            let task = shared.mutate(|s| s.block_task(&id, &reason, &author))?;
            Ok(json!({"task": task}))
        }
        "task.unblock" => {
            let id = p_str_req(&params, "id")?;
            let author = p_str(&params, "author").unwrap_or_else(|| ACTOR_USER.into());
            let task = shared.mutate(|s| s.unblock_task(&id, &author))?;
            Ok(json!({"task": task}))
        }
        "task.question.add" => {
            let id = p_str_req(&params, "id")?;
            let prompt = p_str_req(&params, "prompt")?;
            let kind = QuestionKind::parse(&p_str(&params, "kind").unwrap_or("freetext".into()))
                .map_err(RpcError::invalid_params)?;
            let options = p_str_vec(&params, "options").unwrap_or_default();
            let author = p_str(&params, "author").unwrap_or_else(|| ACTOR_USER.into());
            let task =
                shared.mutate(|s| s.add_question(&id, &author, &prompt, kind, options.clone()))?;
            Ok(json!({"task": task}))
        }
        "task.question.answer" => {
            let id = p_str_req(&params, "id")?;
            let raw = params
                .get("answers")
                .cloned()
                .ok_or_else(|| RpcError::invalid_params("missing 'answers'"))?;
            let answers: Vec<AnswerInput> = serde_json::from_value(raw).map_err(|e| {
                RpcError::invalid_params(format!(
                    "invalid 'answers' (want [{{question, selected?, text?, follow_up?}}]): {e}"
                ))
            })?;
            let author = p_str(&params, "author").unwrap_or_else(|| ACTOR_USER.into());
            let task = shared.mutate(|s| s.answer_questions(&id, answers.clone(), &author))?;
            Ok(json!({"task": task}))
        }
        "task.assign" => {
            let id = p_str_req(&params, "id")?;
            let agent = p_str_req(&params, "agent")?;
            let task = shared.mutate(|s| s.assign_task(&id, &agent))?;
            Ok(json!({"task": task}))
        }
        "task.assign_with_notice" => {
            let id = p_str_req(&params, "id")?;
            let agent = p_str_req(&params, "agent")?;
            let notice = p_str_req(&params, "notice")?;
            let (task, message) =
                shared.mutate(|s| s.assign_task_with_notice(&id, &agent, &notice))?;
            Ok(json!({"task": task, "message": message}))
        }
        "task.unassign" => {
            let id = p_str_req(&params, "id")?;
            let task = shared.mutate(|s| s.unassign_task(&id))?;
            Ok(json!({"task": task}))
        }
        "task.reassign" => {
            let id = p_str_req(&params, "id")?;
            let board = p_str_req(&params, "board")?;
            let author = p_str(&params, "author").unwrap_or_else(|| ACTOR_USER.into());
            let task = shared.mutate(|s| s.reassign_task(&id, &board, &author))?;
            Ok(json!({"task": task}))
        }
        "task.delete" => {
            let id = p_str_req(&params, "id")?;
            let recurse = p_bool(&params, "recurse").unwrap_or(false);
            shared.mutate(|s| s.delete_task(&id, recurse))?;
            Ok(json!({"deleted": id}))
        }
        "task.worklog.append" => {
            let id = p_str_req(&params, "id")?;
            let text = p_str_req(&params, "text")?;
            let author = p_str(&params, "author").unwrap_or_else(|| ACTOR_USER.into());
            let task = match params.get("attachment") {
                None | Some(Value::Null) => {
                    shared.mutate(|s| s.worklog_append(&id, &author, &text))?
                }
                Some(att) => {
                    let file_key = p_str(att, "file");
                    let new_file = match p_bytes_b64(att, "data")? {
                        Some(bytes) => Some(NewAttachment {
                            name: p_str_req(att, "name")?,
                            mime: p_str(att, "mime"),
                            bytes,
                        }),
                        None => None,
                    };
                    shared.mutate(|s| {
                        s.worklog_append_file(&id, &author, &text, file_key.as_deref(), new_file)
                    })?
                }
            };
            Ok(json!({"task": task}))
        }
        "task.attachment.add" => {
            let id = p_str_req(&params, "id")?;
            let name = p_str_req(&params, "name")?;
            let data = p_bytes_b64(&params, "data")?
                .ok_or_else(|| RpcError::invalid_params("missing 'data'"))?;
            let mime = p_str(&params, "mime");
            let author = p_str(&params, "author").unwrap_or_else(|| ACTOR_USER.into());
            let (task, attachment) =
                shared.mutate(|s| s.attachment_add(&id, &name, mime, &data, &author))?;
            Ok(json!({"task": task, "attachment": attachment}))
        }
        "task.attachment.list" => {
            let id = p_str_req(&params, "id")?;
            let attachments = shared.read(|s| {
                s.task(&id)
                    .map(|t| t.attachments.clone())
                    .ok_or_else(|| StoreError::NotFound(format!("no task '{id}'")))
            })?;
            Ok(json!({"attachments": attachments}))
        }
        "task.attachment.get" => {
            use base64::Engine;
            let id = p_str_req(&params, "id")?;
            let file = p_str_req(&params, "file")?;
            let (attachment, bytes) = shared.read(|s| s.attachment_read(&id, &file))?;
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            Ok(json!({"attachment": attachment, "data": data}))
        }
        "task.attachment.update" => {
            let id = p_str_req(&params, "id")?;
            let file = p_str_req(&params, "file")?;
            let name = p_str(&params, "name");
            let mime = p_str(&params, "mime");
            let data = p_bytes_b64(&params, "data")?;
            let author = p_str(&params, "author").unwrap_or_else(|| ACTOR_USER.into());
            let (task, attachment) = shared.mutate(|s| {
                s.attachment_update(&id, &file, name.as_deref(), mime, data.as_deref(), &author)
            })?;
            Ok(json!({"task": task, "attachment": attachment}))
        }
        "task.attachment.remove" => {
            let id = p_str_req(&params, "id")?;
            let file = p_str_req(&params, "file")?;
            let author = p_str(&params, "author").unwrap_or_else(|| ACTOR_USER.into());
            let (task, removed) = shared.mutate(|s| s.attachment_remove(&id, &file, &author))?;
            Ok(json!({"task": task, "removed": removed}))
        }
        "task.session.set" => {
            let id = p_str_req(&params, "id")?;
            let definition = p_str_req(&params, "definition")?;
            let session_id = p_str_req(&params, "session_id")?;
            let task = shared.mutate(|s| s.set_agent_session(&id, &definition, &session_id))?;
            Ok(json!({"task": task}))
        }
        "task.worklog.attach_chat" => {
            let id = p_str_req(&params, "id")?;
            let text = p_str_req(&params, "text")?;
            let log_id = p_str_req(&params, "log_id")?;
            let author = p_str(&params, "author").unwrap_or_else(|| ACTOR_SYSTEM.into());
            // Every chat log gets its own id, so the store's dedupe can't tell
            // a stray apart, and it inherits ACIDDOG_TASK_TASK/_AGENT so it
            // passes every identity check the record can make. The caller's
            // pid is the only discriminator: a caller that names an agent
            // whose record points at a different session is not that session.
            // Absent identity → accept (older callers, and the CLI).
            if let (Some(agent), Some(pid)) = (p_str(&params, "agent"), p_u64(&params, "run_pid"))
                && let Some(recorded) = shared.read(|s| s.agent(&agent).and_then(|a| a.run_pid))
                && recorded != pid as u32
            {
                tracing::debug!(
                    %agent, task = %id, recorded_pid = recorded, caller_pid = pid,
                    "ignoring attach_chat from a process that is not the agent's session"
                );
                let task = shared
                    .read(|s| s.task(&id).cloned())
                    .ok_or_else(|| StoreError::NotFound(format!("no task '{id}'")))?;
                return Ok(json!({"task": task}));
            }
            let task = shared.mutate(|s| s.worklog_attach_chat(&id, &author, &text, &log_id))?;
            Ok(json!({"task": task}))
        }

        // ----- mail ----------------------------------------------------------
        "mail.send" => {
            let to_key = p_str_req(&params, "to")?;
            let body = p_str_req(&params, "body")?;
            let from = p_str(&params, "from").unwrap_or_else(|| ACTOR_USER.into());
            let to = resolve_mailbox(shared, &to_key)?;
            let mut attachments = Vec::new();
            if let Some(entries) = params.get("attachments").and_then(Value::as_array) {
                for entry in entries {
                    let bytes = p_bytes_b64(entry, "data")?
                        .ok_or_else(|| RpcError::invalid_params("attachment missing 'data'"))?;
                    attachments.push(NewAttachment {
                        name: p_str_req(entry, "name")?,
                        mime: p_str(entry, "mime"),
                        bytes,
                    });
                }
            }
            let msg = shared.mutate(|s| {
                s.send_mail_ext(NewMessage {
                    from,
                    to,
                    task: p_str(&params, "task"),
                    subject: p_str(&params, "subject"),
                    body,
                    attachments,
                })
            })?;
            Ok(json!({"message": msg}))
        }
        "mail.list" => {
            let mailbox = resolve_mailbox(shared, &p_str_req(&params, "mailbox")?)?;
            let unread_only = p_bool(&params, "unread_only").unwrap_or(false);
            Ok(json!({"messages": shared.read(|s| s.list_mail(&mailbox, unread_only))}))
        }
        "mail.thread" => {
            let agent = resolve_mailbox(shared, &p_str_req(&params, "agent")?)?;
            Ok(json!({"messages": shared.read(|s| s.thread(&agent))}))
        }
        "mail.ack" => {
            let ids = p_str_vec(&params, "ids")
                .ok_or_else(|| RpcError::invalid_params("missing 'ids'"))?;
            let acked = shared.mutate(|s| s.ack_mail(&ids))?;
            Ok(json!({"acked": acked}))
        }
        "mail.archive" => {
            let ids = p_str_vec(&params, "ids")
                .ok_or_else(|| RpcError::invalid_params("missing 'ids'"))?;
            let archived = shared.mutate(|s| s.archive_mail(&ids))?;
            Ok(json!({"archived": archived}))
        }
        "mail.unarchive" => {
            let ids = p_str_vec(&params, "ids")
                .ok_or_else(|| RpcError::invalid_params("missing 'ids'"))?;
            let unarchived = shared.mutate(|s| s.unarchive_mail(&ids))?;
            Ok(json!({"unarchived": unarchived}))
        }
        "mail.attachment.get" => {
            use base64::Engine;
            let message = p_str_req(&params, "message")?;
            let file = p_str_req(&params, "file")?;
            let (attachment, bytes) = shared.read(|s| s.mail_attachment_read(&message, &file))?;
            let data = base64::engine::general_purpose::STANDARD.encode(bytes);
            Ok(json!({"attachment": attachment, "data": data}))
        }
        "mail.prune" => {
            // Config's prune_days is the default; an explicit param wins.
            let days =
                p_u64(&params, "older_than_days").unwrap_or(shared.config.prune_days as u64) as u32;
            let pruned = shared.mutate(|s| s.prune_mail(days))?;
            Ok(json!({"pruned": pruned}))
        }
        "mail.unread" => Ok(json!({"counts": shared.read(|s| s.unread_counts())})),

        // ----- chat ----------------------------------------------------------
        "chat.create" => {
            let workspace = p_str_req(&params, "workspace")?;
            let title = p_str_req(&params, "title")?;
            let participants = p_str_vec(&params, "participants")
                .ok_or_else(|| RpcError::invalid_params("missing 'participants'"))?;
            let chat = shared.mutate(|s| s.create_chat(&workspace, &title, &participants))?;
            Ok(json!({"chat": chat}))
        }
        "chat.list" => {
            let workspace = p_str(&params, "workspace");
            let open_only = p_bool(&params, "open_only").unwrap_or(false);
            Ok(json!({"chats": shared.read(|s| s.chats(workspace.as_deref(), open_only))}))
        }
        "chat.get" => {
            let id = p_str_req(&params, "id")?;
            shared.read(|s| {
                let chat = s.chat(&id).cloned().map_err(RpcError::from)?;
                Ok(json!({"chat": chat, "messages": s.chat_messages(&id)}))
            })
        }
        "chat.post" => {
            let id = p_str_req(&params, "id")?;
            let body = p_str_req(&params, "body")?;
            let from = p_str(&params, "from").unwrap_or_else(|| ACTOR_USER.into());
            let msg = shared.mutate(|s| s.post_chat(&id, &from, &body))?;
            Ok(json!({"message": msg}))
        }
        // Chat's own delivery channel: participants poll their cursor instead
        // of receiving mail, so chat never queues behind mail or ticket work.
        "chat.pending" => {
            let workspace = p_str_req(&params, "workspace")?;
            let participant = p_str_req(&params, "participant")?;
            let chat = p_str(&params, "chat");
            let pending =
                shared.read(|s| s.chat_pending(&workspace, &participant, chat.as_deref()));
            Ok(json!({"pending": pending}))
        }
        "chat.ack" => {
            let chat = p_str_req(&params, "chat")?;
            let participant = p_str_req(&params, "participant")?;
            let message = p_str_req(&params, "message")?;
            shared.mutate(|s| s.ack_chat(&chat, &participant, &message))?;
            Ok(json!({"ok": true}))
        }
        "chat.close" => {
            let id = p_str_req(&params, "id")?;
            let chat = shared.mutate(|s| s.close_chat(&id))?;
            Ok(json!({"chat": chat}))
        }

        _ => Err(RpcError::method_not_found(method)),
    }
}

/// Resolve `user` or an agent id/name to a mailbox key.
fn resolve_mailbox(shared: &Shared, key: &str) -> Result<String, RpcError> {
    if key == ACTOR_USER {
        return Ok(key.to_string());
    }
    shared
        .read(|s| s.resolve_agent(key).map(|a| a.id.clone()))
        .map_err(RpcError::from)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::daemon::store::Store;
    use crate::dirs::Dirs;
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex as StdMutex};
    use tokio::sync::broadcast;

    /// An in-process `Shared` against a temp tree — no socket, no daemon.
    fn shared_with(config: Config) -> (tempfile::TempDir, Shared) {
        let tmp = tempfile::TempDir::new().unwrap();
        let store = Store::load_or_init(&tmp.path().join("state.json")).unwrap();
        let (events, _) = broadcast::channel(64);
        let dirs = Dirs {
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
            state: tmp.path().join("state"),
            runtime: tmp.path().join("run"),
        };
        let shared = Shared {
            store: Arc::new(StdMutex::new(store)),
            events,
            dirs: Arc::new(dirs),
            config: Arc::new(config),
            monitors: Arc::new(StdMutex::new(HashSet::new())),
        };
        (tmp, shared)
    }

    fn shared() -> (tempfile::TempDir, Shared) {
        shared_with(Config::default())
    }

    #[tokio::test]
    async fn unknown_method_is_method_not_found() {
        let (_tmp, sh) = shared();
        let err = dispatch(&sh, "task.explode", json!({})).await.unwrap_err();
        assert_eq!(err.code, -32601);
        assert!(err.message.contains("task.explode"), "{}", err.message);
    }

    #[tokio::test]
    async fn missing_or_malformed_params_are_invalid_params() {
        let (_tmp, sh) = shared();
        for (method, params, want) in [
            ("task.create", json!({}), "missing 'board'"),
            ("task.create", json!({"board": "ws1"}), "missing 'title'"),
            (
                "task.attachment.add",
                json!({"id": "t-x"}),
                "missing 'name'",
            ),
            (
                "task.attachment.add",
                json!({"id": "t-x", "name": "a.txt"}),
                "missing 'data'",
            ),
            (
                "task.attachment.add",
                json!({"id": "t-x", "name": "a.txt", "data": "not base64!!"}),
                "not valid base64",
            ),
            (
                "task.attachment.get",
                json!({"id": "t-x"}),
                "missing 'file'",
            ),
            (
                "task.attachment.remove",
                json!({"id": "t-x"}),
                "missing 'file'",
            ),
            ("mail.ack", json!({}), "missing 'ids'"),
            ("chat.create", json!({}), "missing 'workspace'"),
            (
                "chat.create",
                json!({"workspace": "ws1", "title": "t"}),
                "missing 'participants'",
            ),
            ("chat.post", json!({"id": "ch-x"}), "missing 'body'"),
            ("chat.close", json!({}), "missing 'id'"),
            (
                "agent.definitions.reconcile",
                json!({"workspace": "ws1"}),
                "missing 'definitions'",
            ),
            ("defaults.set", json!({}), "missing 'columns'"),
            ("task.archive_column", json!({}), "missing 'column'"),
            ("task.unarchive", json!({}), "missing 'id'"),
        ] {
            let err = dispatch(&sh, method, params).await.unwrap_err();
            assert_eq!(err.code, -32602, "{method}: {}", err.message);
            assert!(err.message.contains(want), "{method}: {}", err.message);
        }
        // Wrong-type params are refused too.
        let err = dispatch(&sh, "column.update", json!({"id": "c-x", "transitions": 5}))
            .await
            .unwrap_err();
        assert_eq!(err.code, -32602, "{}", err.message);
        assert!(err.message.contains("array of strings"), "{}", err.message);
    }

    #[tokio::test]
    async fn board_and_task_dispatch_round_trip() {
        let (_tmp, sh) = shared();
        // board.list materializes the workspace's default board.
        let boards = dispatch(&sh, "board.list", json!({"workspace": "ws1"}))
            .await
            .unwrap();
        assert_eq!(boards["boards"][0]["id"], "ws1");
        let extra = dispatch(
            &sh,
            "board.create",
            json!({"workspace": "ws1", "name": "Extra"}),
        )
        .await
        .unwrap();
        assert!(extra["board"]["id"].as_str().unwrap().starts_with("b-"));
        let task = dispatch(
            &sh,
            "task.create",
            json!({"board": "ws1", "title": "wire the rpc tests"}),
        )
        .await
        .unwrap();
        let id = task["task"]["id"].as_str().unwrap().to_string();
        let got = dispatch(&sh, "task.get", json!({"id": id})).await.unwrap();
        assert_eq!(got["task"]["title"], "wire the rpc tests");
        assert_eq!(got["workspace"], "ws1");
        assert_eq!(got["children"], json!([]));
    }

    /// `task.list` defaults to the active cards; `archived: true` returns only
    /// the filed ones (newest first) and `include_archived: true` returns both.
    #[tokio::test]
    async fn task_list_partitions_active_and_archived() {
        let (_tmp, sh) = shared();
        // Materialize ws1's default board (and its Done column).
        dispatch(&sh, "board.list", json!({"workspace": "ws1"}))
            .await
            .unwrap();
        let ids = |v: &Value| -> Vec<String> {
            v["tasks"]
                .as_array()
                .unwrap()
                .iter()
                .map(|t| t["id"].as_str().unwrap().to_string())
                .collect()
        };
        let mk = async |title: &str| -> String {
            dispatch(
                &sh,
                "task.create",
                json!({"board": "ws1", "title": title, "column": "Done"}),
            )
            .await
            .unwrap()["task"]["id"]
                .as_str()
                .unwrap()
                .to_string()
        };
        let first = mk("first").await;
        dispatch(
            &sh,
            "task.archive_column",
            json!({"board": "ws1", "column": "Done"}),
        )
        .await
        .unwrap();
        let second = mk("second").await;
        let out = dispatch(
            &sh,
            "task.archive_column",
            json!({"board": "ws1", "column": "Done"}),
        )
        .await
        .unwrap();
        assert_eq!(out["archived"], 1);
        assert_eq!(out["skipped"], json!([]));
        let live = mk("live").await;

        assert_eq!(
            ids(&dispatch(&sh, "task.list", json!({})).await.unwrap()),
            std::slice::from_ref(&live)
        );
        // Newest archived first — the two batches carry different stamps only
        // when the clock ticks between them, so assert membership plus the
        // absence of the live card rather than a strict order.
        let archived = ids(&dispatch(&sh, "task.list", json!({"archived": true}))
            .await
            .unwrap());
        assert_eq!(archived.len(), 2, "{archived:?}");
        assert!(archived.contains(&first) && archived.contains(&second));
        let both = ids(
            &dispatch(&sh, "task.list", json!({"include_archived": true}))
                .await
                .unwrap(),
        );
        assert_eq!(both.len(), 3, "{both:?}");
        // include_archived wins over archived.
        let both = ids(&dispatch(
            &sh,
            "task.list",
            json!({"archived": true, "include_archived": true}),
        )
        .await
        .unwrap());
        assert_eq!(both.len(), 3, "{both:?}");

        // Unarchive puts a card back in the default listing.
        let restored = dispatch(&sh, "task.unarchive", json!({"id": first}))
            .await
            .unwrap();
        assert_eq!(restored["unarchived"], 1);
        assert_eq!(restored["tasks"][0]["id"], first);
        assert_eq!(
            ids(&dispatch(&sh, "task.list", json!({})).await.unwrap()).len(),
            2
        );

        // An unknown column is a clean not-found, not a silent zero.
        let err = dispatch(&sh, "task.archive_column", json!({"column": "c-nope"}))
            .await
            .unwrap_err();
        assert_eq!(err.code, -32004, "{}", err.message);
    }

    #[tokio::test]
    async fn mail_prune_defaults_to_config_prune_days() {
        // prune_days: 0 makes the config default observable — any acked mail
        // is older than "now minus 0 days".
        let (_tmp, sh) = shared_with(Config { prune_days: 0 });
        dispatch(
            &sh,
            "agent.register",
            json!({"name": "dev", "workspace": "ws1"}),
        )
        .await
        .unwrap();
        let msg = dispatch(&sh, "mail.send", json!({"to": "dev", "body": "hi"}))
            .await
            .unwrap();
        let id = msg["message"]["id"].clone();
        // Unread mail is never pruned…
        let pruned = dispatch(&sh, "mail.prune", json!({})).await.unwrap();
        assert_eq!(pruned["pruned"], 0);
        dispatch(&sh, "mail.ack", json!({"ids": [id]}))
            .await
            .unwrap();
        // …an explicit param wins over the config…
        let pruned = dispatch(&sh, "mail.prune", json!({"older_than_days": 1}))
            .await
            .unwrap();
        assert_eq!(pruned["pruned"], 0);
        // …and without one the config's prune_days applies.
        let pruned = dispatch(&sh, "mail.prune", json!({})).await.unwrap();
        assert_eq!(pruned["pruned"], 1);
    }

    #[tokio::test]
    async fn chat_dispatch_round_trip_over_the_pending_cursor() {
        let (_tmp, sh) = shared();

        // Participants are definition names — no mailbox, no agent row.
        let chat = dispatch(
            &sh,
            "chat.create",
            json!({"workspace": "ws1", "title": "Design review",
                   "participants": ["alice", "bob"]}),
        )
        .await
        .unwrap();
        let id = chat["chat"]["id"].as_str().unwrap().to_string();
        assert!(id.starts_with("ch-"), "{id}");
        assert_eq!(chat["chat"]["status"], "open");

        let pending = |participant: &'static str, chat: Option<&'static str>| {
            let sh = sh.clone();
            let ws = "ws1";
            async move {
                let mut params = json!({"workspace": ws, "participant": participant});
                if let Some(c) = chat {
                    params["chat"] = json!(c);
                }
                dispatch(&sh, "chat.pending", params).await.unwrap()["pending"]
                    .as_array()
                    .cloned()
                    .unwrap()
            }
        };

        // A user post becomes pending for every participant, with no mail.
        let msg = dispatch(&sh, "chat.post", json!({"id": id, "body": "thoughts?"}))
            .await
            .unwrap();
        assert_eq!(msg["message"]["from"], "user");
        let first = msg["message"]["id"].as_str().unwrap().to_string();
        let unread = dispatch(&sh, "mail.unread", json!({})).await.unwrap();
        assert_eq!(
            unread["counts"].as_object().map(|c| c.len()).unwrap_or(0),
            0,
            "chat must not touch mailboxes"
        );
        for who in ["alice", "bob"] {
            let p = pending(who, None).await;
            assert_eq!(p.len(), 1, "{who} should have a pending chat message");
            assert_eq!(p[0]["chat"], id.as_str());
            assert_eq!(p[0]["title"], "Design review");
            assert_eq!(p[0]["message"]["body"], "thoughts?");
        }

        // Acking advances only that participant's cursor.
        dispatch(
            &sh,
            "chat.ack",
            json!({"chat": id, "participant": "alice", "message": first}),
        )
        .await
        .unwrap();
        assert!(pending("alice", None).await.is_empty());
        assert_eq!(pending("bob", None).await.len(), 1);

        // A participant reply is pending for the others, never for its author.
        dispatch(
            &sh,
            "chat.post",
            json!({"id": id, "body": "looks good", "from": "alice"}),
        )
        .await
        .unwrap();
        assert!(pending("alice", None).await.is_empty());
        assert_eq!(pending("bob", None).await.len(), 2);

        // Non-participants cannot post or ack.
        let err = dispatch(
            &sh,
            "chat.post",
            json!({"id": id, "body": "hi", "from": "nobody"}),
        )
        .await
        .unwrap_err();
        assert!(err.message.contains("not a participant"), "{}", err.message);
        let err = dispatch(
            &sh,
            "chat.ack",
            json!({"chat": id, "participant": "nobody", "message": first}),
        )
        .await
        .unwrap_err();
        assert!(err.message.contains("not a participant"), "{}", err.message);

        // chat.get returns the thread in order, authored by definition name.
        let got = dispatch(&sh, "chat.get", json!({"id": id})).await.unwrap();
        let messages = got["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["body"], "thoughts?");
        assert_eq!(messages[1]["from"], "alice");

        // Close: delivery stops, further posts are refused, open_only hides it.
        dispatch(&sh, "chat.close", json!({"id": id}))
            .await
            .unwrap();
        assert!(pending("bob", None).await.is_empty());
        let err = dispatch(&sh, "chat.post", json!({"id": id, "body": "late"}))
            .await
            .unwrap_err();
        assert!(err.message.contains("closed"), "{}", err.message);
        let err = dispatch(&sh, "chat.close", json!({"id": id}))
            .await
            .unwrap_err();
        assert!(err.message.contains("already closed"), "{}", err.message);
        let open = dispatch(
            &sh,
            "chat.list",
            json!({"workspace": "ws1", "open_only": true}),
        )
        .await
        .unwrap();
        assert_eq!(open["chats"].as_array().unwrap().len(), 0);
        let all = dispatch(&sh, "chat.list", json!({"workspace": "ws1"}))
            .await
            .unwrap();
        assert_eq!(all["chats"].as_array().unwrap().len(), 1);
        assert_eq!(all["chats"][0]["status"], "closed");
    }

    #[tokio::test]
    async fn chat_pending_scopes_to_a_single_chat_for_dedicated_instances() {
        let (_tmp, sh) = shared();
        let make = |title: &'static str| {
            let sh = sh.clone();
            async move {
                dispatch(
                    &sh,
                    "chat.create",
                    json!({"workspace": "ws1", "title": title, "participants": ["alice"]}),
                )
                .await
                .unwrap()["chat"]["id"]
                    .as_str()
                    .unwrap()
                    .to_string()
            }
        };
        let a = make("Design review").await;
        let b = make("Standup").await;
        dispatch(&sh, "chat.post", json!({"id": a, "body": "one"}))
            .await
            .unwrap();
        dispatch(&sh, "chat.post", json!({"id": b, "body": "two"}))
            .await
            .unwrap();

        // A standing (pinned) instance polls every chat it is in…
        let all = dispatch(
            &sh,
            "chat.pending",
            json!({"workspace": "ws1", "participant": "alice"}),
        )
        .await
        .unwrap();
        assert_eq!(all["pending"].as_array().unwrap().len(), 2);

        // …while a dedicated per-chat instance sees only its own channel.
        let one = dispatch(
            &sh,
            "chat.pending",
            json!({"workspace": "ws1", "participant": "alice", "chat": a}),
        )
        .await
        .unwrap();
        let one = one["pending"].as_array().unwrap();
        assert_eq!(one.len(), 1);
        assert_eq!(one[0]["chat"], a.as_str());
    }

    #[tokio::test]
    async fn chat_create_validates_participants() {
        let (_tmp, sh) = shared();
        let err = dispatch(
            &sh,
            "chat.create",
            json!({"workspace": "ws1", "title": "t", "participants": []}),
        )
        .await
        .unwrap_err();
        assert!(
            err.message.contains("at least one participant"),
            "{}",
            err.message
        );
        let err = dispatch(
            &sh,
            "chat.create",
            json!({"workspace": "ws1", "title": "t", "participants": ["alice", "alice"]}),
        )
        .await
        .unwrap_err();
        assert!(err.message.contains("duplicate"), "{}", err.message);
        let err = dispatch(
            &sh,
            "chat.create",
            json!({"workspace": "ws1", "title": "t", "participants": ["Not A Slug"]}),
        )
        .await
        .unwrap_err();
        assert!(err.message.contains("invalid name"), "{}", err.message);
    }

    #[tokio::test]
    async fn attachment_dispatch_round_trip() {
        use base64::Engine;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let (_tmp, sh) = shared();
        dispatch(&sh, "board.list", json!({"workspace": "ws1"}))
            .await
            .unwrap();
        let task = dispatch(&sh, "task.create", json!({"board": "ws1", "title": "att"}))
            .await
            .unwrap();
        let id = task["task"]["id"].as_str().unwrap().to_string();

        let added = dispatch(
            &sh,
            "task.attachment.add",
            json!({"id": id, "name": "notes.md", "data": b64(b"# hi")}),
        )
        .await
        .unwrap();
        let fid = added["attachment"]["id"].as_str().unwrap().to_string();
        assert_eq!(added["attachment"]["mime"], "text/markdown");
        assert_eq!(added["task"]["attachments"][0]["name"], "notes.md");

        let listed = dispatch(&sh, "task.attachment.list", json!({"id": id}))
            .await
            .unwrap();
        assert_eq!(listed["attachments"][0]["id"], fid.as_str());

        // Get by name; bytes round-trip.
        let got = dispatch(
            &sh,
            "task.attachment.get",
            json!({"id": id, "file": "notes.md"}),
        )
        .await
        .unwrap();
        assert_eq!(got["data"], b64(b"# hi"));

        let updated = dispatch(
            &sh,
            "task.attachment.update",
            json!({"id": id, "file": fid, "name": "readme.md", "data": b64(b"# hello")}),
        )
        .await
        .unwrap();
        assert_eq!(updated["attachment"]["name"], "readme.md");
        assert_eq!(updated["attachment"]["size"], 7);

        // Worklog append with a reference to the existing file…
        let logged = dispatch(
            &sh,
            "task.worklog.append",
            json!({"id": id, "text": "see file", "attachment": {"file": "readme.md"}}),
        )
        .await
        .unwrap();
        let entry = logged["task"]["worklog"]
            .as_array()
            .unwrap()
            .last()
            .unwrap()
            .clone();
        assert_eq!(entry["attachment"]["kind"], "file");
        assert_eq!(entry["attachment"]["name"], "readme.md");
        // …and with a new inline file.
        let logged = dispatch(
            &sh,
            "task.worklog.append",
            json!({"id": id, "text": "shot", "attachment": {"name": "s.png", "data": b64(&[1, 2])}}),
        )
        .await
        .unwrap();
        assert_eq!(logged["task"]["attachments"].as_array().unwrap().len(), 2);

        let removed = dispatch(
            &sh,
            "task.attachment.remove",
            json!({"id": id, "file": "readme.md"}),
        )
        .await
        .unwrap();
        assert_eq!(removed["removed"]["id"], fid.as_str());
        let listed = dispatch(&sh, "task.attachment.list", json!({"id": id}))
            .await
            .unwrap();
        assert_eq!(listed["attachments"].as_array().unwrap().len(), 1);
    }
}
