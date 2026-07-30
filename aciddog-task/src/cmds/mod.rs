//! CLI command implementations: thin wrappers over the daemon socket.
//! Agents run these commands from their shell — `ACIDDOG_TASK_AGENT` and
//! `ACIDDOG_TASK_WORKSPACE` (set by aciddog-run) make mail/worklog default to
//! the agent's identity and board commands default to its workspace.

use anyhow::Result;
use serde_json::{Value, json};

use crate::cli::{AgentCmd, ChatCmd, Cli, ColumnCmd, Command, DefaultsCmd, MailCmd, TaskCmd};
use crate::client::Client;
use crate::dirs::Dirs;
use crate::model::ACTOR_USER;

/// Who is running this CLI: the agent id from the environment, else the user.
pub fn identity() -> String {
    std::env::var("ACIDDOG_TASK_AGENT")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| ACTOR_USER.to_string())
}

/// Who a chat message is from. Chat participants are agent-*definition*
/// names, not agent ids — a chat instance carries its definition name in
/// `ACIDDOG_CHAT_AGENT` and has no task identity at all.
fn chat_identity() -> String {
    std::env::var("ACIDDOG_CHAT_AGENT")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| ACTOR_USER.to_string())
}

/// The workspace (board) from the environment, when set.
fn env_workspace() -> Option<String> {
    std::env::var("ACIDDOG_TASK_WORKSPACE")
        .ok()
        .filter(|v| !v.is_empty())
}

/// Board identity for board-scoped commands: `--board`, else
/// `$ACIDDOG_TASK_WORKSPACE`, else an error.
fn board_identity(flag: Option<String>) -> Result<String> {
    flag.or_else(env_workspace)
        .ok_or_else(|| anyhow::anyhow!("no board: pass --board or set ACIDDOG_TASK_WORKSPACE"))
}

pub fn run(cli: Cli, dirs: &Dirs) -> Result<i32> {
    let json_out = cli.json;
    match cli.command {
        Command::Daemon => unreachable!("handled in main"),
        Command::Info => {
            let result = Client::connect(dirs)?.call("daemon.info", json!({}))?;
            if json_out {
                print_json(&result);
            } else {
                println!(
                    "aciddog-task daemon v{} (pid {})\ndata: {}\nseq: {}",
                    result["version"].as_str().unwrap_or("?"),
                    result["pid"],
                    result["data_dir"].as_str().unwrap_or("?"),
                    result["seq"],
                );
            }
        }
        Command::Whoami => {
            let me = identity();
            if json_out {
                print_json(&json!({
                    "identity": me,
                    "workspace": env_workspace(),
                    "task": std::env::var("ACIDDOG_TASK_TASK").ok(),
                }));
            } else {
                println!("{me}");
                if let Some(ws) = env_workspace() {
                    println!("workspace: {ws}");
                }
                if let Ok(task) = std::env::var("ACIDDOG_TASK_TASK") {
                    println!("assigned task: {task}");
                }
            }
        }
        Command::Watch { since } => {
            let mut params = json!({});
            if let Some(seq) = since {
                params["since_seq"] = json!(seq);
            }
            let mut client = Client::connect(dirs)?;
            let _ = client.call("daemon.info", json!({}))?; // fail fast if unhealthy
            client.watch(|event| {
                println!("{}", serde_json::to_string(event).unwrap_or_default());
            })?;
        }
        Command::Rpc {
            method,
            params,
            follow,
        } => {
            let params: Value = match params.as_deref() {
                Some(p) => serde_json::from_str(p)?,
                None => json!({}),
            };
            let mut client = Client::connect(dirs)?;
            if follow {
                let result = client.call(&method, params)?;
                println!("{}", serde_json::to_string_pretty(&result)?);
                client.watch(|event| {
                    println!("{}", serde_json::to_string(event).unwrap_or_default());
                })?;
            } else {
                let result = client.call(&method, params)?;
                println!("{}", serde_json::to_string_pretty(&result)?);
            }
        }
        Command::Board { board } => {
            let board = board_identity(board)?;
            let result = Client::connect(dirs)?.call("board.get", json!({"board": board}))?;
            if json_out {
                print_json(&result);
            } else {
                render_board(&result);
            }
        }
        Command::Defaults(cmd) => run_defaults(cmd, dirs, json_out)?,
        Command::Agent(cmd) => run_agent(cmd, dirs, json_out)?,
        Command::Column(cmd) => run_column(cmd, dirs, json_out)?,
        Command::Task(cmd) => run_task(cmd, dirs, json_out)?,
        Command::Mail(cmd) => run_mail(cmd, dirs, json_out)?,
        Command::Chat(cmd) => run_chat(cmd, dirs, json_out)?,
    }
    Ok(0)
}

fn print_json(v: &Value) {
    println!("{}", serde_json::to_string_pretty(v).unwrap_or_default());
}

fn done(json_out: bool, result: &Value, human: impl FnOnce()) {
    if json_out {
        print_json(result);
    } else {
        human();
    }
}

// ----- agents ---------------------------------------------------------------

