use anyhow::Result;
use serde_json::{Map, Value, json};

use crate::cli::{DesktopCmd, WorkspaceCmd, WsPackageCmd};
use crate::client::Ctx;
use crate::commands::{emit, resolve_ws, ws_id};
use crate::output::{print_table, str_field};

pub async fn run(ctx: &Ctx, cmd: WorkspaceCmd) -> Result<()> {
    match cmd {
        WorkspaceCmd::List => {
            let snapshot = ctx.client.get("/api/state", &[]).await?;
            let empty = Vec::new();
            let workspaces = snapshot
                .get("workspaces")
                .and_then(|v| v.as_array())
                .unwrap_or(&empty);
            if ctx.json {
                emit(ctx, &Value::Array(workspaces.clone()));
            } else {
                let rows: Vec<Vec<String>> = workspaces
                    .iter()
                    .map(|w| {
                        vec![
                            str_field(w, "id"),
                            str_field(w, "name"),
                            str_field(w, "root"),
                        ]
                    })
                    .collect();
                print_table(&["ID", "NAME", "ROOT"], &rows);
            }
        }
        WorkspaceCmd::Create { name } => {
            let mut body = Map::new();
            if let Some(n) = name {
                body.insert("name".into(), Value::String(n));
            }
            let v = ctx
                .client
                .post("/api/workspace/create", Value::Object(body))
                .await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                println!("{}", str_field(&v, "workspace_id"));
            }
        }
        WorkspaceCmd::Close { workspace, yes } => {
            if !yes {
                anyhow::bail!("closing a workspace tears down its panes — pass --yes to confirm");
            }
            let id = resolve_ws(ctx, &Some(workspace)).await?;
            let v = ctx
                .client
                .post(
                    "/api/workspace/close",
                    json!({"workspace_id": id, "confirm": true}),
                )
                .await?;
            emit(ctx, &v);
        }
        WorkspaceCmd::Rename { workspace, name } => {
            let id = resolve_ws(ctx, &Some(workspace)).await?;
            let v = ctx
                .client
                .post(
                    "/api/workspace/rename",
                    json!({"workspace_id": id, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
        WorkspaceCmd::Package(cmd) => package(ctx, cmd).await?,
    }
    Ok(())
}

async fn package(ctx: &Ctx, cmd: WsPackageCmd) -> Result<()> {
    match cmd {
        WsPackageCmd::Add {
            name,
            ws,
            repo,
            version,
            into,
            worktrees,
            no_git_exclude,
        } => {
            let id = ws_id(ctx, &ws).await?;
            let mut body = json!({"workspace_id": id, "name": name});
            let obj = body.as_object_mut().unwrap();
            if let Some(r) = repo {
                obj.insert("repo".into(), Value::String(r));
            }
            if let Some(v) = version {
                obj.insert("version".into(), Value::String(v));
            }
            if let Some(i) = into {
                obj.insert("into".into(), Value::String(i));
            }
            if worktrees {
                obj.insert("worktrees".into(), Value::Bool(true));
            }
            if no_git_exclude {
                obj.insert("git_exclude".into(), Value::Bool(false));
            }
            let v = ctx
                .client
                .post_slow("/api/workspace/package/add", body)
                .await?;
            emit(ctx, &v);
        }
        WsPackageCmd::Rm { name, ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post_slow(
                    "/api/workspace/package/remove",
                    json!({"workspace_id": id, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
        WsPackageCmd::Sync { ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post_slow("/api/workspace/packages/sync", json!({"workspace_id": id}))
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

pub async fn desktop(ctx: &Ctx, cmd: DesktopCmd) -> Result<()> {
    match cmd {
        DesktopCmd::Ensure { ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post("/api/desktop/ensure", json!({"workspace_id": id}))
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}
