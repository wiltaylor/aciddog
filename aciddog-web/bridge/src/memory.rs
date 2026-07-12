use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::config::Config;
use crate::workspace_store::{AgentDef, VaultDef};

async fn admin_call(cfg: &Config, method: &str, params: Value) -> Result<Value> {
    let auth = tokio::fs::read_to_string(&cfg.memory_admin_token)
        .await
        .with_context(|| format!("read {}", cfg.memory_admin_token.display()))?;
    let stream = UnixStream::connect(&cfg.memory_sock)
        .await
        .with_context(|| format!("connect memory daemon at {}", cfg.memory_sock.display()))?;
    let (read, mut write) = stream.into_split();
    write
        .write_all(
            format!(
                "{}\n",
                json!({"jsonrpc":"2.0","id":1,"method":method,"params":params,"auth":auth.trim()})
            )
            .as_bytes(),
        )
        .await?;
    let mut line = String::new();
    BufReader::new(read).read_line(&mut line).await?;
    let value: Value = serde_json::from_str(&line)?;
    if let Some(error) = value.get("error") {
        anyhow::bail!(
            "{}",
            error["message"].as_str().unwrap_or("memory daemon error")
        );
    }
    Ok(value["result"].clone())
}

pub async fn list(cfg: &Config) -> Result<Vec<Value>> {
    Ok(serde_json::from_value(
        admin_call(cfg, "vault.list", json!({})).await?,
    )?)
}

pub async fn create_workspace(
    cfg: &Config,
    workspace: &str,
    root: &Path,
    name: &str,
) -> Result<Value> {
    admin_call(cfg, "vault.create", json!({"name":name,"scope":"workspace","workspace":workspace,"path":root.join(".aciddog/vaults").join(format!("{name}.sqlite3"))})).await
}

pub async fn remove_workspace(cfg: &Config, workspace: &str, name: &str) -> Result<Value> {
    admin_call(
        cfg,
        "vault.remove",
        json!({"vault":format!("workspace/{name}"),"workspace":workspace}),
    )
    .await
}

pub async fn create_global(cfg: &Config, name: &str) -> Result<Value> {
    admin_call(cfg, "vault.create", json!({"name":name,"scope":"global"})).await
}

pub async fn remove_global(cfg: &Config, name: &str) -> Result<Value> {
    admin_call(
        cfg,
        "vault.remove",
        json!({"vault":format!("global/{name}")}),
    )
    .await
}

pub async fn issue(cfg: &Config, workspace: &str, def: &AgentDef) -> Result<Option<String>> {
    if def.vaults.is_empty() {
        return Ok(None);
    }
    let grants = def
        .vaults
        .iter()
        .map(|grant| json!({"vault":grant.vault,"access":grant.access}))
        .collect::<Vec<_>>();
    let value = admin_call(
        cfg,
        "session.issue",
        json!({"agent":def.name,"workspace":workspace,"grants":grants,"ttl_secs":86400}),
    )
    .await?;
    Ok(value["token"].as_str().map(str::to_owned))
}

pub async fn revoke_agent(cfg: &Config, workspace: &str, agent: &str) -> Result<()> {
    admin_call(
        cfg,
        "session.revoke_agent",
        json!({"workspace":workspace,"agent":agent}),
    )
    .await?;
    Ok(())
}

pub async fn reconcile_workspace(
    cfg: &Config,
    workspace: &str,
    root: &Path,
    defs: &[VaultDef],
) -> Result<()> {
    let existing = list(cfg).await?;
    for def in defs {
        let found = existing.iter().any(|vault| {
            vault["scope"] == "workspace"
                && vault["workspace"] == workspace
                && vault["name"] == def.name
        });
        if !found {
            create_workspace(cfg, workspace, root, &def.name).await?;
        }
    }
    Ok(())
}