fn run_agent(cmd: AgentCmd, dirs: &Dirs, json_out: bool) -> Result<()> {
    let mut client = Client::connect(dirs)?;
    match cmd {
        AgentCmd::Register {
            name,
            harness,
            cwd,
            workspace,
        } => {
            let workspace = workspace.or_else(env_workspace);
            let result = client.call(
                "agent.register",
                json!({"name": name, "harness": harness, "cwd": cwd, "workspace": workspace}),
            )?;
            done(json_out, &result, || {
                println!(
                    "registered agent {} ({})",
                    result["agent"]["name"].as_str().unwrap_or("?"),
                    result["agent"]["id"].as_str().unwrap_or("?")
                );
            });
        }
        AgentCmd::Deregister { agent } => {
            let result = client.call("agent.deregister", json!({"id": agent}))?;
            done(json_out, &result, || println!("deregistered {agent}"));
        }
        AgentCmd::Remove { agent } => {
            let result = client.call("agent.remove", json!({"id": agent}))?;
            done(json_out, &result, || println!("removed {agent}"));
        }
        AgentCmd::List { workspace } => {
            let result = client.call("agent.list", json!({"workspace": workspace}))?;
            done(json_out, &result, || {
                let agents = result["agents"].as_array().cloned().unwrap_or_default();
                if agents.is_empty() {
                    println!("no agents registered");
                    return;
                }
                println!(
                    "{:<16} {:<22} {:<14} {:<8} {:<8} STATE",
                    "ID", "NAME", "WORKSPACE", "STATUS", "HARNESS"
                );
                for a in agents {
                    println!(
                        "{:<16} {:<22} {:<14} {:<8} {:<8} {}",
                        a["id"].as_str().unwrap_or("?"),
                        a["name"].as_str().unwrap_or("?"),
                        a["workspace"].as_str().unwrap_or("-"),
                        a["status"].as_str().unwrap_or("?"),
                        a["harness"].as_str().unwrap_or("-"),
                        a["run_state"].as_str().unwrap_or("-"),
                    );
                }
            });
        }
    }
    Ok(())
}

// ----- defaults ---------------------------------------------------------------

fn run_defaults(cmd: DefaultsCmd, dirs: &Dirs, json_out: bool) -> Result<()> {
    let mut client = Client::connect(dirs)?;
    match cmd {
        DefaultsCmd::Show => {
            let result = client.call("defaults.get", json!({}))?;
            done(json_out, &result, || {
                let cols = result["columns"].as_array().cloned().unwrap_or_default();
                for (i, c) in cols.iter().enumerate() {
                    let desc = c["description"].as_str().unwrap_or("");
                    println!(
                        "{}{}{}",
                        c["name"].as_str().unwrap_or("?"),
                        if i + 1 == cols.len() { " [done]" } else { "" },
                        if desc.is_empty() {
                            String::new()
                        } else {
                            format!(" — {desc}")
                        },
                    );
                }
                for tag in result["tags"].as_array().cloned().unwrap_or_default() {
                    println!(
                        "#{} [{}]",
                        tag["name"].as_str().unwrap_or("?"),
                        tag["color"].as_str().unwrap_or("?")
                    );
                }
            });
        }
        DefaultsCmd::Set { columns } => {
            // Optional NAME=DESCRIPTION form; a bare NAME keeps an empty
            // description. The last column is the done column.
            let parsed: Vec<Value> = columns
                .iter()
                .map(|spec| match spec.split_once('=') {
                    Some((name, description)) => {
                        json!({"name": name, "description": description})
                    }
                    None => json!({"name": spec}),
                })
                .collect();
            let result = client.call("defaults.set", json!({"columns": parsed}))?;
            done(json_out, &result, || println!("defaults updated"));
        }
        DefaultsCmd::SetTags { tags } => {
            let parsed: Vec<Value> = tags
                .iter()
                .map(|spec| {
                    let (name, color) = spec
                        .split_once('=')
                        .ok_or_else(|| anyhow::anyhow!("expected NAME=COLOR, got '{spec}'"))?;
                    Ok(json!({"name": name, "color": color}))
                })
                .collect::<Result<_>>()?;
            let result = client.call("defaults.tags.set", json!({"tags": parsed}))?;
            done(json_out, &result, || println!("default tags updated"));
        }
    }
    Ok(())
}

// ----- columns ----------------------------------------------------------------

/// Resolve a column key to its id via `column.list` when it isn't already an
/// id — the daemon's column.update/delete are id-addressed.
fn resolve_column_id(client: &mut Client, board: &str, key: &str) -> Result<String> {
    if key.starts_with("c-") {
        return Ok(key.to_string());
    }
    let cols = client.call("column.list", json!({"board": board}))?;
    cols["columns"]
        .as_array()
        .and_then(|a| {
            a.iter().find(|c| {
                c["name"]
                    .as_str()
                    .is_some_and(|n| n.eq_ignore_ascii_case(key))
            })
        })
        .and_then(|c| c["id"].as_str().map(str::to_owned))
        .ok_or_else(|| anyhow::anyhow!("no column '{key}' on board '{board}'"))
}

