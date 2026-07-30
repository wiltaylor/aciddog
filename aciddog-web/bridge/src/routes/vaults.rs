//! Memory vault handlers: the vaults themselves (list, create, delete) and
//! what is inside them (the whole graph, nodes, links, search) for the web
//! UI's vault viewer.
//!
//! Everything below `/api/memory/` is **installation-wide** in
//! `routes::policy` — see the note on the content routes for why they must not
//! be classified `Workspace`.

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;

use super::AppState;

#[derive(Deserialize)]
pub(super) struct MemoryVaultQuery {
    #[serde(default)]
    workspace_id: Option<String>,
}

pub(super) async fn memory_vaults(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<MemoryVaultQuery>,
) -> Result<Json<Value>, ApiError> {
    let values = crate::memory::list(&state.cfg)
        .await
        .map_err(|e| ApiError::internal(format!("memory vaults: {e:#}")))?;
    let filtered = values
        .into_iter()
        .filter(|vault| {
            vault["scope"] == "global"
                || query
                    .workspace_id
                    .as_deref()
                    .is_some_and(|id| vault["workspace"].as_str() == Some(id))
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({"vaults": filtered})))
}

#[derive(Deserialize)]
pub(super) struct MemoryVaultReq {
    name: String,
    scope: String,
    #[serde(default)]
    workspace_id: Option<String>,
}

pub(super) async fn memory_vault_create(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<MemoryVaultReq>,
) -> Result<Json<Value>, ApiError> {
    if !crate::workspace_store::valid_slug(&req.name) {
        return Err(ApiError::bad_request(
            "vault name must be a kebab-case slug",
        ));
    }
    let value = match req.scope.as_str() {
        "global" => crate::memory::create_global(&state.cfg, &req.name).await,
        "workspace" => {
            let workspace = req
                .workspace_id
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("workspace_id is required"))?;
            let root = state
                .sessions
                .workspace_root(workspace)
                .ok_or_else(|| ApiError::not_found(format!("workspace {workspace}")))?;
            let value =
                crate::memory::create_workspace(&state.cfg, workspace, &root, &req.name).await;
            if value.is_ok() {
                let name = req.name.clone();
                let (stored, ()) =
                    super::save_defs(&state, workspace, "save workspace vault", move |ws| {
                        crate::workspace_store::add_vault(ws, &name)
                    })
                    .await?;
                // **This notify is new** (#39). Vault delete had one and vault
                // create did not, with nothing in either handler saying which
                // was right; `VaultDef::EFFECTS` now says, and both handlers
                // just do what it says.
                super::apply_save_effects::<crate::workspace_store::VaultDef>(
                    &state, workspace, &stored,
                );
            }
            value
        }
        _ => return Err(ApiError::bad_request("scope must be global or workspace")),
    }
    .map_err(|e| ApiError::internal(format!("create vault: {e:#}")))?;
    Ok(Json(value))
}

pub(super) async fn memory_vault_delete(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<MemoryVaultReq>,
) -> Result<Json<Value>, ApiError> {
    let value = match req.scope.as_str() {
        "global" => {
            let value = crate::memory::remove_global(&state.cfg, &req.name).await;
            if value.is_ok() {
                let selector = format!("global/{}", req.name);
                for workspace in state.sessions.snapshot().workspaces {
                    // The cascade edits *agent* blocks, in every workspace —
                    // there is no global `VaultDef` in any file — so the
                    // effects it needs are the agent kind's, not the vault
                    // kind's.
                    let selector = selector.clone();
                    match super::save_defs(&state, &workspace.id, "remove vault grants", move |ws| {
                        crate::workspace_store::remove_vault_grants(ws, &selector);
                        Ok(())
                    })
                    .await
                    {
                        Ok((stored, ())) => super::apply_save_effects::<
                            crate::workspace_store::AgentDef,
                        >(&state, &workspace.id, &stored),
                        Err(error) => {
                            tracing::warn!(workspace = %workspace.id, error = ?error,
                                "remove vault grants after global vault delete failed; workspace.wcl keeps a dangling grant");
                        }
                    }
                }
            }
            value
        }
        "workspace" => {
            let workspace = req
                .workspace_id
                .as_deref()
                .ok_or_else(|| ApiError::bad_request("workspace_id is required"))?;
            let value = crate::memory::remove_workspace(&state.cfg, workspace, &req.name).await;
            if value.is_ok() {
                // `delete_vault` cascades into the agent blocks too, so both
                // kinds' effects apply — vault's notify, agent's snapshot
                // republish. Neither handler chooses; the kinds do.
                let name = req.name.clone();
                let (stored, ()) =
                    super::save_defs(&state, workspace, "save workspace vault", move |ws| {
                        crate::workspace_store::delete_vault(ws, &name)
                    })
                    .await?;
                super::apply_save_effects::<crate::workspace_store::VaultDef>(
                    &state, workspace, &stored,
                );
                super::apply_save_effects::<crate::workspace_store::AgentDef>(
                    &state, workspace, &stored,
                );
            }
            value
        }
        _ => return Err(ApiError::bad_request("scope must be global or workspace")),
    }
    .map_err(|e| ApiError::internal(format!("delete vault: {e:#}")))?;
    Ok(Json(value))
}

