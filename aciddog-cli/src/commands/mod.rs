pub mod agent;
pub mod api;
pub mod auth;
pub mod bench;
pub mod cron;
pub mod fsgit;
pub mod misc;
pub mod panes;
pub mod passthrough;
pub mod pkg;
pub mod pkgdraft;
pub mod state;
pub mod subman;
pub mod task;
pub mod term;
pub mod test;
pub mod webhook;
pub mod workspace;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::cli::Command;
use crate::client::Ctx;
use crate::output::print_json;

pub async fn dispatch(ctx: &Ctx, cmd: Command) -> Result<()> {
    match cmd {
        Command::Status => auth::status(ctx).await,
        Command::Login {
            user,
            password,
            password_stdin,
        } => auth::login(ctx, &user, password, password_stdin).await,
        Command::Logout => auth::logout(ctx),
        Command::Whoami => auth::whoami(ctx).await,
        Command::Api {
            method,
            path,
            body,
            include,
        } => api::run(ctx, &method, &path, body.as_deref(), include).await,
        Command::Info => state::info(ctx).await,
        Command::Health => state::health(ctx).await,
        Command::State { ws } => state::state(ctx, &ws).await,
        Command::Events { topics, sse } => state::events(ctx, topics.as_deref(), sse).await,
        Command::Workspace(c) => workspace::run(ctx, c).await,
        Command::Tab(c) => panes::tab(ctx, c).await,
        Command::Pane(c) => panes::pane(ctx, c).await,
        Command::Layout(c) => panes::layout(ctx, c).await,
        Command::Desktop(c) => workspace::desktop(ctx, c).await,
        Command::Agent(c) => agent::run(ctx, c).await,
        Command::Script(c) => agent::script(ctx, c).await,
        Command::Test(c) => test::run(ctx, c).await,
        Command::Bench(c) => bench::run(ctx, c).await,
        Command::Cron(c) => cron::run(ctx, c).await,
        Command::Runner(c) => agent::runner(ctx, c).await,
        Command::Task(c) => task::run(ctx, c).await,
        Command::Mail(c) => task::mail(ctx, c).await,
        Command::Chat(c) => task::chat(ctx, c).await,
        Command::Memory(c) => misc::memory(ctx, c).await,
        Command::Chatlog(c) => misc::chatlog(ctx, c).await,
        Command::Fs(c) => fsgit::fs(ctx, c).await,
        Command::Git(c) => fsgit::git(ctx, c).await,
        Command::Repo(c) => fsgit::repo(ctx, c).await,
        Command::Gitcred(c) => fsgit::gitcred(ctx, c).await,
        Command::Pkg(c) => pkg::run(ctx, c).await,
        Command::Subman(c) => subman::run(ctx, c).await,
        Command::Env(c) => passthrough::env(ctx, c).await,
        Command::Remote(c) => passthrough::remote(ctx, c).await,
        Command::Model(c) => passthrough::model(ctx, c).await,
        Command::Webhook(c) => webhook::run(ctx, c).await,
        Command::Term(c) => term::run(ctx, c).await,
    }
}

/// Print a payload: identical in --json and human mode unless the caller
/// rendered a table instead. Void mutations (empty bodies) read as `ok` in
/// human mode instead of a bare `null`.
pub fn emit(ctx: &Ctx, v: &Value) {
    if v.is_null() && !ctx.json {
        println!("ok");
        return;
    }
    print_json(v);
}

/// Resolve a workspace argument (id or name) to a workspace id. Falls back to
/// $ACIDDOG_WORKSPACE then $HERDR_WORKSPACE_ID (set inside workspace PTYs).
/// Names resolve client-side via GET /api/state.
pub async fn resolve_ws(ctx: &Ctx, arg: &Option<String>) -> Result<String> {
    let wanted = match arg {
        Some(w) => w.clone(),
        None => std::env::var("ACIDDOG_WORKSPACE")
            .or_else(|_| std::env::var("HERDR_WORKSPACE_ID"))
            .ok()
            .filter(|s| !s.is_empty())
            .context(
                "no workspace given: pass -w/--workspace <id|name> or set $ACIDDOG_WORKSPACE",
            )?,
    };
    let snapshot = ctx.client.get("/api/state", &[]).await?;
    let empty = Vec::new();
    let workspaces = snapshot
        .get("workspaces")
        .and_then(|v| v.as_array())
        .unwrap_or(&empty);
    if workspaces
        .iter()
        .any(|w| w.get("id").and_then(|v| v.as_str()) == Some(wanted.as_str()))
    {
        return Ok(wanted);
    }
    let matches: Vec<&str> = workspaces
        .iter()
        .filter(|w| w.get("name").and_then(|v| v.as_str()) == Some(wanted.as_str()))
        .filter_map(|w| w.get("id").and_then(|v| v.as_str()))
        .collect();
    match matches.as_slice() {
        [id] => Ok(id.to_string()),
        [] => bail!("no workspace with id or name {wanted:?} (see `aciddog workspace list`)"),
        many => bail!(
            "workspace name {wanted:?} is ambiguous — use an id: {}",
            many.join(", ")
        ),
    }
}

/// Resolve a `WsOpt` to a workspace id.
pub async fn ws_id(ctx: &Ctx, ws: &crate::cli::WsOpt) -> Result<String> {
    resolve_ws(ctx, &ws.workspace).await
}

/// Read an argument that is inline text, `@file`, or `-` for stdin.
pub fn arg_content(arg: &str) -> Result<String> {
    if arg == "-" {
        let mut buf = String::new();
        use std::io::Read;
        std::io::stdin().read_to_string(&mut buf)?;
        Ok(buf)
    } else if let Some(path) = arg.strip_prefix('@') {
        std::fs::read_to_string(path).with_context(|| format!("failed to read {path}"))
    } else {
        Ok(arg.to_string())
    }
}

/// Read content from a file path, or stdin when `-`.
pub fn from_content(from: &str) -> Result<String> {
    if from == "-" {
        arg_content("-")
    } else {
        std::fs::read_to_string(from).with_context(|| format!("failed to read {from}"))
    }
}

/// Parse an optional JSON argument (inline / @file / stdin), default `{}`.
pub fn json_params(arg: Option<&str>) -> Result<Value> {
    match arg {
        None => Ok(Value::Object(Default::default())),
        Some(a) => {
            let raw = arg_content(a)?;
            serde_json::from_str(&raw).with_context(|| format!("params is not valid JSON: {raw}"))
        }
    }
}

/// Read a file as pure base64 (no data-URL prefix) plus its basename.
pub fn file_base64(path: &str) -> Result<(String, String)> {
    use base64::Engine;
    let bytes = std::fs::read(path).with_context(|| format!("failed to read {path}"))?;
    let name = std::path::Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string());
    Ok((
        name,
        base64::engine::general_purpose::STANDARD.encode(bytes),
    ))
}

/// Decode base64 to a file, or raw bytes to stdout when `out` is `-`.
pub fn write_base64(data: &str, out: &str) -> Result<()> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data.trim())
        .context("response payload is not valid base64")?;
    if out == "-" {
        use std::io::Write;
        std::io::stdout().write_all(&bytes)?;
    } else {
        std::fs::write(out, bytes).with_context(|| format!("failed to write {out}"))?;
        eprintln!("wrote {out}");
    }
    Ok(())
}