fn run_column(cmd: ColumnCmd, dirs: &Dirs, json_out: bool) -> Result<()> {
    let mut client = Client::connect(dirs)?;
    match cmd {
        ColumnCmd::List { board } => {
            let board = board_identity(board)?;
            let result = client.call("column.list", json!({"board": board}))?;
            done(json_out, &result, || {
                println!("{:<16} {:<20} {:<16} DESCRIPTION", "ID", "NAME", "AGENT");
                let cols = result["columns"].as_array().cloned().unwrap_or_default();
                for (i, c) in cols.iter().enumerate() {
                    println!(
                        "{:<16} {:<20} {:<16} {}{}",
                        c["id"].as_str().unwrap_or("?"),
                        c["name"].as_str().unwrap_or("?"),
                        c["agent"].as_str().unwrap_or("-"),
                        c["description"].as_str().unwrap_or(""),
                        if i + 1 == cols.len() { " [done]" } else { "" },
                    );
                }
            });
        }
        ColumnCmd::Add {
            name,
            after,
            description,
            transitions,
            board,
        } => {
            let board = board_identity(board)?;
            let transitions = transitions
                .iter()
                .map(|key| resolve_column_id(&mut client, &board, key))
                .collect::<Result<Vec<_>>>()?;
            let mut params = json!({
                "board": board,
                "name": name,
                "after": after,
                "description": description,
            });
            if !transitions.is_empty() {
                params["transitions"] = json!(transitions);
            }
            let result = client.call("column.create", params)?;
            done(json_out, &result, || {
                println!(
                    "created column {} ({})",
                    result["column"]["name"].as_str().unwrap_or("?"),
                    result["column"]["id"].as_str().unwrap_or("?")
                );
            });
        }
        ColumnCmd::Rm { column, board } => {
            let board = board_identity(board)?;
            let id = resolve_column_id(&mut client, &board, &column)?;
            let result = client.call("column.delete", json!({"id": id}))?;
            done(json_out, &result, || println!("deleted column"));
        }
        ColumnCmd::Rename {
            column,
            new_name,
            board,
        } => {
            let board = board_identity(board)?;
            let id = resolve_column_id(&mut client, &board, &column)?;
            let result = client.call("column.update", json!({"id": id, "name": new_name}))?;
            done(json_out, &result, || println!("renamed column"));
        }
    }
    Ok(())
}

// ----- tasks ------------------------------------------------------------------

