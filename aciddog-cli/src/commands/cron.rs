use anyhow::Result;
use serde_json::{Value, json};

use crate::cli::CronCmd;
use crate::client::Ctx;
use crate::commands::{emit, ws_id};
use crate::output::{EXIT_API, coded, print_table, str_field};

pub async fn run(ctx: &Ctx, cmd: CronCmd) -> Result<()> {
    match cmd {
        CronCmd::List { ws } => {
            let id = ws_id(ctx, &ws).await?;
            let snapshot = ctx.client.get("/api/state", &[]).await?;
            let workspace = snapshot
                .get("workspaces")
                .and_then(|w| w.as_array())
                .and_then(|ws| {
                    ws.iter()
                        .find(|w| w.get("id").and_then(|i| i.as_str()) == Some(id.as_str()))
                })
                .cloned()
                .unwrap_or(json!({}));
            let empty = Vec::new();
            let crons = workspace
                .get("crons")
                .and_then(|c| c.as_array())
                .cloned()
                .unwrap_or_default();
            let runs = workspace
                .get("cron_runs")
                .and_then(|r| r.as_array())
                .unwrap_or(&empty);
            if ctx.json {
                emit(ctx, &json!({"crons": crons, "cron_runs": runs}));
            } else {
                let rows: Vec<Vec<String>> = crons
                    .iter()
                    .map(|c| {
                        let name = str_field(c, "name");
                        let run = runs
                            .iter()
                            .find(|r| r.get("name").and_then(|n| n.as_str()) == Some(&name));
                        vec![
                            name,
                            trigger_summary(c),
                            action_summary(c),
                            if c.get("enabled").and_then(|e| e.as_bool()).unwrap_or(true) {
                                "yes".into()
                            } else {
                                "no".into()
                            },
                            run.map(|r| str_field(r, "at")).unwrap_or_default(),
                            run.map(|r| str_field(r, "status")).unwrap_or_default(),
                        ]
                    })
                    .collect();
                print_table(
                    &["NAME", "TRIGGER", "ACTION", "ENABLED", "LAST RUN", "STATUS"],
                    &rows,
                );
            }
        }
        CronCmd::Run { name, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post("/api/cron/run", json!({"workspace_id": id, "name": name}))
                .await?;
            emit(ctx, &v);
            let status = v.get("status").cloned().unwrap_or(Value::Null);
            if str_field(&status, "status") != "ok" {
                let detail = str_field(&status, "message");
                return Err(coded(EXIT_API, format!("cron job failed: {detail}")));
            }
        }
    }
    Ok(())
}

fn trigger_summary(cron: &Value) -> String {
    match cron.get("schedule").and_then(|s| s.as_str()) {
        Some(schedule) => schedule.to_string(),
        None => format!("every {}", str_field(cron, "every")),
    }
}

fn action_summary(cron: &Value) -> String {
    if let Some(script) = cron.get("script").and_then(|s| s.as_str()) {
        return format!("script {script}");
    }
    if let Some(mail) = cron.get("mail").filter(|m| m.is_object()) {
        return format!("mail -> {}", str_field(mail, "to"));
    }
    if let Some(ticket) = cron.get("ticket").filter(|t| t.is_object()) {
        return format!("ticket {:?}", str_field(ticket, "title"));
    }
    "-".into()
}
