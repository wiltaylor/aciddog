//! CLI command implementations: thin wrappers over the daemon socket.
//! Agents run these commands from their shell — `ACIDDOG_TASK_AGENT` (set by
//! aciddog-run) makes mail/worklog default to the agent's identity.

use anyhow::Result;
use serde_json::{Value, json};

use crate::cli::{AgentCmd, Cli, ColumnCmd, Command, MailCmd, TaskCmd, TemplateCmd};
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
                    "task": std::env::var("ACIDDOG_TASK_TASK").ok(),
                }));
            } else {
                println!("{me}");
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
        Command::Board => {
            let result = Client::connect(dirs)?.call("board.get", json!({}))?;
            if json_out {
                print_json(&result);
            } else {
                render_board(&result);
            }
        }
        Command::Agent(cmd) => run_agent(cmd, dirs, json_out)?,
        Command::Template(cmd) => run_template(cmd, dirs, json_out)?,
        Command::Column(cmd) => run_column(cmd, dirs, json_out)?,
        Command::Task(cmd) => run_task(cmd, dirs, json_out)?,
        Command::Mail(cmd) => run_mail(cmd, dirs, json_out)?,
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
        AgentCmd::Register { name, harness, cwd } => {
            let result = client.call(
                "agent.register",
                json!({"name": name, "harness": harness, "cwd": cwd}),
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
        AgentCmd::List => {
            let result = client.call("agent.list", json!({}))?;
            done(json_out, &result, || {
                let agents = result["agents"].as_array().cloned().unwrap_or_default();
                if agents.is_empty() {
                    println!("no agents registered");
                    return;
                }
                println!(
                    "{:<16} {:<22} {:<10} {:<8} {:<8} STATE",
                    "ID", "NAME", "KIND", "STATUS", "HARNESS"
                );
                for a in agents {
                    println!(
                        "{:<16} {:<22} {:<10} {:<8} {:<8} {}",
                        a["id"].as_str().unwrap_or("?"),
                        a["name"].as_str().unwrap_or("?"),
                        a["kind"].as_str().unwrap_or("?"),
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

// ----- templates --------------------------------------------------------------

fn parse_env(pairs: &[String]) -> Result<serde_json::Map<String, Value>> {
    let mut map = serde_json::Map::new();
    for pair in pairs {
        let Some((k, v)) = pair.split_once('=') else {
            anyhow::bail!("--env must be KEY=VALUE, got '{pair}'");
        };
        map.insert(k.to_string(), json!(v));
    }
    Ok(map)
}

fn run_template(cmd: TemplateCmd, dirs: &Dirs, json_out: bool) -> Result<()> {
    let mut client = Client::connect(dirs)?;
    match cmd {
        TemplateCmd::Add {
            name,
            harness,
            cwd,
            args,
            env,
            boot_message,
            restart_on_crash,
        } => {
            let result = client.call(
                "template.create",
                json!({
                    "name": name,
                    "harness": harness,
                    "cwd": cwd,
                    "args": args,
                    "env": parse_env(&env)?,
                    "boot_message": boot_message,
                    "restart_on_crash": restart_on_crash,
                }),
            )?;
            done(json_out, &result, || {
                println!(
                    "created template {} ({})",
                    result["template"]["name"].as_str().unwrap_or("?"),
                    result["template"]["id"].as_str().unwrap_or("?")
                );
            });
        }
        TemplateCmd::List => {
            let result = client.call("template.list", json!({}))?;
            done(json_out, &result, || {
                let templates = result["templates"].as_array().cloned().unwrap_or_default();
                if templates.is_empty() {
                    println!("no templates");
                    return;
                }
                println!("{:<18} {:<22} {:<10} CWD", "ID", "NAME", "HARNESS");
                for t in templates {
                    println!(
                        "{:<18} {:<22} {:<10} {}",
                        t["id"].as_str().unwrap_or("?"),
                        t["name"].as_str().unwrap_or("?"),
                        t["harness"].as_str().unwrap_or("?"),
                        t["cwd"].as_str().unwrap_or("?"),
                    );
                }
            });
        }
        TemplateCmd::Show { template } => {
            let result = client.call("template.get", json!({"id": template}))?;
            print_json(&result); // detail view is JSON either way
        }
        TemplateCmd::Edit {
            template,
            harness,
            cwd,
            args,
            env,
            boot_message,
            restart_on_crash,
        } => {
            let mut params = json!({"id": template});
            if let Some(h) = harness {
                params["harness"] = json!(h);
            }
            if let Some(c) = cwd {
                params["cwd"] = json!(c);
            }
            if let Some(a) = args {
                params["args"] = json!(a);
            }
            if let Some(e) = env {
                params["env"] = Value::Object(parse_env(&e)?);
            }
            if let Some(b) = boot_message {
                params["boot_message"] = json!(b);
            }
            if let Some(r) = restart_on_crash {
                params["restart_on_crash"] = json!(r);
            }
            let result = client.call("template.update", params)?;
            done(json_out, &result, || println!("updated template"));
        }
        TemplateCmd::Rm { template } => {
            let result = client.call("template.delete", json!({"id": template}))?;
            done(json_out, &result, || println!("deleted template"));
        }
    }
    Ok(())
}

// ----- columns ----------------------------------------------------------------

fn run_column(cmd: ColumnCmd, dirs: &Dirs, json_out: bool) -> Result<()> {
    let mut client = Client::connect(dirs)?;
    match cmd {
        ColumnCmd::List => {
            let result = client.call("column.list", json!({}))?;
            done(json_out, &result, || {
                println!(
                    "{:<16} {:<16} {:<9} ALLOWED MOVES",
                    "ID", "NAME", "TERMINAL"
                );
                let cols = result["columns"].as_array().cloned().unwrap_or_default();
                for c in &cols {
                    let to = c["transitions_to"]
                        .as_array()
                        .map(|a| {
                            a.iter()
                                .filter_map(Value::as_str)
                                .collect::<Vec<_>>()
                                .join(", ")
                        })
                        .unwrap_or_default();
                    println!(
                        "{:<16} {:<16} {:<9} {}",
                        c["id"].as_str().unwrap_or("?"),
                        c["name"].as_str().unwrap_or("?"),
                        if c["terminal"].as_bool().unwrap_or(false) {
                            "yes"
                        } else {
                            "no"
                        },
                        if to.is_empty() { "(none)" } else { &to },
                    );
                }
            });
        }
        ColumnCmd::Add {
            name,
            after,
            terminal,
        } => {
            let result = client.call(
                "column.create",
                json!({"name": name, "after": after, "terminal": terminal}),
            )?;
            done(json_out, &result, || {
                println!(
                    "created column {} ({})",
                    result["column"]["name"].as_str().unwrap_or("?"),
                    result["column"]["id"].as_str().unwrap_or("?")
                );
            });
        }
        ColumnCmd::Rm { column } => {
            let result = client.call("column.delete", json!({"id": column}))?;
            done(json_out, &result, || println!("deleted column"));
        }
        ColumnCmd::Rename { column, new_name } => {
            let result = client.call("column.update", json!({"id": column, "name": new_name}))?;
            done(json_out, &result, || println!("renamed column"));
        }
        ColumnCmd::Allow { from, to } => {
            let result = client.call("column.update", json!({"id": from, "transitions_to": to}))?;
            done(json_out, &result, || {
                println!("updated allowed moves");
            });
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
        } => {
            let result = client.call(
                "task.create",
                json!({
                    "title": title,
                    "description": desc.unwrap_or_default(),
                    "parent": parent,
                    "column": column,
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
            }
        }
        TaskCmd::List {
            column,
            assignee,
            mine,
            parent,
        } => {
            let assignee = if mine { Some(identity()) } else { assignee };
            let result = client.call(
                "task.list",
                json!({"column": column, "assignee": assignee, "parent": parent}),
            )?;
            done(json_out, &result, || {
                let tasks = result["tasks"].as_array().cloned().unwrap_or_default();
                if tasks.is_empty() {
                    println!("no tasks");
                    return;
                }
                println!("{:<16} {:<16} {:<16} TITLE", "ID", "COLUMN", "ASSIGNEE");
                for t in tasks {
                    println!(
                        "{:<16} {:<16} {:<16} {}",
                        t["id"].as_str().unwrap_or("?"),
                        t["column"].as_str().unwrap_or("?"),
                        t["assignee"].as_str().unwrap_or("-"),
                        t["title"].as_str().unwrap_or("?"),
                    );
                }
            });
        }
        TaskCmd::Edit { id, title, desc } => {
            let mut params = json!({"id": id});
            if let Some(t) = title {
                params["title"] = json!(t);
            }
            if let Some(d) = desc {
                params["description"] = json!(d);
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
        TaskCmd::Assign {
            id,
            agent,
            template,
        } => {
            if agent.is_none() && template.is_none() {
                anyhow::bail!("task assign needs --agent or --template");
            }
            let result = client.call(
                "task.assign",
                json!({"id": id, "agent": agent, "template": template}),
            )?;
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
            // Resolve the terminal column and move there.
            let cols = client.call("column.list", json!({}))?;
            let terminal = cols["columns"]
                .as_array()
                .and_then(|a| a.iter().find(|c| c["terminal"].as_bool().unwrap_or(false)))
                .and_then(|c| c["id"].as_str().map(str::to_owned))
                .ok_or_else(|| anyhow::anyhow!("board has no terminal column"))?;
            let result = client.call("task.move", json!({"id": id, "to": terminal}))?;
            done(json_out, &result, || println!("completed {id}"));
        }
        TaskCmd::Log { id, text } => {
            let result = client.call(
                "task.worklog.append",
                json!({"id": id, "text": text, "author": identity()}),
            )?;
            done(json_out, &result, || println!("logged"));
        }
    }
    Ok(())
}

// ----- mail -------------------------------------------------------------------

fn run_mail(cmd: MailCmd, dirs: &Dirs, json_out: bool) -> Result<()> {
    let mut client = Client::connect(dirs)?;
    match cmd {
        MailCmd::Send { to, body, task } => {
            let result = client.call(
                "mail.send",
                json!({"to": to, "body": body, "task": task, "from": identity()}),
            )?;
            done(json_out, &result, || {
                println!(
                    "sent {} to {}",
                    result["message"]["id"].as_str().unwrap_or("?"),
                    result["message"]["to"].as_str().unwrap_or("?")
                );
            });
        }
        MailCmd::Inbox { unread, mailbox } => {
            let mailbox = mailbox.unwrap_or_else(identity);
            let result = client.call(
                "mail.list",
                json!({"mailbox": mailbox, "unread_only": unread}),
            )?;
            done(json_out, &result, || {
                let messages = result["messages"].as_array().cloned().unwrap_or_default();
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
                    println!(
                        "[{}] {} from {} ({}){}",
                        m["id"].as_str().unwrap_or("?"),
                        m["sent_at"].as_str().unwrap_or("?"),
                        m["from"].as_str().unwrap_or("?"),
                        read,
                        m["task"]
                            .as_str()
                            .map(|t| format!(" re {t}"))
                            .unwrap_or_default(),
                    );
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
        MailCmd::Prune { older_than } => {
            let result = client.call("mail.prune", json!({"older_than_days": older_than}))?;
            done(json_out, &result, || {
                println!("pruned {} message(s)", result["pruned"]);
            });
        }
    }
    Ok(())
}

// ----- board rendering ----------------------------------------------------------

fn render_board(board: &Value) {
    let columns = board["columns"].as_array().cloned().unwrap_or_default();
    let tasks = board["tasks"].as_array().cloned().unwrap_or_default();
    for col in &columns {
        let col_id = col["id"].as_str().unwrap_or("");
        let in_col: Vec<&Value> = tasks
            .iter()
            .filter(|t| t["column"].as_str() == Some(col_id))
            .collect();
        println!(
            "── {} ({}) {}",
            col["name"].as_str().unwrap_or("?"),
            in_col.len(),
            if col["terminal"].as_bool().unwrap_or(false) {
                "[terminal]"
            } else {
                ""
            }
        );
        for t in in_col {
            let assignee = t["assignee"]
                .as_str()
                .map(|a| format!(" @{a}"))
                .unwrap_or_default();
            let sub = t["parent"].as_str().map(|_| "  ↳ ").unwrap_or("  ");
            println!(
                "{}{} {}{}",
                sub,
                t["id"].as_str().unwrap_or("?"),
                t["title"].as_str().unwrap_or("?"),
                assignee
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
        "column: {}   assignee: {}",
        t["column"].as_str().unwrap_or("?"),
        t["assignee"].as_str().unwrap_or("-")
    );
    if let Some(parent) = t["parent"].as_str() {
        println!("parent: {parent}");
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
    if let Some(log) = t["worklog"].as_array().filter(|l| !l.is_empty()) {
        println!("\nworklog:");
        for entry in log {
            println!(
                "  [{}] {}: {}",
                entry["at"].as_str().unwrap_or("?"),
                entry["author"].as_str().unwrap_or("?"),
                entry["text"].as_str().unwrap_or("")
            );
        }
    }
}