fn run_task(cmd: TaskCmd, dirs: &Dirs, json_out: bool) -> Result<()> {
    let mut client = Client::connect(dirs)?;
    match cmd {
        TaskCmd::Add {
            title,
            desc,
            parent,
            column,
            board,
            repo,
            tags,
        } => {
            let board = board_identity(board)?;
            let tags = resolve_tag_ids(&mut client, &board, &tags)?;
            let result = client.call(
                "task.create",
                json!({
                    "board": board,
                    "title": title,
                    "description": desc.unwrap_or_default(),
                    "parent": parent,
                    "column": column,
                    "repository": repo,
                    "tags": tags,
                }),
            )?;
            done(json_out, &result, || {
                println!(
                    "created task {} — {}",
                    result["task"]["id"].as_str().unwrap_or("?"),
                    result["task"]["title"].as_str().unwrap_or("?")
                );
            });
        }
        TaskCmd::Show { id } => {
            let result = client.call("task.get", json!({"id": id, "with_children": true}))?;
            if json_out {
                print_json(&result);
            } else {
                render_task(&result);
                // Where the card can go from here, with the stage context an
                // agent needs to choose well.
                if let (Some(board), Some(column)) = (
                    result["task"]["board"].as_str(),
                    result["task"]["column"].as_str(),
                ) && let Ok(cols) = client.call("column.list", json!({"board": board}))
                {
                    let cols = cols["columns"].as_array().cloned().unwrap_or_default();
                    let dests = allowed_destinations(&cols, column);
                    if !dests.is_empty() {
                        println!("\ncan move to:");
                        for d in dests {
                            let desc = d["description"].as_str().unwrap_or("");
                            println!(
                                "  {} ({}){}",
                                d["name"].as_str().unwrap_or("?"),
                                d["id"].as_str().unwrap_or("?"),
                                if desc.is_empty() {
                                    String::new()
                                } else {
                                    format!(" — {desc}")
                                },
                            );
                        }
                    }
                }
            }
        }
        TaskCmd::List {
            board,
            column,
            assignee,
            mine,
            parent,
            archived,
        } => {
            let board = board.or_else(env_workspace);
            let assignee = if mine { Some(identity()) } else { assignee };
            let result = client.call(
                "task.list",
                json!({"board": board, "column": column, "assignee": assignee, "parent": parent, "archived": archived}),
            )?;
            done(json_out, &result, || {
                let tasks = result["tasks"].as_array().cloned().unwrap_or_default();
                if tasks.is_empty() {
                    println!(
                        "{}",
                        if archived {
                            "no archived tasks"
                        } else {
                            "no tasks"
                        }
                    );
                    return;
                }
                if archived {
                    println!(
                        "{:<16} {:<12} {:<16} {:<22} TITLE",
                        "ID", "BOARD", "COLUMN", "ARCHIVED"
                    );
                } else {
                    println!(
                        "{:<16} {:<12} {:<16} {:<16} TITLE",
                        "ID", "BOARD", "COLUMN", "ASSIGNEE"
                    );
                }
                for t in tasks {
                    println!(
                        "{:<16} {:<12} {:<16} {:<width$} {}",
                        t["id"].as_str().unwrap_or("?"),
                        t["board"].as_str().unwrap_or("?"),
                        t["column"].as_str().unwrap_or("?"),
                        if archived {
                            t["archived_at"].as_str().unwrap_or("?")
                        } else {
                            t["assignee"].as_str().unwrap_or("-")
                        },
                        t["title"].as_str().unwrap_or("?"),
                        width = if archived { 22 } else { 16 },
                    );
                }
            });
        }
        TaskCmd::ArchiveColumn { column, board } => {
            let board = board.or_else(env_workspace);
            let result = client.call(
                "task.archive_column",
                json!({"column": column, "board": board}),
            )?;
            done(json_out, &result, || {
                let skipped = result["skipped"].as_array().cloned().unwrap_or_default();
                println!(
                    "archived {} task(s), skipped {}",
                    result["archived"].as_u64().unwrap_or(0),
                    skipped.len()
                );
                // A silent skip reads as a bug: name every card left behind.
                for s in skipped {
                    println!(
                        "  {}: {}",
                        s["task"].as_str().unwrap_or("?"),
                        s["reason"].as_str().unwrap_or("?")
                    );
                }
            });
        }
        TaskCmd::Unarchive { id } => {
            let result = client.call("task.unarchive", json!({"id": id}))?;
            done(json_out, &result, || {
                println!(
                    "unarchived {} task(s)",
                    result["unarchived"].as_u64().unwrap_or(0)
                );
            });
        }
        TaskCmd::Edit {
            id,
            title,
            desc,
            repo,
            clear_repo,
            tags,
            clear_tags,
        } => {
            let mut params = json!({"id": id});
            if let Some(t) = title {
                params["title"] = json!(t);
            }
            if let Some(d) = desc {
                params["description"] = json!(d);
            }
            if clear_repo {
                params["repository"] = Value::Null;
            } else if let Some(repo) = repo {
                params["repository"] = json!(repo);
            }
            if clear_tags {
                params["tags"] = json!([]);
            } else if !tags.is_empty() {
                let task = client.call("task.get", json!({"id": id, "with_children": false}))?;
                let board = task["task"]["board"]
                    .as_str()
                    .ok_or_else(|| anyhow::anyhow!("task missing board"))?;
                params["tags"] = json!(resolve_tag_ids(&mut client, board, &tags)?);
            }
            let result = client.call("task.update", params)?;
            done(json_out, &result, || println!("updated task"));
        }
        TaskCmd::Rm { id, recurse } => {
            let result = client.call("task.delete", json!({"id": id, "recurse": recurse}))?;
            done(json_out, &result, || println!("deleted task"));
        }
        TaskCmd::Move { id, to } => {
            let result = client.call("task.move", json!({"id": id, "to": to}))?;
            done(json_out, &result, || {
                println!(
                    "moved {} to {}",
                    id,
                    result["task"]["column"].as_str().unwrap_or("?")
                );
            });
        }
        TaskCmd::Assign { id, agent } => {
            let result = client.call("task.assign", json!({"id": id, "agent": agent}))?;
            done(json_out, &result, || {
                println!(
                    "assigned {} to {}",
                    id,
                    result["task"]["assignee"].as_str().unwrap_or("?")
                );
            });
        }
        TaskCmd::Unassign { id } => {
            let result = client.call("task.unassign", json!({"id": id}))?;
            done(json_out, &result, || println!("unassigned {id}"));
        }
        TaskCmd::Done { id } => {
            let result = client.call("task.done", json!({"id": id}))?;
            done(json_out, &result, || println!("completed {id}"));
        }
        TaskCmd::Block { id, reason } => {
            let result = client.call(
                "task.block",
                json!({"id": id, "reason": reason, "author": identity()}),
            )?;
            done(json_out, &result, || {
                println!("blocked {id}: {reason}");
            });
        }
        TaskCmd::Unblock { id } => {
            let result = client.call("task.unblock", json!({"id": id, "author": identity()}))?;
            done(json_out, &result, || println!("unblocked {id}"));
        }
        TaskCmd::Ask {
            id,
            prompt,
            kind,
            options,
        } => {
            let kind = match kind.as_str() {
                "freetext" | "text" => "freetext",
                "single" | "single_select" => "single_select",
                "multi" | "multi_select" => "multi_select",
                "bool" | "boolean" | "yesno" => "boolean",
                other => anyhow::bail!(
                    "invalid question kind '{other}' (freetext | single | multi | bool)"
                ),
            };
            let result = client.call(
                "task.question.add",
                json!({
                    "id": id,
                    "prompt": prompt,
                    "kind": kind,
                    "options": options,
                    "author": identity(),
                }),
            )?;
            done(json_out, &result, || {
                let n = result["task"]["questions"]
                    .as_array()
                    .map(Vec::len)
                    .unwrap_or(0);
                println!(
                    "asked question on {id} ({n} total); the card is blocked until the user answers"
                );
            });
        }
        TaskCmd::Questions { id } => {
            let result = client.call("task.get", json!({"id": id, "with_children": false}))?;
            done(json_out, &result, || {
                let questions = result["task"]["questions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if questions.is_empty() {
                    println!("no questions on {id}");
                    return;
                }
                for q in questions {
                    println!(
                        "[{}] ({}) {}",
                        q["id"].as_str().unwrap_or("?"),
                        q["kind"].as_str().unwrap_or("?"),
                        q["prompt"].as_str().unwrap_or("?"),
                    );
                    if let Some(options) = q["options"].as_array().filter(|o| !o.is_empty()) {
                        println!(
                            "  options: {}",
                            options
                                .iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(" | ")
                        );
                    }
                    match q["answer"].as_object() {
                        Some(a) => {
                            let selected: Vec<&str> = a
                                .get("selected")
                                .and_then(Value::as_array)
                                .map(|s| s.iter().filter_map(Value::as_str).collect())
                                .unwrap_or_default();
                            if !selected.is_empty() {
                                println!("  answer: {}", selected.join(", "));
                            }
                            if let Some(text) = a.get("text").and_then(Value::as_str) {
                                println!(
                                    "  {}: {text}",
                                    if selected.is_empty() {
                                        "answer"
                                    } else {
                                        "note"
                                    }
                                );
                            }
                        }
                        None => println!("  answer: (pending)"),
                    }
                    if let Some(f) = q["follow_up"].as_str() {
                        println!("  follow-up from the user: {f}");
                    }
                }
            });
        }
        TaskCmd::Reassign { id, board } => {
            let result = client.call(
                "task.reassign",
                json!({"id": id, "board": board, "author": identity()}),
            )?;
            done(json_out, &result, || {
                println!("reassigned {id} to board {board}");
            });
        }
        TaskCmd::Log {
            id,
            text,
            attach,
            attach_name,
        } => {
            let mut params = json!({"id": id, "text": text, "author": identity()});
            if let Some(path) = attach {
                let (name, data) = read_attachment_file(&path, attach_name)?;
                params["attachment"] = json!({"name": name, "data": data});
            }
            let result = client.call("task.worklog.append", params)?;
            done(json_out, &result, || println!("logged"));
        }
        TaskCmd::Attach(cmd) => run_attach(client, json_out, cmd)?,
    }
    Ok(())
}

