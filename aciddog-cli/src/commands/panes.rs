use anyhow::Result;
use serde_json::{Map, Value, json};

use crate::cli::{LayoutCmd, PaneCmd, SplitTarget, TabCmd};
use crate::client::Ctx;
use crate::commands::{emit, file_base64, ws_id};
use crate::output::str_field;

/// Build the optional `target` split placement object.
fn split_target(t: &SplitTarget) -> Result<Option<Value>> {
    match (&t.split_pane, &t.dir) {
        (None, None) => {
            if t.position.is_some() {
                anyhow::bail!("--position requires --split-pane and --dir");
            }
            Ok(None)
        }
        (Some(pane), Some(dir)) => {
            let mut obj = Map::new();
            obj.insert("pane_id".into(), Value::String(pane.clone()));
            obj.insert("dir".into(), Value::String(dir.clone()));
            if let Some(p) = &t.position {
                obj.insert("position".into(), Value::String(p.clone()));
            }
            Ok(Some(Value::Object(obj)))
        }
        _ => anyhow::bail!("--split-pane and --dir go together"),
    }
}

pub async fn tab(ctx: &Ctx, cmd: TabCmd) -> Result<()> {
    match cmd {
        TabCmd::Create { ws, name } => {
            let id = ws_id(ctx, &ws).await?;
            let mut body = json!({"workspace_id": id});
            if let Some(n) = name {
                body.as_object_mut()
                    .unwrap()
                    .insert("name".into(), Value::String(n));
            }
            let v = ctx.client.post("/api/tab/create", body).await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                println!("{}", str_field(&v, "tab_id"));
            }
        }
        TabCmd::Close { tab_id } => {
            let v = ctx
                .client
                .post("/api/tab/close", json!({"tab_id": tab_id}))
                .await?;
            emit(ctx, &v);
        }
        TabCmd::Rename { tab_id, name } => {
            let v = ctx
                .client
                .post("/api/tab/rename", json!({"tab_id": tab_id, "name": name}))
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

pub async fn pane(ctx: &Ctx, cmd: PaneCmd) -> Result<()> {
    match cmd {
        PaneCmd::Open {
            tab_id,
            kind,
            cwd,
            url,
            agent,
            target,
        } => {
            let mut body = json!({"tab_id": tab_id, "kind": kind});
            let obj = body.as_object_mut().unwrap();
            if let Some(c) = cwd {
                obj.insert("cwd".into(), Value::String(c));
            }
            if let Some(u) = url {
                obj.insert("url".into(), Value::String(u));
            }
            if let Some(a) = agent {
                obj.insert("agent".into(), Value::String(a));
            }
            if let Some(t) = split_target(&target)? {
                obj.insert("target".into(), t);
            }
            let v = ctx.client.post("/api/pane/open", body).await?;
            emit(ctx, &v);
        }
        PaneCmd::Close { pane_id } => {
            let v = ctx
                .client
                .post("/api/pane/close", json!({"pane_id": pane_id}))
                .await?;
            emit(ctx, &v);
        }
        PaneCmd::Rename { pane_id, title } => {
            let v = ctx
                .client
                .post(
                    "/api/pane/rename",
                    json!({"pane_id": pane_id, "title": title}),
                )
                .await?;
            emit(ctx, &v);
        }
        PaneCmd::Focus { pane_id } => {
            let v = ctx
                .client
                .post("/api/pane/focus", json!({"pane_id": pane_id}))
                .await?;
            emit(ctx, &v);
        }
        PaneCmd::Move {
            pane_id,
            to_tab,
            target,
        } => {
            let mut body = json!({"pane_id": pane_id});
            let obj = body.as_object_mut().unwrap();
            if let Some(t) = to_tab {
                obj.insert("to_tab_id".into(), Value::String(t));
            }
            if let Some(t) = split_target(&target)? {
                obj.insert("target".into(), t);
            }
            let v = ctx.client.post("/api/pane/move", body).await?;
            emit(ctx, &v);
        }
        PaneCmd::SetUrl { pane_id, url } => {
            let v = ctx
                .client
                .post("/api/pane/set_url", json!({"pane_id": pane_id, "url": url}))
                .await?;
            emit(ctx, &v);
        }
        PaneCmd::Image {
            pane_id,
            file,
            filename,
        } => {
            let (basename, b64) = file_base64(&file)?;
            let v = ctx
                .client
                .post(
                    "/api/agent/image",
                    json!({
                        "pane_id": pane_id,
                        "filename": filename.unwrap_or(basename),
                        "data_base64": b64,
                    }),
                )
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

pub async fn layout(ctx: &Ctx, cmd: LayoutCmd) -> Result<()> {
    match cmd {
        LayoutCmd::Ratio {
            tab_id,
            split_id,
            ratio,
        } => {
            let v = ctx
                .client
                .post(
                    "/api/layout/ratio",
                    json!({"tab_id": tab_id, "split_id": split_id, "ratio": ratio}),
                )
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}
