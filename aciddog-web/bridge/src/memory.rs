//! The bridge's client for the `aciddog-memory` daemon's admin socket.
//!
//! The exchange itself is the shared one (`jsonrpc`, #29). What used to live
//! here was a hand-rolled copy with no connect budget, no call budget and no
//! id matching, and it carried two latent bugs the shared client does not
//! have: it read **exactly one line**, so a notification arriving ahead of the
//! response would have been parsed *as* the response; and it treated a
//! *present* `"error": null` — a successful response on the wire — as a
//! refusal, which would have failed every call from a daemon that answers in
//! that shape.
//!
//! **Failures are typed as far as the seam below, not yet above it.** The
//! vault routes take `anyhow::Error` (`routes::vaults::daemon_error` sorts the
//! daemon's *messages* into 404/409/400 by substring), so [`admin_call`] keeps
//! that face and the `RpcError` rides inside it, recoverable by `downcast_ref`
//! and readable in the message. Putting `ApiError::from_rpc` on the memory
//! routes — which is what makes "the memory daemon is not installed" a 503
//! instead of a 500 — means changing those handlers' own signatures and is the
//! one step of #29 left over.

use std::path::Path;

use anyhow::Result;
use serde_json::{json, Value};

use crate::config::Config;
use crate::jsonrpc::{Rpc, RpcError};
use crate::workspace_store::{AgentDef, VaultDef};

/// One authenticated call to the memory daemon, typed.
///
/// The credential is read per call rather than cached: the daemon rewrites it
/// when it restarts, and a bridge holding a stale token would answer every
/// vault route with a refusal that looks like a permissions bug.
async fn memory_rpc(cfg: &Config, method: &str, params: Value) -> Result<Value, RpcError> {
    let token = admin_token(cfg).await?;
    // `with_auth` puts the token at the top level, beside `params` — the shape
    // this daemon already read before #29, so nothing changed on the wire here.
    Rpc::at(&cfg.memory_sock)
        .with_auth(token.trim())
        .call(method, params)
        .await
}

/// The admin credential, from the file the daemon writes at startup.
///
/// A filesystem read *before* the exchange, so it has to be folded into the
/// same four modes. Missing is [`RpcError::Unavailable`]: the daemon writes
/// this file every time it starts, so no file means it never did — the same
/// fact as a socket nobody is listening on, and the same 503. Anything else
/// (unreadable, wrong owner) is a real fault worth naming, so it keeps its
/// path and its cause in [`RpcError::Protocol`] rather than being flattened
/// into a "not running" that would send the reader to `supervisorctl`.
async fn admin_token(cfg: &Config) -> Result<String, RpcError> {
    match tokio::fs::read_to_string(&cfg.memory_admin_token).await {
        Ok(token) => Ok(token),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Err(RpcError::Unavailable),
        Err(error) => Err(RpcError::Protocol(format!(
            "read {}: {error}",
            cfg.memory_admin_token.display()
        ))),
    }
}