/// Read a file for upload: returns its attachment name and base64 payload.
fn read_attachment_file(path: &std::path::Path, name: Option<String>) -> Result<(String, String)> {
    use base64::Engine;
    let name = match name {
        Some(n) => n,
        None => path
            .file_name()
            .and_then(|n| n.to_str())
            .map(str::to_string)
            .ok_or_else(|| anyhow::anyhow!("cannot derive a name from {}", path.display()))?,
    };
    let bytes =
        std::fs::read(path).map_err(|e| anyhow::anyhow!("cannot read {}: {e}", path.display()))?;
    if bytes.len() > crate::daemon::store::MAX_ATTACHMENT_BYTES {
        anyhow::bail!(
            "{} exceeds the {} MiB attachment limit",
            path.display(),
            crate::daemon::store::MAX_ATTACHMENT_BYTES / (1024 * 1024)
        );
    }
    Ok((
        name,
        base64::engine::general_purpose::STANDARD.encode(bytes),
    ))
}

fn run_attach(mut client: Client, json_out: bool, cmd: crate::cli::AttachCmd) -> Result<()> {
    use crate::cli::AttachCmd;
    match cmd {
        AttachCmd::Add {
            id,
            path,
            name,
            mime,
        } => {
            let (name, data) = read_attachment_file(&path, name)?;
            let mut params = json!({"id": id, "name": name, "data": data, "author": identity()});
            if let Some(mime) = mime {
                params["mime"] = json!(mime);
            }
            let result = client.call("task.attachment.add", params)?;
            done(json_out, &result, || {
                let a = &result["attachment"];
                println!(
                    "attached {} ({}, {} bytes) to {id}",
                    a["name"].as_str().unwrap_or("?"),
                    a["id"].as_str().unwrap_or("?"),
                    a["size"],
                );
            });
        }
        AttachCmd::List { id } => {
            let result = client.call("task.attachment.list", json!({"id": id}))?;
            done(json_out, &result, || {
                let attachments = result["attachments"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                if attachments.is_empty() {
                    println!("no attachments");
                    return;
                }
                println!(
                    "{:<15} {:<32} {:>9} {:<24} UPDATED",
                    "ID", "NAME", "SIZE", "MIME"
                );
                for a in attachments {
                    println!(
                        "{:<15} {:<32} {:>9} {:<24} {}",
                        a["id"].as_str().unwrap_or("?"),
                        a["name"].as_str().unwrap_or("?"),
                        a["size"],
                        a["mime"].as_str().unwrap_or("?"),
                        a["updated_at"].as_str().unwrap_or("?"),
                    );
                }
            });
        }
        AttachCmd::Get { id, file, out } => {
            let result = client.call("task.attachment.get", json!({"id": id, "file": file}))?;
            write_attachment_result(&result, out)?;
        }
        AttachCmd::Rm { id, file } => {
            let result = client.call(
                "task.attachment.remove",
                json!({"id": id, "file": file, "author": identity()}),
            )?;
            done(json_out, &result, || {
                println!(
                    "removed {} from {id}",
                    result["removed"]["name"].as_str().unwrap_or(&file)
                );
            });
        }
    }
    Ok(())
}

/// Print/write a fetched attachment (`{attachment, data}` result): text to
/// stdout, binary to a file whose path is printed; `--out` overrides, `-`
/// streams raw bytes to stdout.
fn write_attachment_result(
    result: &serde_json::Value,
    out: Option<std::path::PathBuf>,
) -> Result<()> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(result["data"].as_str().unwrap_or_default())
        .map_err(|e| anyhow::anyhow!("daemon returned invalid base64: {e}"))?;
    let att = &result["attachment"];
    let name = att["name"].as_str().unwrap_or("attachment");
    let mime = att["mime"].as_str().unwrap_or("application/octet-stream");
    match out {
        Some(path) if path == std::path::Path::new("-") => {
            use std::io::Write;
            std::io::stdout().write_all(&bytes)?;
        }
        Some(path) => {
            std::fs::write(&path, &bytes)
                .map_err(|e| anyhow::anyhow!("cannot write {}: {e}", path.display()))?;
            println!("{}", path.display());
        }
        None if crate::model::mime_is_text(mime) => {
            print!("{}", String::from_utf8_lossy(&bytes));
        }
        None => {
            // Server-validated names carry no path separators.
            let path = std::env::current_dir()?.join(name);
            std::fs::write(&path, &bytes)
                .map_err(|e| anyhow::anyhow!("cannot write {}: {e}", path.display()))?;
            println!("{}", path.display());
        }
    }
    Ok(())
}

