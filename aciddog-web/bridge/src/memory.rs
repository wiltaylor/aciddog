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

/* --- vault contents ------------------------------------------------------
 *
 * The daemon splits its RPCs into admin methods (`vault.*`, `session.*`) and
 * agent methods (`memory.*`, `link.*`, `search`). The bridge holds only the
 * admin token, which used to be refused on the second half; the daemon now
 * accepts it there too, resolving the vault by selector + `workspace` the way
 * `vault.remove` does. So these are plain `admin_call`s — no capability is
 * minted, and nothing lands in the registry that `revoke_agent` walks.
 *
 * `workspace` narrows a `workspace/<name>` selector to one workspace; two
 * workspaces may hold same-named vaults, and the daemon refuses to guess.
 */

fn scoped(vault: &str, workspace: Option<&str>, extra: Value) -> Value {
    let mut params = json!({ "vault": vault });
    if let Some(workspace) = workspace {
        params["workspace"] = json!(workspace);
    }
    if let Value::Object(fields) = extra {
        for (key, value) in fields {
            params[key] = value;
        }
    }
    params
}

/// Every node and link in one vault — isolated nodes and disjoint components
/// included, which is what a graph view has to draw.
pub async fn graph(cfg: &Config, vault: &str, workspace: Option<&str>) -> Result<Value> {
    admin_call(cfg, "memory.graph", scoped(vault, workspace, json!({}))).await
}

pub async fn node_get(
    cfg: &Config,
    vault: &str,
    workspace: Option<&str>,
    name: &str,
) -> Result<Value> {
    admin_call(
        cfg,
        "memory.get",
        scoped(vault, workspace, json!({ "name": name })),
    )
    .await
}

pub async fn node_add(
    cfg: &Config,
    vault: &str,
    workspace: Option<&str>,
    name: &str,
    content: &str,
) -> Result<Value> {
    admin_call(
        cfg,
        "memory.add",
        scoped(vault, workspace, json!({"name": name, "content": content})),
    )
    .await
}

pub async fn node_edit(
    cfg: &Config,
    vault: &str,
    workspace: Option<&str>,
    name: &str,
    new_name: Option<&str>,
    content: &str,
) -> Result<Value> {
    let mut extra = json!({"name": name, "content": content});
    if let Some(new_name) = new_name {
        extra["new_name"] = json!(new_name);
    }
    admin_call(cfg, "memory.edit", scoped(vault, workspace, extra)).await
}

pub async fn node_remove(
    cfg: &Config,
    vault: &str,
    workspace: Option<&str>,
    name: &str,
) -> Result<Value> {
    admin_call(
        cfg,
        "memory.remove",
        scoped(vault, workspace, json!({ "name": name })),
    )
    .await
}

pub async fn link_add(
    cfg: &Config,
    vault: &str,
    workspace: Option<&str>,
    source: &str,
    relation: &str,
    target: &str,
) -> Result<Value> {
    admin_call(
        cfg,
        "link.add",
        scoped(
            vault,
            workspace,
            json!({"source": source, "relation": relation, "target": target}),
        ),
    )
    .await
}

pub async fn link_remove(
    cfg: &Config,
    vault: &str,
    workspace: Option<&str>,
    source: &str,
    relation: &str,
    target: &str,
) -> Result<Value> {
    admin_call(
        cfg,
        "link.remove",
        scoped(
            vault,
            workspace,
            json!({"source": source, "relation": relation, "target": target}),
        ),
    )
    .await
}

/// The daemon's hybrid search (FTS5 + local vectors) over one vault.
pub async fn search(
    cfg: &Config,
    vault: &str,
    workspace: Option<&str>,
    query: &str,
    limit: usize,
) -> Result<Value> {
    admin_call(
        cfg,
        "search",
        scoped(vault, workspace, json!({"query": query, "limit": limit})),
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

/// Drop every capability held by one definition in one workspace, returning
/// how many were dropped so the caller can say what a live instance just lost.
pub async fn revoke_agent(cfg: &Config, workspace: &str, agent: &str) -> Result<u64> {
    let result = admin_call(
        cfg,
        "session.revoke_agent",
        json!({"workspace":workspace,"agent":agent}),
    )
    .await?;
    Ok(result["revoked"].as_u64().unwrap_or_default())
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
