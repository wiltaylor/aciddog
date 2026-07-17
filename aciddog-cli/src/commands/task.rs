use anyhow::Result;
use serde_json::{Map, Value, json};

use crate::cli::{
    ChatCmd, MailCmd, TaskAgentCmd, TaskAttachCmd, TaskBoardCmd, TaskCmd, TaskColumnCmd,
    TaskDefaultsCmd, TaskTagCmd,
};
use crate::client::Ctx;
use crate::commands::{arg_content, emit, file_base64, resolve_ws, write_base64, ws_id};
use crate::output::{print_table, str_field};

pub async fn run(ctx: &Ctx, cmd: TaskCmd) -> Result<()> {
    match cmd {
        TaskCmd::Info => {
            let v = ctx.client.get("/api/task/info", &[]).await?;
            emit(ctx, &v);
        }
        TaskCmd::Board(cmd) => board(ctx, cmd).await?,
        TaskCmd::Boards { ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .get("/api/task/boards", &[("workspace", id)])
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                let empty = Vec::new();
                let boards = v.get("boards").and_then(|b| b.as_array()).unwrap_or(&empty);
                let rows: Vec<Vec<String>> = boards
                    .iter()
                    .map(|b| vec![str_field(b, "id"), str_field(b, "name")])
                    .collect();
                print_table(&["ID", "NAME"], &rows);
            }
        }
        TaskCmd::Add {
            title,
            ws,
            board,
            description,
            parent,
            column,
            repo,
            tags,
        } => {
            let id = ws_id(ctx, &ws).await?;
            let mut body = json!({"workspace": id, "title": title});
            let obj = body.as_object_mut().unwrap();
            for (key, val) in [
                ("board", board),
                ("description", description),
                ("parent", parent),
                ("column", column),
                ("repository", repo),
            ] {
                if let Some(v) = val {
                    obj.insert(key.into(), Value::String(v));
                }
            }
            if !tags.is_empty() {
                obj.insert("tags".into(), json!(tags));
            }
            let v = ctx.client.post("/api/task/create", body).await?;
            emit(ctx, &v);
        }
        TaskCmd::Show { id } => {
            let v = ctx.client.get("/api/task/task", &[("id", id)]).await?;
            emit(ctx, &v);
        }
        TaskCmd::Edit {
            id,
            title,
            description,
            repo,
            clear_repo,
            tags,
            clear_tags,
        } => {
            let mut body = json!({"id": id});
            let obj = body.as_object_mut().unwrap();
            if let Some(t) = title {
                obj.insert("title".into(), Value::String(t));
            }
            if let Some(d) = description {
                obj.insert("description".into(), Value::String(d));
            }
            if let Some(r) = repo {
                obj.insert("repository".into(), Value::String(r));
            }
            if clear_repo {
                obj.insert("repository".into(), Value::Null);
            }
            if !tags.is_empty() {
                obj.insert("tags".into(), json!(tags));
            }
            if clear_tags {
                obj.insert("tags".into(), json!([]));
            }
            let v = ctx.client.post("/api/task/update", body).await?;
            emit(ctx, &v);
        }
        TaskCmd::Rm { id, recurse } => {
            let v = ctx
                .client
                .post("/api/task/delete", json!({"id": id, "recurse": recurse}))
                .await?;
            emit(ctx, &v);
        }
        TaskCmd::Move { id, to } => {
            let v = ctx
                .client
                .post("/api/task/move", json!({"id": id, "to": to}))
                .await?;
            emit(ctx, &v);
        }
        TaskCmd::Assign { id, agent } => {
            let v = ctx
                .client
                .post("/api/task/assign", json!({"id": id, "agent": agent}))
                .await?;
            emit(ctx, &v);
        }
        TaskCmd::Unassign { id } => {
            let v = ctx
                .client
                .post("/api/task/unassign", json!({"id": id}))
                .await?;
            emit(ctx, &v);
        }
        TaskCmd::Reassign {
            id,
            board,
            workspace,
        } => {
            let mut body = json!({"id": id});
            let obj = body.as_object_mut().unwrap();
            match (board, workspace) {
                (Some(b), None) => {
                    obj.insert("board".into(), Value::String(b));
                }
                (None, Some(w)) => {
                    let ws = resolve_ws(ctx, &Some(w)).await?;
                    obj.insert("workspace".into(), Value::String(ws));
                }
                _ => anyhow::bail!("pass exactly one of --board or --workspace"),
            }
            let v = ctx.client.post("/api/task/reassign", body).await?;
            emit(ctx, &v);
        }
        TaskCmd::Block { id, reason } => {
            let mut body = json!({"id": id});
            if let Some(r) = reason {
                body.as_object_mut()
                    .unwrap()
                    .insert("reason".into(), Value::String(r));
            }
            let v = ctx.client.post("/api/task/block", body).await?;
            emit(ctx, &v);
        }
        TaskCmd::Unblock { id } => {
            let v = ctx
                .client
                .post("/api/task/unblock", json!({"id": id}))
                .await?;
            emit(ctx, &v);
        }
        TaskCmd::Answer {
            id,
            question,
            text,
            selected,
            follow_up,
        } => {
            let mut answer = json!({"question": question});
            let obj = answer.as_object_mut().unwrap();
            if let Some(t) = text {
                obj.insert("text".into(), Value::String(t));
            }
            if !selected.is_empty() {
                obj.insert("selected".into(), json!(selected));
            }
            if let Some(f) = follow_up {
                obj.insert("follow_up".into(), Value::String(f));
            }
            let v = ctx
                .client
                .post(
                    "/api/task/questions/answer",
                    json!({"id": id, "answers": [answer]}),
                )
                .await?;
            emit(ctx, &v);
        }
        TaskCmd::Log {
            id,
            text,
            attach,
            attach_name,
            attach_mime,
            attach_existing,
        } => {
            let mut body = json!({"id": id, "text": text});
            let obj = body.as_object_mut().unwrap();
            if let Some(file) = attach {
                let (basename, b64) = file_base64(&file)?;
                let mut a = Map::new();
                a.insert(
                    "name".into(),
                    Value::String(attach_name.unwrap_or(basename)),
                );
                if let Some(m) = attach_mime {
                    a.insert("mime".into(), Value::String(m));
                }
                a.insert("data".into(), Value::String(b64));
                obj.insert("attachment".into(), Value::Object(a));
            } else if let Some(existing) = attach_existing {
                obj.insert("attachment".into(), json!({"file": existing}));
            }
            let v = ctx.client.post("/api/task/worklog", body).await?;
            emit(ctx, &v);
        }
        TaskCmd::Attach(cmd) => attach(ctx, cmd).await?,
        TaskCmd::Column(cmd) => column(ctx, cmd).await?,
        TaskCmd::Tag(cmd) => tag(ctx, cmd).await?,
        TaskCmd::Defaults(cmd) => defaults(ctx, cmd).await?,
        TaskCmd::Agents => {
            let v = ctx.client.get("/api/task/agents", &[]).await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                let empty = Vec::new();
                let agents = v.get("agents").and_then(|a| a.as_array()).unwrap_or(&empty);
                let rows: Vec<Vec<String>> = agents
                    .iter()
                    .map(|a| {
                        vec![
                            str_field(a, "id"),
                            str_field(a, "name"),
                            str_field(a, "workspace"),
                            str_field(a, "status"),
                        ]
                    })
                    .collect();
                print_table(&["ID", "NAME", "WORKSPACE", "STATUS"], &rows);
            }
        }
        TaskCmd::Agent(cmd) => match cmd {
            TaskAgentCmd::Deregister { id } => {
                let v = ctx
                    .client
                    .post("/api/task/agent/deregister", json!({"id": id}))
                    .await?;
                emit(ctx, &v);
            }
            TaskAgentCmd::Rm { id } => {
                let v = ctx
                    .client
                    .post("/api/task/agent/remove", json!({"id": id}))
                    .await?;
                emit(ctx, &v);
            }
        },
    }
    Ok(())
}