/* --- vault contents ------------------------------------------------------
 *
 * The viewer reads and writes a single vault's nodes and links through the
 * daemon's admin token (see `crate::memory`). Requests name the vault by
 * **scoped selector** (`global/<name>` or `workspace/<name>`) plus, for the
 * workspace scope, the `workspace_id` that disambiguates it — two workspaces
 * may hold same-named vaults and the daemon refuses to guess.
 */

/// The vault a content request acts on. Flattened into every request type so
/// the selector is parsed in exactly one place.
#[derive(Deserialize)]
pub(super) struct VaultRef {
    vault: String,
    #[serde(default)]
    workspace_id: Option<String>,
}

/// The scope half of a validated `<scope>/<name>` selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SelectorScope {
    Global,
    Workspace,
}

/// Validate a vault selector.
///
/// A **scoped** selector is required. The daemon would happily take a bare
/// `notes`, but then a workspace vault and a global one of the same name are
/// told apart only by whichever it finds first — the UI always knows which
/// list the row came from, so it must say.
fn parse_selector(selector: &str) -> Result<SelectorScope, ApiError> {
    let bad = || ApiError::bad_request("vault must be global/<name> or workspace/<name>");
    let (scope, name) = selector.split_once('/').ok_or_else(bad)?;
    if !crate::workspace_store::valid_slug(name) {
        return Err(ApiError::bad_request(
            "vault name must be a kebab-case slug",
        ));
    }
    match scope {
        "global" => Ok(SelectorScope::Global),
        "workspace" => Ok(SelectorScope::Workspace),
        _ => Err(bad()),
    }
}

impl VaultRef {
    /// The selector and the workspace that narrows it, once both are known to
    /// be well formed and the workspace exists.
    fn resolve<'a>(&'a self, state: &AppState) -> Result<(&'a str, Option<&'a str>), ApiError> {
        match parse_selector(&self.vault)? {
            SelectorScope::Global => Ok((&self.vault, None)),
            SelectorScope::Workspace => {
                let workspace = self
                    .workspace_id
                    .as_deref()
                    .ok_or_else(|| ApiError::bad_request("workspace_id is required"))?;
                if state.sessions.workspace_root(workspace).is_none() {
                    return Err(ApiError::not_found(format!("workspace {workspace}")));
                }
                Ok((&self.vault, Some(workspace)))
            }
        }
    }
}

/// Mirrors `aciddog-memory`'s `validate_name`: one line, 1–200 characters, no
/// leading or trailing whitespace. Re-stated here so the bridge answers a bad
/// name with a 400 of its own instead of relaying a daemon 500.
fn valid_node_name(value: &str) -> bool {
    value.trim() == value
        && !value.is_empty()
        && value.len() <= 200
        && !value.contains(['\n', '\r'])
}

