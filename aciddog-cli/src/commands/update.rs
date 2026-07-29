//! `aciddog update` — drive aciddog's self-update from the CLI.
//!
//! The one thing that makes this different from every other command here: a
//! Phase 1 run restarts the bridge, and a Phase 2 run replaces the container.
//! The HTTP connection *will* drop mid-run, by design. So `--follow` treats a
//! connection error as an expected step of the run rather than as failure, and
//! keeps polling until the bridge comes back and reports the outcome — that
//! reconnect window is exactly the interval a naive follower would call a
//! crash.

use std::time::{Duration, Instant};

use anyhow::Result;
use serde_json::{Value, json};

use crate::cli::UpdateCmd;
use crate::client::Ctx;
use crate::commands::emit;
use crate::output::{EXIT_API, coded, print_table, str_field};

/// How long `--follow` keeps trying to reach a bridge that is restarting
/// before giving up. Generously past the bridge's own health deadline plus a
/// rollback attempt, because giving up early reports a healthy update as a
/// failure.
const RECONNECT_GRACE: Duration = Duration::from_secs(900);

pub async fn run(ctx: &Ctx, cmd: UpdateCmd) -> Result<()> {
    match cmd {
        UpdateCmd::Status => status(ctx).await,
        UpdateCmd::Run {
            kind,
            image_ref,
            follow,
        } => {
            let kind = parse_kind(&kind)?;
            let mut body = json!({ "kind": kind });
            if let Some(image_ref) = image_ref {
                body["image_ref"] = Value::String(image_ref);
            }
            start(ctx, "/api/update/run", body, follow).await
        }
        UpdateCmd::Rollback { kind, follow } => {
            let kind = parse_kind(&kind)?;
            start(ctx, "/api/update/rollback", json!({ "kind": kind }), follow).await
        }
        UpdateCmd::Stage { image_ref, follow } => {
            start(
                ctx,
                "/api/update/stage",
                json!({ "image_ref": image_ref }),
                follow,
            )
            .await
        }
        UpdateCmd::Confirm => {
            let v = ctx.client.post("/api/update/confirm", json!({})).await?;
            emit(ctx, &v);
            Ok(())
        }
        UpdateCmd::Runs => {
            let v = ctx.client.get("/api/update/runs", &[]).await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                print_runs(&v);
            }
            Ok(())
        }
        UpdateCmd::Output {
            run_id,
            cursor,
            follow,
        } => {
            if follow {
                return follow_output(ctx, &run_id, cursor).await;
            }
            let v = ctx
                .client
                .get(
                    "/api/update/output",
                    &[("run", run_id), ("cursor", cursor.to_string())],
                )
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                print!("{}", str_field(&v, "data"));
            }
            Ok(())
        }
    }
}

fn parse_kind(kind: &str) -> Result<&'static str> {
    match kind {
        "binaries" | "binary" | "bin" => Ok("binaries"),
        "image" | "container" => Ok("image"),
        other => Err(coded(
            EXIT_API,
            format!("unknown update kind {other:?} — expected `binaries` or `image`"),
        )),
    }
}

async fn start(ctx: &Ctx, path: &str, body: Value, follow: bool) -> Result<()> {
    let v = ctx.client.post_slow(path, body).await?;
    let run_id = v.get("run").map(|r| str_field(r, "id")).unwrap_or_default();
    if follow && !run_id.is_empty() {
        eprintln!("update run {run_id} started");
        return follow_output(ctx, &run_id, 0).await;
    }
    emit(ctx, &v);
    Ok(())
}