/// The `anyhow` face of [`memory_rpc`], for the vault wrappers below — see the
/// module header for why the boundary is here and not at the routes.
async fn admin_call(cfg: &Config, method: &str, params: Value) -> Result<Value> {
    Ok(memory_rpc(cfg, method, params).await?)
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

/// This module's first tests (#29). Everything below drives a real unix
/// socket through the real client — the point is the *exchange*, which is the
/// half that had no coverage at all and the half that carried the two latent
/// bugs the migration fixed.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::testing::{Daemon, Siblings};
    use crate::jsonrpc::testing::{serve, serve_echo};

    /// A config whose memory daemon lives in a throwaway directory, with the
    /// admin token already written — the state a running daemon leaves.
    ///
    /// Expressed through the shared fake-sibling adapter since #35: which file
    /// the credential goes in is the *daemon's* fact, not this suite's, and a
    /// second copy of it here would keep passing after the config field moved.
    fn fixture(dir: &tempfile::TempDir) -> Config {
        let cfg = Config::for_tests(dir.path(), None);
        Siblings::new(&cfg).credential(&cfg, Daemon::Memory);
        cfg
    }

    /// The same, plus a daemon that echoes the request back as its result —
    /// how a *thin wrapper* is tested at all: its whole content is the method
    /// name and the parameter names, and both are invisible to the caller.
    fn echoing(dir: &tempfile::TempDir) -> Config {
        let cfg = Config::for_tests(dir.path(), None);
        Siblings::new(&cfg).daemon_echo(&cfg, Daemon::Memory);
        cfg
    }

    /// The credential and the framing in one assertion, because the daemon
    /// refuses the call if either is wrong and a test that only checked the
    /// result would not notice. `auth` is a *top-level sibling* of `params`
    /// (not a member of it) and the trailing newline of the token file is
    /// stripped — the daemon writes it with `writeln!`, and a token with a
    /// `\n` on the end matches nothing.
    #[tokio::test]
    async fn a_call_presents_the_admin_token_beside_its_params() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);
        serve_echo(&cfg.memory_sock);
        let seen = admin_call(&cfg, "vault.list", json!({"scope": "global"}))
            .await
            .unwrap();
        assert_eq!(seen["auth"], "adm1n-t0ken");
        assert_eq!(seen["method"], "vault.list");
        assert_eq!(seen["params"], json!({"scope": "global"}));
        assert_eq!(seen["jsonrpc"], "2.0");
    }

    /// The vault wrappers are thin, and thin is only safe if the parameter
    /// names are right: the daemon resolves a `workspace/<name>` selector by
    /// `vault` + `workspace`, and getting either wrong is an "ambiguous
    /// selector" refusal at runtime rather than a compile error.
    #[tokio::test]
    async fn a_wrapper_sends_the_parameters_the_daemon_resolves_on() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);
        serve_echo(&cfg.memory_sock);
        let seen = search(&cfg, "workspace/notes", Some("ws-1"), "kanban", 5)
            .await
            .unwrap();
        assert_eq!(seen["method"], "search");
        assert_eq!(
            seen["params"],
            json!({"vault": "workspace/notes", "workspace": "ws-1",
                   "query": "kanban", "limit": 5})
        );
    }

    /// **Latent bug 1, fixed by the migration.** The old client read exactly
    /// one line and parsed it as the response. Anything the daemon put on the
    /// wire first — a notification, a stray log line, another caller's reply —
    /// therefore *became* the answer: `value["result"]` on a notification is
    /// `null`, so the route would have reported an empty vault rather than an
    /// error, which is the worst of both. The shared client waits for the line
    /// carrying its own id.
    #[tokio::test]
    async fn a_notification_ahead_of_the_response_is_not_mistaken_for_it() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);
        serve(&cfg.memory_sock, |request| {
            vec![
                json!({"jsonrpc": "2.0", "method": "vault.changed", "params": {}}).to_string(),
                "memory: reindexing".to_string(),
                json!({"jsonrpc": "2.0", "id": request["id"],
                       "result": [{"name": "notes"}]})
                .to_string(),
            ]
        });
        let vaults = list(&cfg).await.unwrap();
        assert_eq!(vaults, vec![json!({"name": "notes"})]);
    }

    /// **Latent bug 2, fixed by the migration.** The old client asked
    /// `value.get("error")`, which is `Some(Null)` for a response that carries
    /// `"error": null` — a *success* on the wire. Every such call failed, with
    /// the message "memory daemon error" (the `unwrap_or` for an absent
    /// message), naming nothing and pointing at nothing.
    #[tokio::test]
    async fn a_null_error_beside_a_result_is_a_success() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);
        serve(&cfg.memory_sock, |request| {
            vec![json!({"jsonrpc": "2.0", "id": request["id"],
                        "error": null, "result": {"revoked": 3}})
            .to_string()]
        });
        assert_eq!(revoke_agent(&cfg, "ws-1", "writer").await.unwrap(), 3);
    }

    /// A real refusal still is one, and it keeps the daemon's own code and
    /// words — that is what lets `routes::vaults::daemon_error` sort "vault
    /// not found" into a 404 instead of a 500, and what a future
    /// `ApiError::from_rpc` on those routes would turn into a 400.
    #[tokio::test]
    async fn a_refusal_keeps_the_daemons_code_and_message() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);
        serve(&cfg.memory_sock, |request| {
            vec![json!({"jsonrpc": "2.0", "id": request["id"],
                        "error": {"code": -32000, "message": "vault not found"}})
            .to_string()]
        });
        match memory_rpc(&cfg, "memory.graph", json!({})).await {
            Err(RpcError::Rpc { code, message }) => {
                assert_eq!(code, -32000);
                assert_eq!(message, "vault not found");
            }
            other => panic!("expected a refusal, got {other:?}"),
        }
        // …and it survives the `anyhow` face intact, so the route layer can
        // still recover the type when it is ready to (see the module header).
        let boxed = admin_call(&cfg, "memory.graph", json!({}))
            .await
            .unwrap_err();
        assert!(matches!(
            boxed.downcast_ref::<RpcError>(),
            Some(RpcError::Rpc { code: -32000, .. })
        ));
        assert!(format!("{boxed:#}").contains("vault not found"));
    }

    /// The distinction the old client could not draw: a memory daemon that is
    /// not installed is not a bridge fault. Both halves of "not there" report
    /// it — no socket, and no admin token (the daemon writes that file every
    /// time it starts, so its absence means it never did).
    #[tokio::test]
    async fn a_daemon_that_is_not_running_is_unavailable_either_way() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);
        // Token present, nothing listening.
        match memory_rpc(&cfg, "vault.list", json!({})).await {
            Err(RpcError::Unavailable) => {}
            other => panic!("expected unavailable for a dead socket, got {other:?}"),
        }
        // Socket live, token never written.
        serve_echo(&cfg.memory_sock);
        std::fs::remove_file(&cfg.memory_admin_token).unwrap();
        match memory_rpc(&cfg, "vault.list", json!({})).await {
            Err(RpcError::Unavailable) => {}
            other => panic!("expected unavailable for a missing token, got {other:?}"),
        }
    }

    /* ------------------------- the wrappers (#35) ------------------------ *
     *
     * The exchange got its tests in #29; the ~15 wrappers over it did not,
     * and they are where the daemon's *vocabulary* lives. Every one of them
     * is a method name and a set of parameter names, both chosen to match a
     * daemon this crate does not compile against — so nothing but an
     * assertion on the wire can catch a rename, and the symptom of getting
     * one wrong is an "ambiguous selector" refusal at runtime.
     */

    type Requests = std::sync::Arc<std::sync::Mutex<Vec<Value>>>;

    /// A definition carrying only what these tests read. Built through serde
    /// rather than a struct literal: `AgentDef` is a wide record of workspace
    /// settings, and spelling out fifteen defaults here would make this suite
    /// a place that has to be edited when an unrelated one is added.
    fn def(vaults: Value) -> AgentDef {
        serde_json::from_value(json!({
            "name": "writer", "harness": "claude", "vaults": vaults,
        }))
        .unwrap()
    }

    /// A daemon that records every request and answers by method. Echo cannot
    /// serve the wrappers whose *result* is read (`issue`, `revoke_agent`,
    /// `reconcile_workspace`), and those are precisely the ones with logic
    /// above the call.
    fn recording<F>(dir: &tempfile::TempDir, result: F) -> (Config, Requests)
    where
        F: Fn(&str) -> Value + Send + Sync + 'static,
    {
        let cfg = Config::for_tests(dir.path(), None);
        let seen: Requests = Default::default();
        let recorder = seen.clone();
        Siblings::new(&cfg).daemon(&cfg, Daemon::Memory, move |request| {
            let method = request["method"].as_str().unwrap_or_default().to_string();
            recorder.lock().unwrap().push(request.clone());
            vec![json!({"jsonrpc": "2.0", "id": request["id"],
                        "result": result(&method)})
            .to_string()]
        });
        (cfg, seen)
    }

    /// The vault file's path is the bridge's decision, not the daemon's: it
    /// lands *inside the workspace* (`<root>/.aciddog/vaults/<name>.sqlite3`)
    /// so closing a workspace takes its memories with it. Nothing else in the
    /// crate names that layout, so nothing else could notice it moving.
    #[tokio::test]
    async fn a_workspace_vault_is_created_inside_the_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = echoing(&dir);
        let root = dir.path().join("workspaces/alpha");
        let seen = create_workspace(&cfg, "ws-1", &root, "notes")
            .await
            .unwrap();
        assert_eq!(seen["method"], "vault.create");
        assert_eq!(
            seen["params"],
            json!({
                "name": "notes",
                "scope": "workspace",
                "workspace": "ws-1",
                "path": root.join(".aciddog/vaults/notes.sqlite3"),
            })
        );
    }

    /// The two scopes address a vault differently, and the difference is not
    /// symmetric: a workspace selector needs its `workspace` to disambiguate
    /// same-named vaults in two workspaces, a global one must **not** carry
    /// it — sending one would narrow a global vault to a workspace that does
    /// not own it.
    #[tokio::test]
    async fn a_vault_selector_carries_its_scope_and_only_then_its_workspace() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = echoing(&dir);

        let seen = remove_workspace(&cfg, "ws-1", "notes").await.unwrap();
        assert_eq!(seen["method"], "vault.remove");
        assert_eq!(
            seen["params"],
            json!({"vault": "workspace/notes", "workspace": "ws-1"})
        );

        let seen = remove_global(&cfg, "notes").await.unwrap();
        assert_eq!(seen["params"], json!({"vault": "global/notes"}));
        assert!(
            seen["params"].get("workspace").is_none(),
            "a global vault was narrowed to a workspace: {seen}"
        );

        let seen = create_global(&cfg, "notes").await.unwrap();
        assert_eq!(seen["method"], "vault.create");
        assert_eq!(seen["params"], json!({"name": "notes", "scope": "global"}));
    }

    /// `scoped` merges three sources into one params object, and the optional
    /// members are optional in *both* directions — an absent `workspace` and
    /// an absent `new_name` are different requests from ones carrying null,
    /// which is what a struct with `Option` fields would have sent.
    #[tokio::test]
    async fn optional_parameters_are_absent_rather_than_null() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = echoing(&dir);

        let seen = node_edit(&cfg, "global/notes", None, "old", None, "body")
            .await
            .unwrap();
        assert_eq!(seen["method"], "memory.edit");
        assert_eq!(
            seen["params"],
            json!({"vault": "global/notes", "name": "old", "content": "body"})
        );

        let seen = node_edit(
            &cfg,
            "workspace/notes",
            Some("ws-1"),
            "old",
            Some("new"),
            "body",
        )
        .await
        .unwrap();
        assert_eq!(
            seen["params"],
            json!({"vault": "workspace/notes", "workspace": "ws-1",
                   "name": "old", "new_name": "new", "content": "body"})
        );
    }

    /// A definition with no vault grants must not *reach* the daemon: the
    /// spawn path calls this for every agent, and a memory daemon that is not
    /// installed would otherwise fail every spawn in the installation. The
    /// fake proves it by not being there at all — a call would be an error,
    /// not a `None`.
    #[tokio::test]
    async fn a_definition_with_no_vaults_never_dials_the_daemon() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = Config::for_tests(dir.path(), None);
        assert_eq!(issue(&cfg, "ws-1", &def(json!([]))).await.unwrap(), None);
    }

    /// The capability the harness is handed. Grants are re-shaped rather than
    /// passed through — the daemon reads `vault`/`access`, the workspace.wcl
    /// block is a `VaultGrant` — and the TTL is the bridge's choice.
    #[tokio::test]
    async fn issuing_a_capability_sends_the_grants_and_returns_the_token() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, seen) = recording(&dir, |_| json!({"token": "mem-t0ken"}));
        let def = def(json!([{"vault": "workspace/notes", "access": "write"}]));

        assert_eq!(
            issue(&cfg, "ws-1", &def).await.unwrap(),
            Some("mem-t0ken".to_string())
        );
        let request = seen.lock().unwrap()[0].clone();
        assert_eq!(request["method"], "session.issue");
        assert_eq!(
            request["params"],
            json!({"agent": "writer", "workspace": "ws-1", "ttl_secs": 86400,
                   "grants": [{"vault": "workspace/notes", "access": "write"}]})
        );
    }

    /// A daemon that answers `session.revoke_agent` without a count is not a
    /// failure — there was nothing to revoke. The caller renders the number
    /// into a log line saying what a live instance just lost, so a missing
    /// field must read as zero rather than panic or error.
    #[tokio::test]
    async fn a_revocation_without_a_count_reads_as_none_revoked() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, _seen) = recording(&dir, |_| json!({}));
        assert_eq!(revoke_agent(&cfg, "ws-1", "writer").await.unwrap(), 0);
    }

    /// Reconciliation is the one wrapper with a decision in it: it creates
    /// what the workspace declares and the daemon does not already hold,
    /// matching on all three of scope, workspace and name. Matching on the
    /// name alone would skip a vault another workspace happens to have called
    /// the same thing — and the workspace would silently come up without it.
    #[tokio::test]
    async fn reconciliation_creates_only_the_vaults_the_daemon_lacks() {
        let dir = tempfile::tempdir().unwrap();
        let (cfg, seen) = recording(&dir, |method| match method {
            "vault.list" => json!([
                {"scope": "workspace", "workspace": "ws-1", "name": "notes"},
                // Same name, another workspace: not ours.
                {"scope": "workspace", "workspace": "ws-2", "name": "designs"},
                // Same name, global scope: also not ours.
                {"scope": "global", "name": "research"},
            ]),
            _ => json!({}),
        });
        let root = dir.path().join("workspaces/alpha");
        let defs = ["notes", "designs", "research"].map(|name| VaultDef {
            name: name.to_string(),
        });

        reconcile_workspace(&cfg, "ws-1", &root, &defs)
            .await
            .unwrap();

        let requests = seen.lock().unwrap().clone();
        let created: Vec<&str> = requests
            .iter()
            .filter(|r| r["method"] == "vault.create")
            .map(|r| r["params"]["name"].as_str().unwrap())
            .collect();
        assert_eq!(created, vec!["designs", "research"]);
        assert_eq!(requests[0]["method"], "vault.list");
    }

    /* The budgets are deliberately not re-tested here. A silent daemon is a
     * 504 rather than a hung request now, but proving it costs the real ten
     * seconds on every commit — tokio's virtual clock needs the `test-util`
     * feature this crate does not carry — and the guarantee is not this
     * module's to make. The tests above pin that memory speaks through the
     * shared client (id matching and notification skipping are observable
     * *only* if it does), and `jsonrpc`'s own tests pin what that client does
     * with a budget, on a shrunken one. */
}