/// Mirrors `aciddog-memory`'s `validate_relation`.
fn valid_relation(value: &str) -> bool {
    value.trim() == value
        && !value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn check_node_name(value: &str) -> Result<(), ApiError> {
    if valid_node_name(value) {
        Ok(())
    } else {
        Err(ApiError::bad_request(
            "node name must be 1-200 characters on one line",
        ))
    }
}

/// Turn a daemon error into the status the frontend can act on. The daemon
/// speaks in messages, not codes, so this matches on the handful it produces —
/// anything unrecognised stays a 500 rather than being guessed into a 4xx.
fn daemon_error(context: &str, error: anyhow::Error) -> ApiError {
    let message = format!("{error:#}");
    let lower = message.to_ascii_lowercase();
    if lower.contains("not found") {
        ApiError::not_found(format!("{context}: {message}"))
    } else if lower.contains("already exists") || lower.contains("unique constraint") {
        ApiError::conflict(format!("{context}: {message}"))
    } else if lower.contains("must be")
        || lower.contains("must contain")
        || lower.contains("ambiguous")
        || lower.contains("is required")
        || lower.contains("not accessible")
    {
        ApiError::bad_request(format!("{context}: {message}"))
    } else {
        ApiError::internal(format!("{context}: {message}"))
    }
}

/// `GET /api/memory/graph` — every node and every link in one vault.
pub(super) async fn memory_graph(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<VaultRef>,
) -> Result<Json<Value>, ApiError> {
    let (vault, workspace) = query.resolve(&state)?;
    let value = crate::memory::graph(&state.cfg, vault, workspace)
        .await
        .map_err(|e| daemon_error("memory graph", e))?;
    Ok(Json(value))
}

#[derive(Deserialize)]
pub(super) struct NodeQuery {
    #[serde(flatten)]
    vault: VaultRef,
    name: String,
}

/// `GET /api/memory/node` — one node, refetched after a write rather than
/// trusting local state (agents write to these vaults concurrently).
pub(super) async fn memory_node(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<NodeQuery>,
) -> Result<Json<Value>, ApiError> {
    let (vault, workspace) = query.vault.resolve(&state)?;
    check_node_name(&query.name)?;
    let value = crate::memory::node_get(&state.cfg, vault, workspace, &query.name)
        .await
        .map_err(|e| daemon_error("memory node", e))?;
    Ok(Json(value))
}

#[derive(Deserialize)]
pub(super) struct NodeSaveReq {
    #[serde(flatten)]
    vault: VaultRef,
    name: String,
    #[serde(default)]
    new_name: Option<String>,
    content: String,
}

/// `POST /api/memory/node/save` — create-or-update, with `new_name` for a
/// rename. One route because the inspector's Save button is one action: the
/// node it is editing either already exists or was seeded unsaved by "new
/// node", and the UI should not have to track which.
pub(super) async fn memory_node_save(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<NodeSaveReq>,
) -> Result<Json<Value>, ApiError> {
    let (vault, workspace) = req.vault.resolve(&state)?;
    check_node_name(&req.name)?;
    if let Some(new_name) = req.new_name.as_deref() {
        check_node_name(new_name)?;
    }
    // Ask first rather than parsing "not found" out of an edit failure. The
    // window between the two calls is the same last-write-wins race agents
    // already have with each other, and the viewer refetches after a save.
    let exists = crate::memory::node_get(&state.cfg, vault, workspace, &req.name)
        .await
        .is_ok();
    let node = if exists {
        crate::memory::node_edit(
            &state.cfg,
            vault,
            workspace,
            &req.name,
            req.new_name.as_deref(),
            &req.content,
        )
        .await
    } else {
        // A rename of a node that isn't there is a create under the new name.
        let name = req.new_name.as_deref().unwrap_or(&req.name);
        crate::memory::node_add(&state.cfg, vault, workspace, name, &req.content).await
    }
    .map_err(|e| daemon_error("save memory node", e))?;
    Ok(Json(json!({"node": node, "created": !exists})))
}

#[derive(Deserialize)]
pub(super) struct NodeDeleteReq {
    #[serde(flatten)]
    vault: VaultRef,
    name: String,
}

/// `POST /api/memory/node/delete`. The vault schema cascades link deletes, so
/// the node's links go with it — the UI says so in its confirm prompt.
pub(super) async fn memory_node_delete(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<NodeDeleteReq>,
) -> Result<Json<Value>, ApiError> {
    let (vault, workspace) = req.vault.resolve(&state)?;
    check_node_name(&req.name)?;
    let value = crate::memory::node_remove(&state.cfg, vault, workspace, &req.name)
        .await
        .map_err(|e| daemon_error("delete memory node", e))?;
    Ok(Json(value))
}

#[derive(Deserialize)]
pub(super) struct LinkReq {
    #[serde(flatten)]
    vault: VaultRef,
    source: String,
    relation: String,
    target: String,
}

impl LinkReq {
    fn check(&self) -> Result<(), ApiError> {
        check_node_name(&self.source)?;
        check_node_name(&self.target)?;
        if !valid_relation(&self.relation) {
            return Err(ApiError::bad_request(
                "relation must contain letters, digits, dash, underscore, or dot",
            ));
        }
        Ok(())
    }
}

/// `POST /api/memory/link/add`.
pub(super) async fn memory_link_add(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<LinkReq>,
) -> Result<Json<Value>, ApiError> {
    let (vault, workspace) = req.vault.resolve(&state)?;
    req.check()?;
    let value = crate::memory::link_add(
        &state.cfg,
        vault,
        workspace,
        &req.source,
        &req.relation,
        &req.target,
    )
    .await
    .map_err(|e| daemon_error("add memory link", e))?;
    Ok(Json(value))
}

/// `POST /api/memory/link/delete`.
pub(super) async fn memory_link_delete(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<LinkReq>,
) -> Result<Json<Value>, ApiError> {
    let (vault, workspace) = req.vault.resolve(&state)?;
    req.check()?;
    let value = crate::memory::link_remove(
        &state.cfg,
        vault,
        workspace,
        &req.source,
        &req.relation,
        &req.target,
    )
    .await
    .map_err(|e| daemon_error("delete memory link", e))?;
    Ok(Json(value))
}

#[derive(Deserialize)]
pub(super) struct SearchQuery {
    #[serde(flatten)]
    vault: VaultRef,
    q: String,
    #[serde(default)]
    limit: Option<usize>,
}

/// `GET /api/memory/search` — the daemon's hybrid search (lexical FTS5 +
/// local vectors), which is the vault's whole point; the viewer highlights the
/// hits rather than filtering the graph down to them.
pub(super) async fn memory_search(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(query): Query<SearchQuery>,
) -> Result<Json<Value>, ApiError> {
    let (vault, workspace) = query.vault.resolve(&state)?;
    if query.q.trim().is_empty() {
        return Err(ApiError::bad_request("q is required"));
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let results = crate::memory::search(&state.cfg, vault, workspace, &query.q, limit)
        .await
        .map_err(|e| daemon_error("memory search", e))?;
    Ok(Json(json!({ "results": results })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_scoped_selectors_are_accepted() {
        assert_eq!(
            parse_selector("global/notes").unwrap(),
            SelectorScope::Global
        );
        assert_eq!(
            parse_selector("workspace/project-knowledge").unwrap(),
            SelectorScope::Workspace
        );
        // A bare name is ambiguous across scopes — the UI knows which list the
        // row came from, so it has to say.
        assert!(parse_selector("notes").is_err());
        assert!(parse_selector("").is_err());
        assert!(parse_selector("other/notes").is_err());
        // The name half is still a slug, and `..` can't smuggle a path in.
        assert!(parse_selector("global/Notes").is_err());
        assert!(parse_selector("global/../etc").is_err());
        assert!(parse_selector("global/notes/extra").is_err());
        assert!(parse_selector("global/").is_err());
    }

    #[test]
    fn node_names_follow_the_daemons_rule() {
        assert!(valid_node_name("alpha"));
        assert!(valid_node_name("Some Node — with punctuation!"));
        assert!(!valid_node_name(""));
        assert!(!valid_node_name(" leading"));
        assert!(!valid_node_name("trailing "));
        assert!(!valid_node_name("two\nlines"));
        assert!(!valid_node_name("carriage\rreturn"));
        assert!(valid_node_name(&"a".repeat(200)));
        assert!(!valid_node_name(&"a".repeat(201)));
    }

    #[test]
    fn relations_follow_the_daemons_rule() {
        assert!(valid_relation("related-to"));
        assert!(valid_relation("depends_on"));
        assert!(valid_relation("v1.2"));
        assert!(!valid_relation(""));
        assert!(!valid_relation("has space"));
        assert!(!valid_relation("slash/es"));
        assert!(!valid_relation(&"a".repeat(65)));
    }

    #[test]
    fn daemon_errors_map_onto_statuses_the_ui_can_act_on() {
        let status =
            |message: &str| format!("{:?}", daemon_error("ctx", anyhow::anyhow!("{message}")));
        assert!(status("memory node not found").contains("404"));
        assert!(status("vault not found").contains("404"));
        assert!(status("vault already exists").contains("409"));
        assert!(status("vault name is ambiguous; use a scoped selector").contains("400"));
        assert!(status("relation must contain letters").contains("400"));
        // Nothing recognised stays a 500 rather than being guessed at.
        assert!(status("disk on fire").contains("500"));
    }
}