async fn board(ctx: &Ctx, cmd: TaskBoardCmd) -> Result<()> {
    match cmd {
        TaskBoardCmd::Show { ws, board } => {
            let id = ws_id(ctx, &ws).await?;
            let mut query = vec![("workspace", id)];
            if let Some(b) = board {
                query.push(("board", b));
            }
            let v = ctx.client.get("/api/task/board", &query).await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                render_board(&v);
            }
        }
        TaskBoardCmd::Create { name, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/task/board/create",
                    json!({"workspace": id, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
        TaskBoardCmd::Rename { id, name } => {
            let v = ctx
                .client
                .post("/api/task/board/rename", json!({"id": id, "name": name}))
                .await?;
            emit(ctx, &v);
        }
        TaskBoardCmd::Rm { board, yes } => {
            if !yes {
                anyhow::bail!(
                    "deleting a board removes all its columns and tasks — pass --yes to confirm"
                );
            }
            let v = ctx
                .client
                .post("/api/task/board/delete", json!({"board": board}))
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

/// Human board rendering: columns in order, each task as one line.
fn render_board(v: &Value) {
    let empty = Vec::new();
    let columns = v
        .get("columns")
        .and_then(|c| c.as_array())
        .unwrap_or(&empty);
    let tasks = v.get("tasks").and_then(|t| t.as_array()).unwrap_or(&empty);
    for col in columns {
        let col_id = str_field(col, "id");
        println!("[{}] {}", col_id, str_field(col, "name"));
        for t in tasks.iter().filter(|t| str_field(t, "column") == col_id) {
            let blocked = if t.get("blocked").map(|b| !b.is_null()).unwrap_or(false)
                && t.get("blocked") != Some(&Value::Bool(false))
            {
                " [blocked]"
            } else {
                ""
            };
            let assignee = str_field(t, "assignee");
            let assignee = if assignee.is_empty() {
                String::new()
            } else {
                format!(" @{assignee}")
            };
            println!(
                "  {}  {}{}{}",
                str_field(t, "id"),
                str_field(t, "title"),
                assignee,
                blocked
            );
        }
    }
}

async fn attach(ctx: &Ctx, cmd: TaskAttachCmd) -> Result<()> {
    match cmd {
        TaskAttachCmd::Add {
            id,
            file,
            name,
            mime,
        } => {
            let (basename, b64) = file_base64(&file)?;
            let v = ctx
                .client
                .post(
                    "/api/task/attachment/add",
                    json!({
                        "id": id,
                        "name": name.unwrap_or(basename),
                        "mime": mime.unwrap_or_else(|| "application/octet-stream".into()),
                        "data_base64": b64,
                    }),
                )
                .await?;
            emit(ctx, &v);
        }
        TaskAttachCmd::Get { id, file, out } => {
            let v = ctx
                .client
                .post("/api/task/attachment/get", json!({"id": id, "file": file}))
                .await?;
            let data = str_field(&v, "data");
            let name = v
                .get("attachment")
                .map(|a| str_field(a, "name"))
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| "attachment.bin".into());
            write_base64(&data, &out.unwrap_or(name))?;
        }
        TaskAttachCmd::Update {
            id,
            file,
            name,
            mime,
            data,
        } => {
            let mut body = json!({"id": id, "file": file});
            let obj = body.as_object_mut().unwrap();
            if let Some(n) = name {
                obj.insert("name".into(), Value::String(n));
            }
            if let Some(m) = mime {
                obj.insert("mime".into(), Value::String(m));
            }
            if let Some(path) = data {
                let (_, b64) = file_base64(&path)?;
                obj.insert("data_base64".into(), Value::String(b64));
            }
            let v = ctx.client.post("/api/task/attachment/update", body).await?;
            emit(ctx, &v);
        }
        TaskAttachCmd::Rm { id, file } => {
            let v = ctx
                .client
                .post(
                    "/api/task/attachment/remove",
                    json!({"id": id, "file": file}),
                )
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

async fn column(ctx: &Ctx, cmd: TaskColumnCmd) -> Result<()> {
    match cmd {
        TaskColumnCmd::Add {
            board,
            name,
            after,
            description,
            agent,
            script,
            max_tasks,
        } => {
            let mut body = json!({"board": board, "name": name});
            let obj = body.as_object_mut().unwrap();
            for (key, val) in [
                ("after", after),
                ("description", description),
                ("agent", agent),
                ("script", script),
            ] {
                if let Some(v) = val {
                    obj.insert(key.into(), Value::String(v));
                }
            }
            if let Some(m) = max_tasks {
                obj.insert("max_tasks".into(), json!(m));
            }
            let v = ctx.client.post("/api/task/column/create", body).await?;
            emit(ctx, &v);
        }
        TaskColumnCmd::Edit {
            id,
            name,
            description,
            transitions,
            clear_transitions,
            order,
            agent,
            clear_agent,
            script,
            clear_script,
            max_tasks,
            clear_max_tasks,
        } => {
            // Absent fields are left alone; --clear-* send explicit nulls.
            let mut body = json!({"id": id});
            let obj = body.as_object_mut().unwrap();
            if let Some(n) = name {
                obj.insert("name".into(), Value::String(n));
            }
            if let Some(d) = description {
                obj.insert("description".into(), Value::String(d));
            }
            if let Some(t) = transitions {
                let list: Vec<String> = t
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                obj.insert("transitions".into(), json!(list));
            }
            if clear_transitions {
                obj.insert("transitions".into(), Value::Null);
            }
            if let Some(o) = order {
                obj.insert("order".into(), json!(o));
            }
            if let Some(a) = agent {
                obj.insert("agent".into(), Value::String(a));
            }
            if clear_agent {
                obj.insert("agent".into(), Value::Null);
            }
            if let Some(s) = script {
                obj.insert("script".into(), Value::String(s));
            }
            if clear_script {
                obj.insert("script".into(), Value::Null);
            }
            if let Some(m) = max_tasks {
                obj.insert("max_tasks".into(), json!(m));
            }
            if clear_max_tasks {
                obj.insert("max_tasks".into(), Value::Null);
            }
            let v = ctx.client.post("/api/task/column/update", body).await?;
            emit(ctx, &v);
        }
        TaskColumnCmd::Rm { id } => {
            let v = ctx
                .client
                .post("/api/task/column/delete", json!({"id": id}))
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

async fn tag(ctx: &Ctx, cmd: TaskTagCmd) -> Result<()> {
    match cmd {
        TaskTagCmd::Add { board, name, color } => {
            let v = ctx
                .client
                .post(
                    "/api/task/tag/create",
                    json!({"board": board, "name": name, "color": color}),
                )
                .await?;
            emit(ctx, &v);
        }
        TaskTagCmd::Edit { id, name, color } => {
            let mut body = json!({"id": id});
            let obj = body.as_object_mut().unwrap();
            if let Some(n) = name {
                obj.insert("name".into(), Value::String(n));
            }
            if let Some(c) = color {
                obj.insert("color".into(), Value::String(c));
            }
            let v = ctx.client.post("/api/task/tag/update", body).await?;
            emit(ctx, &v);
        }
        TaskTagCmd::Rm { id } => {
            let v = ctx
                .client
                .post("/api/task/tag/delete", json!({"id": id}))
                .await?;
            emit(ctx, &v);
        }
        TaskTagCmd::AddDefaults { board } => {
            let v = ctx
                .client
                .post("/api/task/tag/add_defaults", json!({"board": board}))
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

async fn defaults(ctx: &Ctx, cmd: TaskDefaultsCmd) -> Result<()> {
    match cmd {
        TaskDefaultsCmd::Show => {
            let v = ctx.client.get("/api/task/defaults", &[]).await?;
            emit(ctx, &v);
        }
        TaskDefaultsCmd::Set { body } => {
            let raw = arg_content(&body)?;
            let v: Value = serde_json::from_str(&raw)
                .map_err(|e| anyhow::anyhow!("body is not valid JSON: {e}"))?;
            if v.get("columns").is_none() && v.get("tags").is_none() {
                anyhow::bail!(r#"body must be {{"columns":[...]}} or {{"tags":[...]}}"#);
            }
            let v = ctx.client.post("/api/task/defaults", v).await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

pub async fn mail(ctx: &Ctx, cmd: MailCmd) -> Result<()> {
    match cmd {
        MailCmd::Unread => {
            let v = ctx.client.get("/api/task/mailboxes", &[]).await?;
            emit(ctx, &v);
        }
        MailCmd::Inbox { r#box } => {
            let v = ctx
                .client
                .get("/api/task/mailbox", &[("box", r#box)])
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                let empty = Vec::new();
                let msgs = v
                    .get("messages")
                    .and_then(|m| m.as_array())
                    .unwrap_or(&empty);
                for m in msgs {
                    println!(
                        "{}  {} -> {}  {}",
                        str_field(m, "id"),
                        str_field(m, "from"),
                        str_field(m, "to"),
                        str_field(m, "body").replace('\n', " ")
                    );
                }
            }
        }
        MailCmd::Send { to, body, task } => {
            let mut b = json!({"to": to, "body": body});
            if let Some(t) = task {
                b.as_object_mut()
                    .unwrap()
                    .insert("task".into(), Value::String(t));
            }
            let v = ctx.client.post("/api/task/mailbox/send", b).await?;
            emit(ctx, &v);
        }
        MailCmd::Ack { ids } => {
            let v = ctx
                .client
                .post("/api/task/mailbox/ack", json!({"ids": ids}))
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

pub async fn chat(ctx: &Ctx, cmd: ChatCmd) -> Result<()> {
    match cmd {
        ChatCmd::List { ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .get("/api/task/chats", &[("workspace", id)])
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                let empty = Vec::new();
                let chats = v.get("chats").and_then(|c| c.as_array()).unwrap_or(&empty);
                let rows: Vec<Vec<String>> = chats
                    .iter()
                    .map(|c| {
                        vec![
                            str_field(c, "id"),
                            str_field(c, "status"),
                            c.get("participants")
                                .and_then(|p| p.as_array())
                                .map(|p| p.len().to_string())
                                .unwrap_or_default(),
                            str_field(c, "title"),
                        ]
                    })
                    .collect();
                print_table(&["ID", "STATUS", "AGENTS", "TITLE"], &rows);
            }
        }
        ChatCmd::Create { title, agents, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/task/chat/create",
                    json!({"workspace": id, "title": title, "participants": agents}),
                )
                .await?;
            emit(ctx, &v);
        }
        ChatCmd::Show { id } => {
            let v = ctx.client.get("/api/task/chat", &[("id", id)]).await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                let chat = v.get("chat").cloned().unwrap_or_default();
                println!(
                    "{}  {} ({})",
                    str_field(&chat, "id"),
                    str_field(&chat, "title"),
                    str_field(&chat, "status"),
                );
                let empty = Vec::new();
                for m in v
                    .get("messages")
                    .and_then(|m| m.as_array())
                    .unwrap_or(&empty)
                {
                    println!(
                        "[{}] {}: {}",
                        str_field(m, "sent_at"),
                        str_field(m, "from"),
                        str_field(m, "body"),
                    );
                }
            }
        }
        ChatCmd::Post { id, body } => {
            let v = ctx
                .client
                .post("/api/task/chat/post", json!({"id": id, "body": body}))
                .await?;
            emit(ctx, &v);
        }
        ChatCmd::Close { id } => {
            let v = ctx
                .client
                .post("/api/task/chat/close", json!({"id": id}))
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}
