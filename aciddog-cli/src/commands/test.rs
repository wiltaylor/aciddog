use anyhow::Result;
use serde_json::{Value, json};

use crate::cli::TestCmd;
use crate::client::Ctx;
use crate::commands::{emit, ws_id};
use crate::output::{EXIT_API, coded, print_table, str_field};

pub async fn run(ctx: &Ctx, cmd: TestCmd) -> Result<()> {
    match cmd {
        TestCmd::List { ws } => {
            let id = ws_id(ctx, &ws).await?;
            let snapshot = ctx.client.get("/api/state", &[]).await?;
            let tests = snapshot
                .get("workspaces")
                .and_then(|w| w.as_array())
                .and_then(|ws| {
                    ws.iter()
                        .find(|w| w.get("id").and_then(|i| i.as_str()) == Some(id.as_str()))
                })
                .and_then(|w| w.get("tests"))
                .cloned()
                .unwrap_or(json!([]));
            emit(ctx, &tests);
        }
        TestCmd::Save {
            name,
            ws,
            command,
            repo,
            dir,
            timeout_secs,
            env,
            env_template,
            env_ttl,
            rename_from,
        } => {
            let id = ws_id(ctx, &ws).await?;
            let mut body = json!({
                "workspace_id": id,
                "name": name,
                "command": command,
                "timeout_secs": timeout_secs,
                "env": env,
            });
            let obj = body.as_object_mut().unwrap();
            if let Some(r) = repo {
                obj.insert("repo".into(), Value::String(r));
            }
            if let Some(d) = dir {
                obj.insert("dir".into(), Value::String(d));
            }
            if let Some(t) = env_template {
                obj.insert(
                    "environment".into(),
                    json!({"template": t, "ttl_minutes": env_ttl}),
                );
            }
            if let Some(prev) = rename_from {
                obj.insert("prev_name".into(), Value::String(prev));
            }
            let v = ctx
                .client
                .post("/api/workspace/test_def/save", body)
                .await?;
            emit(ctx, &v);
        }
        TestCmd::Rm { name, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/workspace/test_def/delete",
                    json!({"workspace_id": id, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
        TestCmd::Run { test, ws, follow } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post("/api/test/run", json!({"workspace_id": id, "test": test}))
                .await?;
            let run_id = v.get("run").map(|r| str_field(r, "id")).unwrap_or_default();
            if follow && !run_id.is_empty() {
                eprintln!("run {run_id} started");
                return follow_output(ctx, &id, &run_id, 0).await;
            }
            emit(ctx, &v);
        }
        TestCmd::Cancel { run_id, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/test/cancel",
                    json!({"workspace_id": id, "run_id": run_id}),
                )
                .await?;
            emit(ctx, &v);
        }
        TestCmd::Runs { ws, test } => {
            let id = ws_id(ctx, &ws).await?;
            let mut query = vec![("workspace", id)];
            if let Some(t) = test {
                query.push(("test", t));
            }
            let v = ctx.client.get("/api/test/runs", &query).await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                let empty = Vec::new();
                let runs = v.get("runs").and_then(|r| r.as_array()).unwrap_or(&empty);
                let rows: Vec<Vec<String>> = runs
                    .iter()
                    .map(|r| {
                        vec![
                            str_field(r, "id"),
                            str_field(r, "test"),
                            str_field(r, "status"),
                            str_field(r, "started_at"),
                        ]
                    })
                    .collect();
                print_table(&["RUN", "TEST", "STATUS", "STARTED"], &rows);
            }
        }
        TestCmd::Output {
            run_id,
            ws,
            cursor,
            follow,
        } => {
            let id = ws_id(ctx, &ws).await?;
            if follow {
                return follow_output(ctx, &id, &run_id, cursor).await;
            }
            let v = ctx
                .client
                .get(
                    "/api/test/output",
                    &[
                        ("workspace", id),
                        ("run", run_id),
                        ("cursor", cursor.to_string()),
                    ],
                )
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                print!("{}", str_field(&v, "data"));
            }
        }
    }
    Ok(())
}

/// Cursor-poll a run's output until it finishes; exit code reflects the final
/// status (passed → 0, anything else → 1).
async fn follow_output(ctx: &Ctx, workspace: &str, run: &str, mut cursor: u64) -> Result<()> {
    use std::io::Write;
    loop {
        let v = ctx
            .client
            .get(
                "/api/test/output",
                &[
                    ("workspace", workspace.to_string()),
                    ("run", run.to_string()),
                    ("cursor", cursor.to_string()),
                ],
            )
            .await?;
        let data = str_field(&v, "data");
        if !data.is_empty() {
            print!("{data}");
            std::io::stdout().flush().ok();
        }
        if let Some(c) = v.get("cursor").and_then(|c| c.as_u64()) {
            cursor = c;
        }
        if v.get("done").and_then(|d| d.as_bool()).unwrap_or(false) {
            let status = str_field(&v, "status");
            eprintln!("\nrun {run}: {status}");
            if status != "passed" {
                return Err(coded(EXIT_API, format!("test run finished: {status}")));
            }
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}
