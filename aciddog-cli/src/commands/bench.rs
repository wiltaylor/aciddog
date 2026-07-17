use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::cli::BenchCmd;
use crate::client::Ctx;
use crate::commands::{arg_content, emit, ws_id};
use crate::output::{EXIT_API, coded, print_table, str_field};

pub async fn run(ctx: &Ctx, cmd: BenchCmd) -> Result<()> {
    match cmd {
        BenchCmd::List { ws } => {
            let id = ws_id(ctx, &ws).await?;
            let snapshot = ctx.client.get("/api/state", &[]).await?;
            let benchmarks = snapshot
                .get("workspaces")
                .and_then(|w| w.as_array())
                .and_then(|ws| {
                    ws.iter()
                        .find(|w| w.get("id").and_then(|i| i.as_str()) == Some(id.as_str()))
                })
                .and_then(|w| w.get("benchmarks"))
                .cloned()
                .unwrap_or(json!([]));
            emit(ctx, &benchmarks);
        }
        BenchCmd::Save {
            name,
            ws,
            command,
            repo,
            dir,
            timeout_secs,
            env,
            env_template,
            env_ttl,
            cases,
            cases_json,
            rename_from,
        } => {
            let id = ws_id(ctx, &ws).await?;
            let mut all_cases: Vec<Value> = cases
                .into_iter()
                .map(|name| json!({ "name": name }))
                .collect();
            if let Some(arg) = cases_json {
                let raw = arg_content(&arg)?;
                let parsed: Value = serde_json::from_str(&raw)
                    .with_context(|| format!("--cases-json is not valid JSON: {raw}"))?;
                match parsed {
                    Value::Array(items) => all_cases.extend(items),
                    _ => bail!("--cases-json must be a JSON array of case objects"),
                }
            }
            if all_cases.is_empty() {
                bail!("a benchmark needs at least one case (--case or --cases-json)");
            }
            let mut body = json!({
                "workspace_id": id,
                "name": name,
                "command": command,
                "timeout_secs": timeout_secs,
                "env": env,
                "cases": all_cases,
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
                .post("/api/workspace/benchmark_def/save", body)
                .await?;
            emit(ctx, &v);
        }
        BenchCmd::Rm { name, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/workspace/benchmark_def/delete",
                    json!({"workspace_id": id, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
        BenchCmd::Run {
            benchmark,
            ws,
            follow,
        } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/benchmark/run",
                    json!({"workspace_id": id, "benchmark": benchmark}),
                )
                .await?;
            let run_id = v.get("run").map(|r| str_field(r, "id")).unwrap_or_default();
            if follow && !run_id.is_empty() {
                eprintln!("run {run_id} started");
                return follow_output(ctx, &id, &run_id, 0).await;
            }
            emit(ctx, &v);
        }
        BenchCmd::Cancel { run_id, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/benchmark/cancel",
                    json!({"workspace_id": id, "run_id": run_id}),
                )
                .await?;
            emit(ctx, &v);
        }
        BenchCmd::Runs { ws, benchmark } => {
            let id = ws_id(ctx, &ws).await?;
            let mut query = vec![("workspace", id)];
            if let Some(b) = benchmark {
                query.push(("benchmark", b));
            }
            let v = ctx.client.get("/api/benchmark/runs", &query).await?;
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
                            str_field(r, "benchmark"),
                            str_field(r, "status"),
                            case_summary(r),
                            str_field(r, "started_at"),
                        ]
                    })
                    .collect();
                print_table(&["RUN", "BENCHMARK", "STATUS", "CASES", "STARTED"], &rows);
            }
        }
        BenchCmd::Output {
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
                    "/api/benchmark/output",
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

/// "passed/total" summary of a run's cases for the table view.
fn case_summary(run: &Value) -> String {
    let empty = Vec::new();
    let cases = run
        .get("cases")
        .and_then(|c| c.as_array())
        .unwrap_or(&empty);
    let passed = cases
        .iter()
        .filter(|c| c.get("status").and_then(|s| s.as_str()) == Some("passed"))
        .count();
    format!("{passed}/{} passed", cases.len())
}

/// Cursor-poll a run's output until it finishes; exit code reflects the final
/// status (passed → 0, anything else → 1).
async fn follow_output(ctx: &Ctx, workspace: &str, run: &str, mut cursor: u64) -> Result<()> {
    use std::io::Write;
    loop {
        let v = ctx
            .client
            .get(
                "/api/benchmark/output",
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
                return Err(coded(EXIT_API, format!("benchmark run finished: {status}")));
            }
            return Ok(());
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn case_summaries_count_passed_cases() {
        let run = json!({"cases": [
            {"name": "a", "status": "passed"},
            {"name": "b", "status": "failed"},
            {"name": "c", "status": "passed"},
        ]});
        assert_eq!(case_summary(&run), "2/3 passed");
        assert_eq!(case_summary(&json!({})), "0/0 passed");
    }
}