fn resolve_tag_ids(client: &mut Client, board: &str, keys: &[String]) -> Result<Vec<String>> {
    if keys.is_empty() {
        return Ok(Vec::new());
    }
    let result = client.call("tag.list", json!({"board": board}))?;
    let available = result["tags"].as_array().cloned().unwrap_or_default();
    keys.iter()
        .map(|key| {
            available
                .iter()
                .find(|tag| {
                    tag["id"].as_str() == Some(key)
                        || tag["name"]
                            .as_str()
                            .is_some_and(|name| name.eq_ignore_ascii_case(key))
                })
                .and_then(|tag| tag["id"].as_str())
                .map(str::to_owned)
                .ok_or_else(|| anyhow::anyhow!("no tag '{key}' on board '{board}'"))
        })
        .collect()
}

// ----- mail -------------------------------------------------------------------

fn run_mail(cmd: MailCmd, dirs: &Dirs, json_out: bool) -> Result<()> {
    let mut client = Client::connect(dirs)?;
    match cmd {
        MailCmd::Send {
            to,
            body,
            task,
            subject,
            attach,
        } => {
            let mut params = json!({"to": to, "body": body, "task": task, "from": identity()});
            if let Some(subject) = subject {
                params["subject"] = json!(subject);
            }
            if !attach.is_empty() {
                let mut attachments = Vec::with_capacity(attach.len());
                for path in &attach {
                    let (name, data) = read_attachment_file(path, None)?;
                    attachments.push(json!({"name": name, "data": data}));
                }
                params["attachments"] = json!(attachments);
            }
            let result = client.call("mail.send", params)?;
            done(json_out, &result, || {
                println!(
                    "sent {} to {}",
                    result["message"]["id"].as_str().unwrap_or("?"),
                    result["message"]["to"].as_str().unwrap_or("?")
                );
            });
        }
        MailCmd::Inbox {
            unread,
            archived,
            mailbox,
        } => {
            let mailbox = mailbox.unwrap_or_else(identity);
            let result = client.call(
                "mail.list",
                json!({"mailbox": mailbox, "unread_only": unread}),
            )?;
            done(json_out, &result, || {
                // The daemon returns everything; hide archived unless asked.
                let messages: Vec<_> = result["messages"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|m| m["archived_at"].is_null() != archived)
                    .collect();
                if messages.is_empty() {
                    println!("no messages");
                    return;
                }
                for m in messages {
                    let read = if m["acked_at"].is_null() {
                        "unread"
                    } else {
                        "read"
                    };
                    let n_att = m["attachments"].as_array().map_or(0, Vec::len);
                    let att_note = if n_att > 0 {
                        format!(" ({n_att} attachment(s))")
                    } else {
                        String::new()
                    };
                    println!(
                        "[{}] {} from {} ({}){}{}",
                        m["id"].as_str().unwrap_or("?"),
                        m["sent_at"].as_str().unwrap_or("?"),
                        m["from"].as_str().unwrap_or("?"),
                        read,
                        m["task"]
                            .as_str()
                            .map(|t| format!(" re {t}"))
                            .unwrap_or_default(),
                        att_note,
                    );
                    if let Some(subject) = m["subject"].as_str() {
                        println!("  subject: {subject}");
                    }
                    println!("  {}", m["body"].as_str().unwrap_or(""));
                }
            });
        }
        MailCmd::Ack { ids } => {
            let result = client.call("mail.ack", json!({"ids": ids}))?;
            done(json_out, &result, || {
                println!("acked {} message(s)", result["acked"]);
            });
        }
        MailCmd::Archive { ids } => {
            let result = client.call("mail.archive", json!({"ids": ids}))?;
            done(json_out, &result, || {
                println!("archived {} message(s)", result["archived"]);
            });
        }
        MailCmd::Unarchive { ids } => {
            let result = client.call("mail.unarchive", json!({"ids": ids}))?;
            done(json_out, &result, || {
                println!("unarchived {} message(s)", result["unarchived"]);
            });
        }
        MailCmd::Get { id, file, out } => {
            let result =
                client.call("mail.attachment.get", json!({"message": id, "file": file}))?;
            write_attachment_result(&result, out)?;
        }
        MailCmd::Prune { older_than } => {
            // Omit the param when unset so the daemon's configured default applies.
            let params = match older_than {
                Some(days) => json!({"older_than_days": days}),
                None => json!({}),
            };
            let result = client.call("mail.prune", params)?;
            done(json_out, &result, || {
                println!("pruned {} message(s)", result["pruned"]);
            });
        }
    }
    Ok(())
}

