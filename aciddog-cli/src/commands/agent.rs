use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use crate::cli::{AgentCmd, AgentDefCmd, RunnerCmd, ScriptCmd};
use crate::client::Ctx;
use crate::commands::{arg_content, emit, ws_id};
use crate::output::{print_table, str_field};

pub async fn run(ctx: &Ctx, cmd: AgentCmd) -> Result<()> {
    match cmd {
        AgentCmd::List { ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .get("/api/workspace/agents", &[("workspace_id", id)])
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                render_agents(&v);
            }
        }
        AgentCmd::Spawn {
            def,
            ws,
            repo,
            worktree,
            new_worktree,
        } => {
            let id = ws_id(ctx, &ws).await?;
            let mut body = json!({"workspace_id": id, "agent": def});
            let obj = body.as_object_mut().unwrap();
            if let Some(r) = repo {
                obj.insert("repo".into(), Value::String(r));
            }
            if let Some(w) = worktree {
                obj.insert("worktree".into(), Value::String(w));
            }
            if let Some(w) = new_worktree {
                obj.insert("new_worktree".into(), Value::String(w));
            }
            let v = ctx.client.post("/api/workspace/agent/spawn", body).await?;
            emit(ctx, &v);
        }
        AgentCmd::Stop { pid, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/workspace/agent/stop",
                    json!({"workspace_id": id, "pid": pid}),
                )
                .await?;
            emit(ctx, &v);
        }
        AgentCmd::Attach { pid, ws, tab } => {
            let id = ws_id(ctx, &ws).await?;
            let mut body = json!({"workspace_id": id, "pid": pid});
            if let Some(t) = tab {
                body.as_object_mut()
                    .unwrap()
                    .insert("tab_id".into(), Value::String(t));
            }
            let v = ctx.client.post("/api/workspace/agent/attach", body).await?;
            emit(ctx, &v);
        }
        AgentCmd::Def(cmd) => def(ctx, cmd).await?,
    }
    Ok(())
}

fn render_agents(v: &Value) {
    let empty = Vec::new();
    let defs = v.get("defs").and_then(|d| d.as_array()).unwrap_or(&empty);
    let sessions = v
        .get("sessions")
        .and_then(|d| d.as_array())
        .unwrap_or(&empty);
    println!("definitions:");
    let rows: Vec<Vec<String>> = defs
        .iter()
        .map(|d| {
            vec![
                str_field(d, "name"),
                str_field(d, "harness"),
                str_field(d, "model"),
                str_field(d, "subscription"),
                if d.get("pinned").and_then(|p| p.as_bool()).unwrap_or(false) {
                    "pinned".into()
                } else {
                    String::new()
                },
            ]
        })
        .collect();
    print_table(&["NAME", "HARNESS", "MODEL", "SUBSCRIPTION", ""], &rows);
    println!();
    println!("instances:");
    let rows: Vec<Vec<String>> = sessions
        .iter()
        .map(|s| {
            vec![
                str_field(s, "pid"),
                str_field(s, "agent_name"),
                str_field(s, "harness"),
                str_field(s, "state"),
                str_field(s, "cwd"),
            ]
        })
        .collect();
    print_table(&["PID", "AGENT", "HARNESS", "STATE", "CWD"], &rows);
}

/// Parse a repeated `--vault name:read|write` grant.
fn vault_grant(spec: &str) -> Result<Value> {
    let (vault, access) = spec
        .rsplit_once(':')
        .with_context(|| format!("vault grant {spec:?} must be <name>:<read|write>"))?;
    if !matches!(access, "read" | "write") {
        bail!("vault access must be read or write, got {access:?}");
    }
    Ok(json!({"vault": vault, "access": access}))
}

