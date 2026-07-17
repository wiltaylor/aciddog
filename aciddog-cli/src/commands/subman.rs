use anyhow::{Context, Result};
use serde_json::json;

use crate::cli::SubmanCmd;
use crate::client::Ctx;
use crate::commands::emit;
use crate::output::{print_table, str_field};

pub async fn run(ctx: &Ctx, cmd: SubmanCmd) -> Result<()> {
    match cmd {
        SubmanCmd::Accounts => {
            let v = ctx.client.get("/api/subman/accounts", &[]).await?;
            if ctx.json {
                emit(ctx, &v);
            } else {
                let empty = Vec::new();
                let accounts = v
                    .get("accounts")
                    .and_then(|a| a.as_array())
                    .unwrap_or(&empty);
                let rows: Vec<Vec<String>> = accounts
                    .iter()
                    .map(|a| {
                        vec![
                            str_field(a, "provider"),
                            str_field(a, "name"),
                            str_field(a, "active"),
                        ]
                    })
                    .collect();
                print_table(&["PROVIDER", "NAME", "ACTIVE"], &rows);
            }
        }
        SubmanCmd::Usage { provider } => {
            let mut query = vec![("all", "true".to_string())];
            if let Some(p) = provider {
                query.push(("provider", p));
            }
            let v = ctx.client.get("/api/subman/usage", &query).await?;
            emit(ctx, &v);
        }
        SubmanCmd::Switch { provider, name } => {
            let v = ctx
                .client
                .post_slow(
                    "/api/subman/switch",
                    json!({"provider": provider, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
        SubmanCmd::Import { provider, name } => {
            let v = ctx
                .client
                .post_slow(
                    "/api/subman/import",
                    json!({"provider": provider, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
        SubmanCmd::Rm { provider, name } => {
            let v = ctx
                .client
                .post_slow(
                    "/api/subman/remove",
                    json!({"provider": provider, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
        SubmanCmd::SetModels {
            provider,
            name,
            models,
        } => {
            let v = ctx
                .client
                .post_slow(
                    "/api/subman/models",
                    json!({"provider": provider, "name": name, "models": models}),
                )
                .await?;
            emit(ctx, &v);
        }
        SubmanCmd::SetHarnesses {
            provider,
            name,
            harnesses,
        } => {
            let v = ctx
                .client
                .post_slow(
                    "/api/subman/harnesses",
                    json!({"provider": provider, "name": name, "harnesses": harnesses}),
                )
                .await?;
            emit(ctx, &v);
        }
        SubmanCmd::DiscoverModels { provider, name } => {
            let v = ctx
                .client
                .post_slow(
                    "/api/subman/discover_models",
                    json!({"provider": provider, "name": name}),
                )
                .await?;
            emit(ctx, &v);
        }
        SubmanCmd::LoginKey {
            name,
            key_file,
            key_stdin,
        } => {
            // The key travels body-only — never argv.
            let key = match (key_file, key_stdin) {
                (Some(f), false) => {
                    std::fs::read_to_string(&f).with_context(|| format!("failed to read {f}"))?
                }
                (None, true) => {
                    let mut buf = String::new();
                    use std::io::Read;
                    std::io::stdin().read_to_string(&mut buf)?;
                    buf
                }
                _ => anyhow::bail!("pass exactly one of --key-file or --key-stdin"),
            };
            let key = key.trim().to_string();
            let v = ctx
                .client
                .post_slow(
                    "/api/subman/login_key",
                    json!({"name": name, "api_key": key}),
                )
                .await?;
            emit(ctx, &v);
        }
    }
    Ok(())
}