// ----- chat -------------------------------------------------------------------

fn run_chat(cmd: ChatCmd, dirs: &Dirs, json_out: bool) -> Result<()> {
    let mut client = Client::connect(dirs)?;
    match cmd {
        ChatCmd::List { workspace, all } => {
            let workspace = workspace.or_else(env_workspace);
            let result = client.call(
                "chat.list",
                json!({"workspace": workspace, "open_only": !all}),
            )?;
            done(json_out, &result, || {
                let chats = result["chats"].as_array().cloned().unwrap_or_default();
                if chats.is_empty() {
                    println!("no chats");
                    return;
                }
                println!(
                    "{:<16} {:<12} {:<8} {:<4} TITLE",
                    "ID", "WORKSPACE", "STATUS", "N"
                );
                for c in chats {
                    println!(
                        "{:<16} {:<12} {:<8} {:<4} {}",
                        c["id"].as_str().unwrap_or("?"),
                        c["workspace"].as_str().unwrap_or("?"),
                        c["status"].as_str().unwrap_or("?"),
                        c["participants"].as_array().map(Vec::len).unwrap_or(0),
                        c["title"].as_str().unwrap_or("?"),
                    );
                }
            });
        }
        ChatCmd::Show { id } => {
            let result = client.call("chat.get", json!({"id": id}))?;
            done(json_out, &result, || {
                let c = &result["chat"];
                println!(
                    "{} — {} ({})",
                    c["id"].as_str().unwrap_or("?"),
                    c["title"].as_str().unwrap_or("?"),
                    c["status"].as_str().unwrap_or("?"),
                );
                println!(
                    "participants: {}",
                    c["participants"]
                        .as_array()
                        .map(|p| p
                            .iter()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(", "))
                        .unwrap_or_default()
                );
                for m in result["messages"].as_array().cloned().unwrap_or_default() {
                    println!(
                        "\n[{}] {}:",
                        m["sent_at"].as_str().unwrap_or("?"),
                        m["from"].as_str().unwrap_or("?"),
                    );
                    println!("{}", m["body"].as_str().unwrap_or(""));
                }
            });
        }
        ChatCmd::Post { id, body } => {
            let result = client.call(
                "chat.post",
                json!({"id": id, "body": body, "from": chat_identity()}),
            )?;
            done(json_out, &result, || {
                println!(
                    "posted {} to {id}",
                    result["message"]["id"].as_str().unwrap_or("?")
                );
            });
        }
        ChatCmd::Close { id } => {
            let result = client.call("chat.close", json!({"id": id}))?;
            done(json_out, &result, || println!("closed {id}"));
        }
    }
    Ok(())
}

/// Columns a card in `column_id` may move to: the column's explicit
/// `transitions` list when set, otherwise its order-adjacent neighbors.
/// Mirrors the daemon's rule (`Store::allowed_transitions`).
fn allowed_destinations(columns: &[Value], column_id: &str) -> Vec<Value> {
    let Some(col) = columns.iter().find(|c| c["id"].as_str() == Some(column_id)) else {
        return Vec::new();
    };
    if let Some(ids) = col["transitions"].as_array() {
        return ids
            .iter()
            .filter_map(Value::as_str)
            .filter_map(|id| {
                columns
                    .iter()
                    .find(|c| c["id"].as_str() == Some(id))
                    .cloned()
            })
            .collect();
    }
    let Some(pos) = columns
        .iter()
        .position(|c| c["id"].as_str() == Some(column_id))
    else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if pos > 0 {
        out.push(columns[pos - 1].clone());
    }
    if pos + 1 < columns.len() {
        out.push(columns[pos + 1].clone());
    }
    out
}

