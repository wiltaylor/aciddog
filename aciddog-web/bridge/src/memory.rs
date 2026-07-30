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
//! **Failures are typed all the way to the HTTP status.** They were not until
//! this change: `routes::vaults::daemon_error` took an `anyhow::Error` and
//! sorted the daemon's *messages* into 404/409/400 by substring, so every
//! wrapper here wore an `anyhow` face with the `RpcError` riding inside it —
//! and every infrastructure failure (daemon not installed, not running, timed
//! out) collapsed into a 500. #29's author flagged that as the half of its
//! fourth criterion left undone; [`api_error`] is the other half.
//!
//! [`api_error`] lives *here* rather than in the routes for the reason
//! `remote_control` keeps its own: two route modules (`routes::vaults` and
//! `routes::agents`) map this daemon's failures, and neither of them should
//! own its identity or its vocabulary.

use std::path::Path;

use serde_json::{json, Value};

use crate::config::Config;
use crate::error::ApiError;
use crate::jsonrpc::{Rpc, RpcError};
use crate::workspace_store::{AgentDef, VaultDef};

/// How this daemon names itself in an HTTP failure: the wire code prefix and
/// the human name `ApiError::from_rpc` needs. One constant each so no caller
/// can disagree about what it dialled. Two facts and not one, deliberately —
/// the code prefix is a literal clients may match on and cannot be derived
/// from prose (see `ApiError::from_rpc`).
const DAEMON_CODE: &str = "memory";
const DAEMON_NAME: &str = "memory daemon";

/// One memory-daemon failure as the HTTP status a caller can act on.
///
/// **Three of the four modes are the shared taxonomy** and go straight
/// through: not there (503 `memory_unavailable`), too slow (504
/// `memory_timeout`), spoke badly (502 `memory_protocol`). Every one of them
/// used to be a 500, so an installation that simply does not run a memory
/// daemon told the browser the bridge was broken.
///
/// **The fourth mode still sorts on message text, and that is the daemon's
/// doing rather than a shortcut.** `aciddog-memory/src/daemon.rs` answers
/// *every* failed dispatch with the one code `-32000`: a missing vault, a
/// duplicate name, an ambiguous selector and a failed sqlite write are
/// indistinguishable on the wire and differ only in prose. `RpcError::Rpc`'s
/// code is therefore not a discriminator here and cannot be made into one
/// from this side, so the table below is the only thing keeping "vault not
/// found" a 404 rather than a 500 — which the vault viewer relies on. **What
/// would let it go:** the daemon assigning a distinct code per failure class
/// (JSON-RPC reserves -32000..-32099 for exactly this), at which point this
/// arm becomes a match on `code` and the prose stops being load-bearing.
///
/// The daemon's *other* code, `-32700` for a line it could not parse, is
/// deliberately absent: it rides on `"id": null`, so the shared client's id
/// matching skips it as a notification and the call times out instead. A
/// branch for it would be unreachable.
///
/// An unrecognised refusal stays a **500** rather than the shared taxonomy's
/// 400, for the same reason the table exists: -32000 also carries the
/// daemon's own internal faults, and answering those 400 would blame the
/// caller for the daemon's disk. `from_rpc` may assume a refusal is the
/// caller's fault because the task daemon separates the two; this one does
/// not.
pub fn api_error(context: &str, error: RpcError) -> ApiError {
    let RpcError::Rpc { message, .. } = &error else {
        // No context prefix: `from_rpc`'s wording already names the daemon and
        // the mode, and "memory graph: memory daemon is not running" only
        // buries the sentence an operator needs to read.
        return ApiError::from_rpc(error, DAEMON_CODE, DAEMON_NAME);
    };
    let detail = format!("{context}: {message}");
    let lower = message.to_ascii_lowercase();
    if lower.contains("not found") {
        ApiError::not_found(detail)
    } else if lower.contains("already exists") || lower.contains("unique constraint") {
        ApiError::conflict(detail)
    } else if lower.contains("must be")
        || lower.contains("must contain")
        || lower.contains("ambiguous")
        || lower.contains("is required")
        || lower.contains("not accessible")
    {
        ApiError::bad_request(detail)
    } else {
        ApiError::internal(detail)
    }
}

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

pub async fn list(cfg: &Config) -> Result<Vec<Value>, RpcError> {
    let value = memory_rpc(cfg, "vault.list", json!({})).await?;
    // The one failure a wrapper adds of its own: a well-framed response whose
    // *shape* is not what the method promises is the daemon speaking badly, so
    // it earns `Protocol`'s 502 rather than being flattened into the 500 the
    // `?` on `serde_json::Error` used to produce.
    serde_json::from_value(value).map_err(|e| RpcError::Protocol(format!("vault.list: {e}")))
}