async fn def(ctx: &Ctx, cmd: AgentDefCmd) -> Result<()> {
    match cmd {
        AgentDefCmd::Save {
            name,
            ws,
            from_json,
            harness,
            model,
            prompt,
            system_prompt,
            system_prompt_mode,
            subscription,
            vaults,
            disabled_tools,
            remotes,
            api_scope,
            pinned,
            no_task_worktree,
            no_mailbox,
            leader,
            rename_from,
        } => {
            let id = ws_id(ctx, &ws).await?;
            // --from-json is the base body (the full AgentDefSaveReq shape);
            // flags layer on top; workspace_id/name always win.
            let mut body: Map<String, Value> = match from_json {
                Some(src) => {
                    let raw = arg_content(&src)?;
                    serde_json::from_str::<Value>(&raw)
                        .context("--from-json is not valid JSON")?
                        .as_object()
                        .cloned()
                        .context("--from-json must be a JSON object")?
                }
                None => Map::new(),
            };
            body.insert("workspace_id".into(), Value::String(id));
            body.insert("name".into(), Value::String(name));
            if let Some(h) = harness {
                body.insert("harness".into(), Value::String(h));
            }
            if !body.contains_key("harness") {
                bail!("--harness is required (or provide it via --from-json)");
            }
            if let Some(m) = model {
                body.insert("model".into(), Value::String(m));
            }
            if let Some(p) = prompt {
                body.insert("prompt".into(), Value::String(arg_content(&p)?));
            }
            if let Some(p) = system_prompt {
                body.insert("system_prompt".into(), Value::String(arg_content(&p)?));
            }
            if body.contains_key("system_prompt") && !body.contains_key("system_prompt_mode") {
                body.insert("system_prompt_mode".into(), Value::String("append".into()));
            }
            if let Some(m) = system_prompt_mode {
                body.insert("system_prompt_mode".into(), Value::String(m));
            }
            if let Some(s) = subscription {
                body.insert("subscription".into(), Value::String(s));
            }
            if !vaults.is_empty() {
                let grants: Vec<Value> = vaults
                    .iter()
                    .map(|s| vault_grant(s))
                    .collect::<Result<_>>()?;
                body.insert("vaults".into(), Value::Array(grants));
            }
            if !disabled_tools.is_empty() {
                body.insert("disabled_tools".into(), json!(disabled_tools));
            }
            if !remotes.is_empty() {
                let grants: Vec<Value> = remotes
                    .iter()
                    .map(|m| {
                        json!({"machine": m, "elevation": false, "interactive": false, "blocked_commands": []})
                    })
                    .collect();
                body.insert("remotes".into(), Value::Array(grants));
            }
            // `none` clears the grant, a scope sets it, omitted leaves
            // whatever --from-json carried (so a round-trip preserves it).
            if let Some(scope) = api_scope {
                match scope.as_str() {
                    "none" => {
                        body.insert("api".into(), Value::Null);
                    }
                    "workspace" | "global" => {
                        body.insert("api".into(), json!({ "scope": scope }));
                    }
                    other => bail!("--api-scope must be workspace, global or none, got {other:?}"),
                }
            }
            // Server-mirrored defaults, set only when the flag or json didn't.
            for (key, default) in [
                ("vaults", json!([])),
                ("disabled_tools", json!([])),
                ("remotes", json!([])),
            ] {
                body.entry(key.to_string()).or_insert(default);
            }
            if pinned {
                body.insert("pinned".into(), Value::Bool(true));
            }
            body.entry("pinned".to_string())
                .or_insert(Value::Bool(false));
            if no_task_worktree {
                body.insert("task_worktree".into(), Value::Bool(false));
            }
            body.entry("task_worktree".to_string())
                .or_insert(Value::Bool(true));
            if no_mailbox {
                body.insert("mailbox".into(), Value::Bool(false));
            }
            body.entry("mailbox".to_string())
                .or_insert(Value::Bool(true));
            if leader {
                body.insert("leader".into(), Value::Bool(true));
            }
            body.entry("leader".to_string())
                .or_insert(Value::Bool(false));
            if let Some(prev) = rename_from {
                body.insert("prev_name".into(), Value::String(prev));
            }
            let v = ctx
                .client
                .post("/api/workspace/agent_def/save", Value::Object(body))
                .await?;
            emit(ctx, &v);
        }
        AgentDefCmd::Rm { name, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/workspace/agent_def/delete",
                    json!({"workspace_id": id, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

pub async fn script(ctx: &Ctx, cmd: ScriptCmd) -> Result<()> {
    match cmd {
        ScriptCmd::List { ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .get("/api/workspace/agents", &[("workspace_id", id)])
                .await?;
            let scripts = v.get("scripts").cloned().unwrap_or(json!([]));
            emit(ctx, &scripts);
        }
        ScriptCmd::Save {
            name,
            ws,
            command,
            timeout_secs,
            mailbox,
            rename_from,
        } => {
            let id = ws_id(ctx, &ws).await?;
            let mut body = json!({
                "workspace_id": id,
                "name": name,
                "command": command,
                "timeout_secs": timeout_secs,
                "mailbox": mailbox,
            });
            if let Some(prev) = rename_from {
                body.as_object_mut()
                    .unwrap()
                    .insert("prev_name".into(), Value::String(prev));
            }
            let v = ctx
                .client
                .post("/api/workspace/script_def/save", body)
                .await?;
            emit(ctx, &v);
        }
        ScriptCmd::Rm { name, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/workspace/script_def/delete",
                    json!({"workspace_id": id, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

pub async fn runner(ctx: &Ctx, cmd: RunnerCmd) -> Result<()> {
    match cmd {
        RunnerCmd::Defaults => {
            let v = ctx.client.get("/api/runner/harness-defaults", &[]).await?;
            emit(ctx, &v);
        }
        RunnerCmd::SetDefault {
            harness,
            prompt,
            mode,
        } => {
            let v = ctx
                .client
                .post(
                    "/api/runner/harness-default",
                    json!({"harness": harness, "prompt": arg_content(&prompt)?, "mode": mode}),
                )
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}