// ----- board rendering ----------------------------------------------------------

fn render_board(board: &Value) {
    let columns = board["columns"].as_array().cloned().unwrap_or_default();
    let tasks = board["tasks"].as_array().cloned().unwrap_or_default();
    for (i, col) in columns.iter().enumerate() {
        let col_id = col["id"].as_str().unwrap_or("");
        let in_col: Vec<&Value> = tasks
            .iter()
            .filter(|t| t["column"].as_str() == Some(col_id))
            .collect();
        println!(
            "── {} ({}) {}",
            col["name"].as_str().unwrap_or("?"),
            in_col.len(),
            if i + 1 == columns.len() { "[done]" } else { "" }
        );
        for t in in_col {
            let assignee = t["assignee"]
                .as_str()
                .map(|a| format!(" @{a}"))
                .unwrap_or_default();
            let blocked = if t["blocked"].is_object() {
                " [blocked]"
            } else {
                ""
            };
            let queued = if t["queued_at"].is_string() {
                " [queued]"
            } else {
                ""
            };
            let sub = t["parent"].as_str().map(|_| "  ↳ ").unwrap_or("  ");
            println!(
                "{}{} {}{}{}{}",
                sub,
                t["id"].as_str().unwrap_or("?"),
                t["title"].as_str().unwrap_or("?"),
                assignee,
                blocked,
                queued,
            );
        }
    }
}

fn render_task(result: &Value) {
    let t = &result["task"];
    println!(
        "{} — {}",
        t["id"].as_str().unwrap_or("?"),
        t["title"].as_str().unwrap_or("?")
    );
    println!(
        "board: {}   column: {}   assignee: {}",
        t["board"].as_str().unwrap_or("?"),
        t["column"].as_str().unwrap_or("?"),
        t["assignee"].as_str().unwrap_or("-")
    );
    if let Some(repo) = t["repository"].as_str() {
        println!("repository: {repo}");
    }
    if let Some(worktree) = t["worktree"].as_str() {
        println!("worktree: {worktree}");
    }
    if let Some(tags) = t["tags"].as_array().filter(|tags| !tags.is_empty()) {
        println!(
            "tags: {}",
            tags.iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    if let Some(parent) = t["parent"].as_str() {
        println!("parent: {parent}");
    }
    if let Some(b) = t["blocked"].as_object() {
        println!(
            "blocked: {} (by {} at {})",
            b.get("reason").and_then(Value::as_str).unwrap_or("?"),
            b.get("by").and_then(Value::as_str).unwrap_or("?"),
            b.get("at").and_then(Value::as_str).unwrap_or("?"),
        );
    }
    if let Some(at) = t["queued_at"].as_str() {
        println!("queued: waiting for a free slot in this column (since {at})");
    }
    let unanswered = t["questions"]
        .as_array()
        .map(|qs| qs.iter().filter(|q| q["answer"].is_null()).count())
        .unwrap_or(0);
    if unanswered > 0 {
        println!(
            "questions: {unanswered} unanswered — `aciddog-task task questions {}`",
            t["id"].as_str().unwrap_or("?")
        );
    }
    let desc = t["description"].as_str().unwrap_or("");
    if !desc.is_empty() {
        println!("\n{desc}");
    }
    if let Some(children) = result["children"].as_array().filter(|c| !c.is_empty()) {
        println!("\nsubtasks:");
        for c in children {
            println!(
                "  {} {} [{}]",
                c["id"].as_str().unwrap_or("?"),
                c["title"].as_str().unwrap_or("?"),
                c["column"].as_str().unwrap_or("?")
            );
        }
    }
    if let Some(attachments) = t["attachments"].as_array().filter(|a| !a.is_empty()) {
        println!("\nattachments:");
        for a in attachments {
            println!(
                "  {} ({}, {} bytes, {})",
                a["name"].as_str().unwrap_or("?"),
                a["id"].as_str().unwrap_or("?"),
                a["size"],
                a["mime"].as_str().unwrap_or("?"),
            );
        }
    }
    if let Some(log) = t["worklog"].as_array().filter(|l| !l.is_empty()) {
        println!("\nworklog:");
        for entry in log {
            let attachment = match entry["attachment"]["kind"].as_str() {
                Some("file") => format!(
                    " [file: {}]",
                    entry["attachment"]["name"].as_str().unwrap_or("?")
                ),
                Some("chat_log") => " [chat log]".to_string(),
                _ => String::new(),
            };
            println!(
                "  [{}] {}: {}{attachment}",
                entry["at"].as_str().unwrap_or("?"),
                entry["author"].as_str().unwrap_or("?"),
                entry["text"].as_str().unwrap_or("")
            );
        }
    }
}