pub async fn create_workspace(
    cfg: &Config,
    workspace: &str,
    root: &Path,
    name: &str,
) -> Result<Value, RpcError> {
    memory_rpc(cfg, "vault.create", json!({"name":name,"scope":"workspace","workspace":workspace,"path":root.join(".aciddog/vaults").join(format!("{name}.sqlite3"))})).await
}

pub async fn remove_workspace(
    cfg: &Config,
    workspace: &str,
    name: &str,
) -> Result<Value, RpcError> {
    memory_rpc(
        cfg,
        "vault.remove",
        json!({"vault":format!("workspace/{name}"),"workspace":workspace}),
    )
    .await
}

pub async fn create_global(cfg: &Config, name: &str) -> Result<Value, RpcError> {
    memory_rpc(cfg, "vault.create", json!({"name":name,"scope":"global"})).await
}

pub async fn remove_global(cfg: &Config, name: &str) -> Result<Value, RpcError> {
    memory_rpc(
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
 * `vault.remove` does. So these are plain `memory_rpc`s — no capability is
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
pub async fn graph(cfg: &Config, vault: &str, workspace: Option<&str>) -> Result<Value, RpcError> {
    memory_rpc(cfg, "memory.graph", scoped(vault, workspace, json!({}))).await
}

pub async fn node_get(
    cfg: &Config,
    vault: &str,
    workspace: Option<&str>,
    name: &str,
) -> Result<Value, RpcError> {
    memory_rpc(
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
) -> Result<Value, RpcError> {
    memory_rpc(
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
) -> Result<Value, RpcError> {
    let mut extra = json!({"name": name, "content": content});
    if let Some(new_name) = new_name {
        extra["new_name"] = json!(new_name);
    }
    memory_rpc(cfg, "memory.edit", scoped(vault, workspace, extra)).await
}

pub async fn node_remove(
    cfg: &Config,
    vault: &str,
    workspace: Option<&str>,
    name: &str,
) -> Result<Value, RpcError> {
    memory_rpc(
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
) -> Result<Value, RpcError> {
    memory_rpc(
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
) -> Result<Value, RpcError> {
    memory_rpc(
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
) -> Result<Value, RpcError> {
    memory_rpc(
        cfg,
        "search",
        scoped(vault, workspace, json!({"query": query, "limit": limit})),
    )
    .await
}

pub async fn issue(
    cfg: &Config,
    workspace: &str,
    def: &AgentDef,
) -> Result<Option<String>, RpcError> {
    if def.vaults.is_empty() {
        return Ok(None);
    }
    let grants = def
        .vaults
        .iter()
        .map(|grant| json!({"vault":grant.vault,"access":grant.access}))
        .collect::<Vec<_>>();
    let value = memory_rpc(
        cfg,
        "session.issue",
        json!({"agent":def.name,"workspace":workspace,"grants":grants,"ttl_secs":86400}),
    )
    .await?;
    Ok(value["token"].as_str().map(str::to_owned))
}

/// Drop every capability held by one definition in one workspace, returning
/// how many were dropped so the caller can say what a live instance just lost.
pub async fn revoke_agent(cfg: &Config, workspace: &str, agent: &str) -> Result<u64, RpcError> {
    let result = memory_rpc(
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
) -> Result<(), RpcError> {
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
        let seen = memory_rpc(&cfg, "vault.list", json!({"scope": "global"}))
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
    /// words — the words being what [`api_error`] has to sort on, because the
    /// code is `-32000` for every refusal this daemon issues.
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
        // …and it reaches a route as the type, not as prose in an `anyhow`,
        // so the whole chain from wire to status is one witness: the wrapper
        // the viewer actually calls, refused by a real daemon, is a 404.
        let refused = graph(&cfg, "workspace/notes", Some("ws-1"))
            .await
            .unwrap_err();
        let rendered = format!("{:?}", api_error("memory graph", refused));
        assert!(rendered.contains("404"), "{rendered}");
        assert!(rendered.contains("vault not found"), "{rendered}");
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

    /* --------------------- the statuses (this ticket) -------------------- *
     *
     * #29 typed the exchange and stopped there: the wrappers kept an `anyhow`
     * face because `routes::vaults::daemon_error` took one, so the four modes
     * were re-flattened into a 500 one line above the browser. These pin the
     * seam that replaced it, from a real socket where it can be driven.
     */

    /// **The witness this ticket exists for.** An installation with no memory
    /// daemon is not a broken bridge, and 500 is the one answer that sends
    /// its operator to read the bridge's log instead of starting the daemon.
    /// Driven through a *wrapper* rather than [`api_error`] alone, because
    /// "the wrapper still loses the type" is exactly the defect — and through
    /// both halves of "not there", since a live socket with no token file
    /// reads as a daemon that never started.
    #[tokio::test]
    async fn a_daemon_that_is_not_running_answers_503_not_500() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = fixture(&dir);

        let rendered = format!(
            "{:?}",
            api_error("memory vaults", list(&cfg).await.unwrap_err())
        );
        assert!(rendered.contains("503"), "{rendered}");
        assert!(!rendered.contains("500"), "{rendered}");
        // The wire code is a fact of its own, not decoration: `from_rpc` takes
        // a prefix precisely because clients may match one literally.
        assert!(rendered.contains("memory_unavailable"), "{rendered}");
        assert!(
            rendered.contains("memory daemon is not running"),
            "{rendered}"
        );

        serve_echo(&cfg.memory_sock);
        std::fs::remove_file(&cfg.memory_admin_token).unwrap();
        let rendered = format!(
            "{:?}",
            api_error("issue memory capability", list(&cfg).await.unwrap_err())
        );
        assert!(rendered.contains("503"), "{rendered}");
    }

    /// The other two infrastructure modes, which were 500s beside it: a daemon
    /// that took the connection and then said nothing is a 504, and one that
    /// hung up mid-exchange is a 502. Neither is a refusal, so neither is
    /// prefixed with the caller's context — an operator reading "memory graph:
    /// memory daemon did not respond in time" learns nothing from the prefix.
    #[test]
    fn the_infrastructure_modes_keep_the_shared_taxonomys_statuses() {
        let rendered = |e: RpcError| format!("{:?}", api_error("memory graph", e));

        let slow = rendered(RpcError::Timeout);
        assert!(slow.contains("504"), "{slow}");
        assert!(slow.contains("memory_timeout"), "{slow}");

        let bad = rendered(RpcError::Protocol("daemon closed the connection".into()));
        assert!(bad.contains("502"), "{bad}");
        assert!(bad.contains("memory_protocol"), "{bad}");
        assert!(!bad.contains("memory graph:"), "{bad}");

        // And nothing borrowed the task daemon's identity on the way past.
        for mode in [RpcError::Unavailable, RpcError::Timeout] {
            assert!(!rendered(mode).contains("taskd"));
        }
    }

    /// **The refusals must not move**, and this is the half of the sort that
    /// survived: the daemon issues `-32000` for every one of these, so the
    /// message text is the only discriminator there is (see [`api_error`]).
    /// Operators read these statuses today — a vault the viewer asked for and
    /// the daemon does not hold is a 404, a duplicate is a 409, a selector the
    /// daemon will not guess at is a 400.
    #[test]
    fn a_refusal_still_answers_the_status_it_always_did() {
        // The messages are `aciddog-memory`'s own, copied from `store.rs`.
        let status = |message: &str| {
            format!(
                "{:?}",
                api_error(
                    "ctx",
                    RpcError::Rpc {
                        code: -32000,
                        message: message.into(),
                    },
                )
            )
        };
        assert!(status("memory node not found").contains("404"));
        assert!(status("vault not found").contains("404"));
        assert!(status("memory link not found").contains("404"));
        assert!(status("vault already exists").contains("409"));
        assert!(status("vault name is ambiguous; use a scoped selector").contains("400"));
        assert!(
            status("relation must contain letters, digits, dash, underscore, or dot")
                .contains("400")
        );
        assert!(status("node name must be 1-200 characters on one line").contains("400"));
        assert!(status("a vault selector is required").contains("400"));
        assert!(status("vault is not accessible with this capability").contains("400"));
        // An unrecognised refusal stays a 500 rather than taking `from_rpc`'s
        // blanket 400: -32000 also carries the daemon's own faults, and a
        // failing disk is not the caller's fault to be told about.
        let unknown = status("disk I/O error");
        assert!(unknown.contains("500"), "{unknown}");
        assert!(!unknown.contains("memory_rejected"), "{unknown}");
        // The caller's context still rides along on a refusal, where it says
        // which operation the daemon turned down.
        assert!(status("vault not found").contains("ctx: vault not found"));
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
