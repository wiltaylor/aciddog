use anyhow::Result;
use serde_json::{Value, json};

use crate::cli::{ChatlogCmd, MemoryCmd, MemoryVaultCmd};
use crate::client::Ctx;
use crate::commands::{emit, write_base64, ws_id};
use crate::output::str_field;

pub async fn memory(ctx: &Ctx, cmd: MemoryCmd) -> Result<()> {
    match cmd {
        MemoryCmd::Vaults { ws } => {
            let mut query = Vec::new();
            if ws.workspace.is_some() {
                query.push(("workspace_id", ws_id(ctx, &ws).await?));
            }
            let v = ctx.client.get("/api/memory/vaults", &query).await?;
            emit(ctx, &v);
        }
        MemoryCmd::Vault(cmd) => {
            let (path, name, scope, ws) = match cmd {
                MemoryVaultCmd::Create { name, scope, ws } => {
                    ("/api/memory/vault/create", name, scope, ws)
                }
                MemoryVaultCmd::Rm { name, scope, ws } => {
                    ("/api/memory/vault/delete", name, scope, ws)
                }
            };
            let mut body = json!({"name": name, "scope": scope});
            if scope_needs_ws(&body) {
                let id = ws_id(ctx, &ws).await?;
                body.as_object_mut()
                    .unwrap()
                    .insert("workspace_id".into(), Value::String(id));
            }
            let v = ctx.client.post(path, body).await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}

fn scope_needs_ws(body: &Value) -> bool {
    body.get("scope").and_then(|s| s.as_str()) == Some("workspace")
}

pub async fn chatlog(ctx: &Ctx, cmd: ChatlogCmd) -> Result<()> {
    match cmd {
        ChatlogCmd::List { ws } => {
            let id = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .get("/api/chatlogs", &[("workspace_id", id)])
                .await?;
            emit(ctx, &v);
        }
        ChatlogCmd::Read {
            id,
            ws,
            after,
            limit,
        } => {
            let wsid = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .get(
                    "/api/chatlogs/read",
                    &[
                        ("workspace_id", wsid),
                        ("id", id),
                        ("after", after.to_string()),
                        ("limit", limit.to_string()),
                    ],
                )
                .await?;
            emit(ctx, &v);
        }
        ChatlogCmd::Asset { id, name, ws, out } => {
            let wsid = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .get(
                    "/api/chatlogs/asset",
                    &[("workspace_id", wsid), ("id", id), ("name", name.clone())],
                )
                .await?;
            let data = str_field(&v, "data");
            let asset_name = {
                let n = str_field(&v, "name");
                if n.is_empty() { name } else { n }
            };
            write_base64(&data, &out.unwrap_or(asset_name))?;
        }
        ChatlogCmd::Rm { id, ws } => {
            let wsid = ws_id(ctx, &ws).await?;
            let v = ctx
                .client
                .post(
                    "/api/chatlogs/delete",
                    json!({"workspace_id": wsid, "id": id}),
                )
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}