async fn status(ctx: &Ctx) -> Result<()> {
    let v = ctx.client.get("/api/update/status", &[]).await?;
    if ctx.json {
        emit(ctx, &v);
        return Ok(());
    }
    let source = &v["source"];
    println!("source checkout: {}", str_field(source, "path"));
    if source["available"].as_bool().unwrap_or(false) {
        println!(
            "  {} {} ({}){}",
            str_field(source, "commit"),
            str_field(source, "commit_subject"),
            str_field(source, "branch"),
            if source["dirty"].as_bool().unwrap_or(false) {
                " — DIRTY, a build would be refused"
            } else {
                ""
            }
        );
    } else {
        println!("  {}", str_field(source, "error"));
    }

    let binaries = &v["binaries"];
    let describe = |side: &str| match binaries[side].as_object() {
        Some(link) => format!(
            "{} ({})",
            link.get("manifest")
                .and_then(|m| m.get("commit"))
                .and_then(Value::as_str)
                .unwrap_or("no manifest"),
            link.get("path").and_then(Value::as_str).unwrap_or("?")
        ),
        None => "(none — the image's own binaries are running)".to_string(),
    };
    println!("\ninstalled binaries:");
    println!("  current:  {}", describe("current"));
    println!("  previous: {}", describe("previous"));

    let updater = &v["updater"];
    println!("\ncontainer updater:");
    if updater["installed"].as_bool().unwrap_or(false) {
        println!(
            "  running:  {}",
            str_field(&updater["running"], "reference")
        );
        println!(
            "  previous: {}",
            updater["previous_pin"].as_str().unwrap_or("(none)")
        );
        match updater["staged"].as_object() {
            Some(staged) => println!(
                "  staged:   {} (preflight {})",
                staged
                    .get("image_ref")
                    .and_then(Value::as_str)
                    .unwrap_or("?"),
                if staged
                    .get("preflight_ok")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    "passed"
                } else {
                    "FAILED"
                }
            ),
            None => println!("  staged:   (nothing)"),
        }
        if let Some(pending) = updater["pending"].as_object() {
            println!(
                "  PENDING CONFIRMATION: {} — reverts automatically at {}",
                pending.get("pin").and_then(Value::as_str).unwrap_or("?"),
                pending.get("deadline").and_then(Value::as_u64).unwrap_or(0)
            );
        }
    } else {
        println!("  not installed — {}", str_field(updater, "bootstrap"));
    }

    if v["draining"].as_bool().unwrap_or(false) {
        println!("\nticket pickup is PAUSED (an update is draining)");
    }
    println!();
    print_runs(&v);
    Ok(())
}

fn print_runs(v: &Value) {
    let empty = Vec::new();
    let runs = v.get("runs").and_then(|r| r.as_array()).unwrap_or(&empty);
    let rows: Vec<Vec<String>> = runs
        .iter()
        .map(|r| {
            vec![
                str_field(r, "id"),
                format!(
                    "{}{}",
                    str_field(r, "kind"),
                    if r["rollback"].as_bool().unwrap_or(false) {
                        " (rollback)"
                    } else {
                        ""
                    }
                ),
                str_field(r, "status"),
                str_field(r, "phase"),
                r["actor"]["id"].as_str().unwrap_or("?").to_string(),
                r["commit"]
                    .as_str()
                    .or_else(|| r["to_ref"].as_str())
                    .unwrap_or("")
                    .to_string(),
            ]
        })
        .collect();
    print_table(
        &["RUN", "KIND", "STATUS", "PHASE", "ACTOR", "TARGET"],
        &rows,
    );
}

/// Cursor-poll a run until it finishes, riding out the restart.
///
/// A dropped connection here is the update working, not failing: the bridge
/// serving this poll is the process being replaced. Only a drop that outlasts
/// [`RECONNECT_GRACE`] is treated as a real failure.
async fn follow_output(ctx: &Ctx, run: &str, mut cursor: u64) -> Result<()> {
    use std::io::Write;
    let mut unreachable_since: Option<Instant> = None;
    loop {
        let response = ctx
            .client
            .get(
                "/api/update/output",
                &[("run", run.to_string()), ("cursor", cursor.to_string())],
            )
            .await;
        let v = match response {
            Ok(v) => {
                if unreachable_since.take().is_some() {
                    eprintln!("bridge is back");
                }
                v
            }
            Err(e) => {
                let since = *unreachable_since.get_or_insert_with(|| {
                    eprintln!("\nbridge unreachable — it is restarting; waiting for it to return");
                    Instant::now()
                });
                if since.elapsed() > RECONNECT_GRACE {
                    return Err(coded(
                        EXIT_API,
                        format!(
                            "the bridge did not come back within {}s: {e} — check \
                             `docker logs` and the update dir's helper log",
                            RECONNECT_GRACE.as_secs()
                        ),
                    ));
                }
                tokio::time::sleep(Duration::from_secs(3)).await;
                continue;
            }
        };
        let data = str_field(&v, "data");
        if !data.is_empty() {
            print!("{data}");
            std::io::stdout().flush().ok();
        }
        if let Some(c) = v.get("cursor").and_then(Value::as_u64) {
            cursor = c;
        }
        if v.get("done").and_then(Value::as_bool).unwrap_or(false) {
            let status = str_field(&v, "status");
            eprintln!("\nupdate run {run}: {status}");
            if status != "succeeded" {
                return Err(coded(EXIT_API, format!("update run finished: {status}")));
            }
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_aliases_map_to_the_wire_values() {
        assert_eq!(parse_kind("binaries").unwrap(), "binaries");
        assert_eq!(parse_kind("bin").unwrap(), "binaries");
        assert_eq!(parse_kind("image").unwrap(), "image");
        assert_eq!(parse_kind("container").unwrap(), "image");
        assert!(parse_kind("everything").is_err());
    }
}
