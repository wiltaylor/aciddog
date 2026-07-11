use serde::Deserialize;
use serde_json::{Value, json};

use super::store::StoreError;
use super::{Shared, spawn};
use crate::model::{ACTOR_USER, now_iso};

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
}

impl From<StoreError> for RpcError {
    fn from(e: StoreError) -> Self {
        let code = match &e {
            StoreError::NotFound(_) => -32004,
            StoreError::Invalid(_) => -32602,
            StoreError::Transition(_) => -32020,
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

fn p_env(params: &Value, key: &str) -> Option<std::collections::BTreeMap<String, String>> {
    params.get(key).and_then(Value::as_object).map(|o| {
        o.iter()
            .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.to_owned())))
            .collect()
    })
}

fn to_value<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap_or(Value::Null)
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
            let agent = shared.mutate(|s| {
                s.register_agent(
                    id.as_deref(),
                    name.as_deref(),
                    p_str(&params, "harness"),
                    p_str(&params, "cwd"),
                    p_u64(&params, "run_pid").map(|p| p as u32),
                    p_str(&params, "run_socket"),
                )
            })?;
            if let Some(socket) = agent.run_socket.clone() {
                tokio::spawn(spawn::monitor_state(
                    shared.clone(),
                    agent.id.clone(),
                    socket,
                ));
            }
            Ok(json!({"agent": agent}))
        }
        "agent.deregister" => {
            let key = p_str_req(&params, "id")?;
            let agent = shared.mutate(|s| s.deregister_agent(&key))?;
            Ok(json!({"agent": agent}))
        }
        "agent.remove" => {
            let key = p_str_req(&params, "id")?;
            let agent = shared
                .read(|s| s.resolve_agent(&key).cloned())
                .ok_or_else(|| RpcError::from(StoreError::NotFound(format!("no agent '{key}'"))))?;
            let agent = shared.mutate(|s| s.remove_agent(&agent.id))?;
            Ok(json!({"agent": agent}))
        }
        "agent.list" => Ok(json!({"agents": shared.read(|s| s.agents().to_vec())})),
        "agent.get" => {
            let key = p_str_req(&params, "id")?;
            let agent = shared
                .read(|s| s.resolve_agent(&key).cloned())
                .ok_or_else(|| RpcError::from(StoreError::NotFound(format!("no agent '{key}'"))))?;
            Ok(json!({"agent": agent}))
        }

        // ----- templates ---------------------------------------------------
        "template.create" => {
            let name = p_str_req(&params, "name")?;
            let harness = p_str_req(&params, "harness")?;
            let cwd = p_str_req(&params, "cwd")?;
            let tpl = shared.mutate(|s| {
                s.create_template(
                    &name,
                    harness.clone(),
                    cwd.clone(),
                    p_str_vec(&params, "args").unwrap_or_default(),
                    p_env(&params, "env").unwrap_or_default(),
                    p_str(&params, "boot_message"),
                    p_bool(&params, "restart_on_crash").unwrap_or(false),
                )
            })?;
            Ok(json!({"template": tpl}))
        }
        "template.update" => {
            let key = p_str_req(&params, "id")?;
            // `boot_message: null` clears; absent leaves untouched.
            let boot = match params.get("boot_message") {
                None => None,
                Some(Value::Null) => Some(None),
                Some(v) => Some(v.as_str().map(str::to_owned)),
            };
            let tpl = shared.mutate(|s| {
                s.update_template(
                    &key,
                    p_str(&params, "harness"),
                    p_str(&params, "cwd"),
                    p_str_vec(&params, "args"),
                    p_env(&params, "env"),
                    boot,
                    p_bool(&params, "restart_on_crash"),
                )
            })?;
            Ok(json!({"template": tpl}))
        }
        "template.delete" => {
            let key = p_str_req(&params, "id")?;
            let tpl = shared.mutate(|s| s.delete_template(&key))?;
            Ok(json!({"template": tpl}))
        }
        "template.get" => {
            let key = p_str_req(&params, "id")?;
            let tpl = shared
                .read(|s| s.resolve_template(&key).cloned())
                .ok_or_else(|| {
                    RpcError::from(StoreError::NotFound(format!("no template '{key}'")))
                })?;
            Ok(json!({"template": tpl}))
        }
        "template.list" => Ok(json!({"templates": shared.read(|s| s.templates().to_vec())})),

        // ----- columns -----------------------------------------------------
        "column.list" => Ok(json!({"columns": shared.read(|s| s.columns())})),
        "column.create" => {
            let name = p_str_req(&params, "name")?;
            let after = p_str(&params, "after");
            let col = shared.mutate(|s| {
                s.create_column(
                    &name,
                    after.as_deref(),
                    p_bool(&params, "terminal").unwrap_or(false),
                )
            })?;
            Ok(json!({"column": col}))
        }
        "column.update" => {
            let key = p_str_req(&params, "id")?;
            // Transition keys may be names; resolve before updating.
            let transitions = p_str_vec(&params, "transitions_to").map(|keys| {
                shared.read(|s| {
                    keys.iter()
                        .map(|k| {
                            s.resolve_column(k)
                                .map(|c| c.id.clone())
                                .unwrap_or_else(|| k.clone())
                        })
                        .collect::<Vec<_>>()
                })
            });
            let col = shared.mutate(|s| {
                s.update_column(
                    &key,
                    p_str(&params, "name"),
                    p_bool(&params, "terminal"),
                    transitions,
                )
            })?;
            Ok(json!({"column": col}))
        }
        "column.delete" => {
            let key = p_str_req(&params, "id")?;
            let col = shared.mutate(|s| s.delete_column(&key))?;
            Ok(json!({"column": col}))
        }

        // ----- board / tasks -------------------------------------------------
        "board.get" => Ok(shared.read(|s| s.board())),
        "task.create" => {
            let title = p_str_req(&params, "title")?;
            let column = p_str(&params, "column");
            let task = shared.mutate(|s| {
                s.create_task(
                    &title,
                    p_str(&params, "description").unwrap_or_default(),
                    p_str(&params, "parent"),
                    column.as_deref(),
                )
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
                let mut out = json!({"task": task});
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
            let column = p_str(&params, "column");
            let assignee = p_str(&params, "assignee");
            let parent = p_str(&params, "parent");
            let tasks = shared.read(|s| {
                let column_id = column
                    .as_deref()
                    .and_then(|k| s.resolve_column(k).map(|c| c.id.clone()).or(Some(k.into())));
                let assignee_id = assignee
                    .as_deref()
                    .and_then(|k| s.resolve_agent(k).map(|a| a.id.clone()).or(Some(k.into())));
                s.tasks()
                    .iter()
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
                    .cloned()
                    .collect::<Vec<_>>()
            });
            Ok(json!({"tasks": tasks}))
        }
        "task.update" => {
            let id = p_str_req(&params, "id")?;
            let task = shared.mutate(|s| {
                s.update_task(&id, p_str(&params, "title"), p_str(&params, "description"))
            })?;
            Ok(json!({"task": task}))
        }
        "task.move" => {
            let id = p_str_req(&params, "id")?;
            let to = p_str_req(&params, "to")?;
            let task = shared.mutate(|s| s.move_task(&id, &to))?;
            Ok(json!({"task": task}))
        }
        "task.assign" => {
            let id = p_str_req(&params, "id")?;
            match (p_str(&params, "agent"), p_str(&params, "template")) {
                (Some(agent), None) => {
                    let task = shared.mutate(|s| s.assign_task(&id, &agent))?;
                    Ok(json!({"task": task}))
                }
                (None, Some(template)) => assign_template(shared, &id, &template).await,
                _ => Err(RpcError::invalid_params(
                    "task.assign needs exactly one of 'agent' or 'template'",
                )),
            }
        }
        "task.unassign" => {
            let id = p_str_req(&params, "id")?;
            let task = shared.mutate(|s| s.unassign_task(&id))?;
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
            let task = shared.mutate(|s| s.worklog_append(&id, &author, &text))?;
            Ok(json!({"task": task}))
        }

        // ----- mail ----------------------------------------------------------
        "mail.send" => {
            let to_key = p_str_req(&params, "to")?;
            let body = p_str_req(&params, "body")?;
            let from = p_str(&params, "from").unwrap_or_else(|| ACTOR_USER.into());
            let to = resolve_mailbox(shared, &to_key)?;
            let msg = shared.mutate(|s| s.send_mail(&from, &to, p_str(&params, "task"), &body))?;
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
        "mail.prune" => {
            let days = p_u64(&params, "older_than_days").unwrap_or(30) as u32;
            let pruned = shared.mutate(|s| s.prune_mail(days))?;
            Ok(json!({"pruned": pruned}))
        }
        "mail.unread" => Ok(json!({"counts": shared.read(|s| s.unread_counts())})),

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
        .ok_or_else(|| {
            RpcError::from(StoreError::NotFound(format!(
                "unknown mailbox '{key}' (use 'user' or an agent id/name)"
            )))
        })
}

/// Assign via a template: create the ephemeral agent record, assign the task,
/// queue the boot message, then spawn the detached aciddog-run session.
async fn assign_template(shared: &Shared, task_id: &str, tpl_key: &str) -> Result<Value, RpcError> {
    let tpl = shared
        .read(|s| s.resolve_template(tpl_key).cloned())
        .ok_or_else(|| RpcError::from(StoreError::NotFound(format!("no template '{tpl_key}'"))))?;
    if !std::path::Path::new(&tpl.cwd).is_dir() {
        return Err(RpcError::invalid_params(format!(
            "template cwd '{}' is not a directory",
            tpl.cwd
        )));
    }
    let tpl_for_mutate = tpl.clone();
    let task_id_owned = task_id.to_string();
    let (task, agent) = shared.mutate(move |s| {
        // Validate the assignment before creating any records so a failure
        // leaves nothing behind.
        let task = s
            .task(&task_id_owned)
            .ok_or_else(|| StoreError::NotFound(format!("no task '{task_id_owned}'")))?;
        if let Some(existing) = &task.assignee {
            return Err(StoreError::Conflict(format!(
                "task '{task_id_owned}' is already assigned to {existing}; unassign first"
            )));
        }
        let agent = s.create_ephemeral_agent(&tpl_for_mutate);
        let task = s.assign_to_agent(&task_id_owned, &agent.id, Some(tpl_for_mutate.id.clone()))?;
        if let Some(msg) = &tpl_for_mutate.boot_message
            && !msg.trim().is_empty()
        {
            s.send_mail(
                crate::model::ACTOR_SYSTEM,
                &agent.id,
                Some(task.id.clone()),
                msg,
            )?;
        }
        Ok((task, agent))
    })?;
    tokio::spawn(spawn::run_ephemeral(
        shared.clone(),
        agent.id.clone(),
        tpl,
        task.id.clone(),
    ));
    Ok(json!({"task": task, "agent": agent}))
}
