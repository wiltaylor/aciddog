//! Server-side enforcement of agent API grants.
//!
//! One `axum::middleware::from_fn` layer over the bridge's own router. It
//! resolves the caller (see [`crate::auth::Caller`]) and, for a
//! **workspace-scoped** agent, decides whether the request stays inside that
//! workspace. Users, open-mode callers and globally-scoped agents pass
//! straight through — the layer only ever narrows.
//!
//! The rule table below is **fail closed**: a path nobody has classified is
//! `Global`, so a new route is unreachable by a workspace-scoped agent until
//! someone thinks about it. Denials are 403 with a body naming the grant, so
//! an agent can tell "outside my scope" from "broken".
//!
//! Not a sandbox: a granted agent has a shell on the host and can edit
//! `workspace.wcl` directly. This is a guard-rail against casual blast
//! radius, and the skill says so.

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use serde_json::Value;

use crate::auth::Caller;
use crate::error::ApiError;

use super::AppState;

/// Ceiling on a buffered request body. Matches the largest per-route limit
/// (pasted images, task attachments) so scoping never rejects a body the
/// handler would have accepted.
const BODY_LIMIT: usize = super::IMAGE_BODY_LIMIT;

/// What a path requires of a workspace-scoped agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Rule {
    /// No credential-specific restriction (still behind `AuthUser`).
    Public,
    /// Installation-wide: refused for a workspace-scoped grant.
    Global,
    /// Allowed when the request resolves to the grant's own workspace.
    Workspace(Carrier),
    /// `GET /api/state`: never refused — the handler returns a snapshot
    /// filtered to the grant's workspace instead. It is the CLI's primary
    /// discovery call, so a 403 here would break `aciddog state` outright.
    FilteredState,
}

/// Where a request carries the thing that identifies its workspace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Carrier {
    /// `workspace_id` — the bridge's own routes.
    WorkspaceId,
    /// `workspace` — the task-daemon proxy and the test runner.
    WorkspaceField,
    /// `board` when present, else `workspace` (the `pick_with_board` shape).
    BoardOrWorkspace,
    /// A board id in `board`.
    Board,
    /// A board id in `id`.
    BoardAsId,
    /// A task id in `id`.
    Task,
    /// A column or tag id in `id`, else in `column` (`/api/task/archive_column`
    /// names its column that way) — resolved by scanning the caller's own
    /// boards, so it answers "is this mine?" rather than "whose is it?".
    BoardChild,
    /// A chat id in `id`.
    Chat,
    /// A task-daemon agent id in `id`.
    Agent,
    /// A tab id in `tab_id`.
    Tab,
    /// A pane id in `pane_id`.
    Pane,
    /// A pane id as the last path segment (`/api/term/{pane_id}`).
    PanePath,
    /// `/api/pane/move`: the pane AND, when present, the destination tab —
    /// otherwise a scoped agent could push one of its panes into someone
    /// else's tab.
    PaneMove,
    /// `/api/task/reassign`: the source task AND the destination board or
    /// workspace, for the same reason.
    TaskReassign,
    /// A filesystem path in `path`, confined to the workspace root.
    FsPath,
    /// A filesystem path in `dir`, confined to the workspace root.
    FsDir,
}

/// Classify a request path. Prefix-matched entries come first so
/// `/api/term/{id}` is caught before the fail-closed default.
pub(crate) fn rule_for(path: &str) -> Rule {
    use Carrier::*;
    use Rule::*;

    if let Some(rule) = match path {
        "/api/bridge/info" => Some(Public),
        // Daemon liveness only — no workspace data crosses it.
        "/api/task/info" => Some(Public),
        "/api/state" => Some(FilteredState),

        // --- bridge routes carrying `workspace_id` -----------------------
        "/api/workspace/rename"
        | "/api/workspace/agents"
        | "/api/workspace/agent/attach"
        | "/api/workspace/agent/spawn"
        | "/api/workspace/agent/stop"
        | "/api/workspace/agent/clear_auth"
        | "/api/workspace/agent/input"
        | "/api/workspace/agent_def/save"
        | "/api/workspace/agent_def/delete"
        | "/api/workspace/script_def/save"
        | "/api/workspace/script_def/delete"
        | "/api/workspace/test_def/save"
        | "/api/workspace/test_def/delete"
        | "/api/workspace/cron_def/save"
        | "/api/workspace/cron_def/delete"
        | "/api/workspace/package/add"
        | "/api/workspace/package/remove"
        | "/api/workspace/packages/sync"
        | "/api/chatlogs"
        | "/api/chatlogs/read"
        | "/api/chatlogs/asset"
        | "/api/chatlogs/delete"
        | "/api/cron/run"
        | "/api/test/run"
        | "/api/test/cancel"
        | "/api/repo/list"
        | "/api/repo/add"
        | "/api/repo/remove"
        | "/api/repo/info"
        | "/api/repo/fetch"
        | "/api/repo/pull"
        | "/api/repo/worktree/create"
        | "/api/repo/worktree/delete"
        | "/api/repo/worktree/sweep"
        | "/api/desktop/ensure"
        | "/api/memory/vaults"
        | "/api/tab/create" => Some(Workspace(WorkspaceId)),

        // --- routes carrying `workspace` ---------------------------------
        "/api/test/runs"
        | "/api/test/output"
        | "/api/task/boards"
        | "/api/task/board/create"
        | "/api/task/chats"
        | "/api/task/chat/create" => Some(Workspace(WorkspaceField)),

        // --- task-daemon proxies with the `board`-else-`workspace` shape --
        "/api/task/board"
        | "/api/task/archived"
        | "/api/task/create"
        | "/api/task/tag/create"
        | "/api/task/tag/add_defaults"
        | "/api/task/column/create" => Some(Workspace(BoardOrWorkspace)),

        "/api/task/board/delete" => Some(Workspace(Board)),
        "/api/task/board/rename" => Some(Workspace(BoardAsId)),
        "/api/task/reassign" => Some(Workspace(TaskReassign)),

        // --- task-daemon proxies keyed on a task id ----------------------
        "/api/task/task"
        | "/api/task/update"
        | "/api/task/delete"
        | "/api/task/move"
        | "/api/task/assign"
        | "/api/task/unassign"
        | "/api/task/block"
        | "/api/task/unblock"
        | "/api/task/unarchive"
        | "/api/task/questions/answer"
        | "/api/task/worklog"
        | "/api/task/attachment/add"
        | "/api/task/attachment/get"
        | "/api/task/attachment/update"
        | "/api/task/attachment/remove" => Some(Workspace(Task)),

        "/api/task/column/update"
        | "/api/task/column/delete"
        | "/api/task/tag/update"
        | "/api/task/tag/delete"
        // Keyed on a column, which `BoardChild` resolves like any other.
        | "/api/task/archive_column" => Some(Workspace(BoardChild)),

        "/api/task/chat" | "/api/task/chat/post" | "/api/task/chat/close" => Some(Workspace(Chat)),

        "/api/task/agent/deregister" | "/api/task/agent/remove" => Some(Workspace(Agent)),

        // --- session model ------------------------------------------------
        "/api/tab/close" | "/api/tab/rename" | "/api/pane/open" | "/api/layout/ratio" => {
            Some(Workspace(Tab))
        }
        "/api/pane/close" | "/api/pane/rename" | "/api/pane/focus" | "/api/pane/set_url"
        | "/api/agent/image" => Some(Workspace(Pane)),
        "/api/pane/move" => Some(Workspace(PaneMove)),

        // --- files/git ----------------------------------------------------
        "/api/fs/list" | "/api/fs/read" | "/api/fs/write" => Some(Workspace(FsPath)),
        "/api/git/status" | "/api/git/diff" | "/api/git/branch_status" | "/api/git/branch_diff" => {
            Some(Workspace(FsDir))
        }

        // --- installation-wide, spelled out so the table documents itself -
        //
        // The `/api/memory/*` content routes are deliberately Global, not
        // Workspace(WorkspaceId), even though they carry a `workspace_id`.
        // They reach a vault through the daemon's ADMIN token, which has no
        // grants: classifying them Workspace would let any agent holding a
        // workspace API grant read and write every vault in that workspace,
        // bypassing the per-vault capability grants in its `workspace.wcl`
        // entirely. They exist for the human viewer in the web UI; an agent
        // reaches its own vaults through `aciddog-memory` with the capability
        // it was actually granted.
        "/api/workspace/create"
        | "/api/workspace/close"
        | "/api/memory/vault/create"
        | "/api/memory/vault/delete"
        | "/api/memory/graph"
        | "/api/memory/node"
        | "/api/memory/node/save"
        | "/api/memory/node/delete"
        | "/api/memory/link/add"
        | "/api/memory/link/delete"
        | "/api/memory/search"
        | "/api/task/defaults"
        | "/api/task/agents"
        | "/api/task/mailboxes"
        | "/api/runner/harness-defaults"
        | "/api/runner/harness-default"
        // Self-update replaces the binaries every workspace runs on, or the
        // container all of them live in. The fail-closed default would already
        // refuse a workspace-scoped grant; these are spelled out because an
        // explicit entry documents the intent, where the default only catches
        // an oversight. A Global-scoped grant (the meta agent) passes, which is
        // the point: an agent can drive an update end-to-end when asked.
        | "/api/update/status"
        | "/api/update/runs"
        | "/api/update/output"
        | "/api/update/run"
        | "/api/update/stage"
        | "/api/update/confirm"
        | "/api/update/rollback"
        | "/api/preview/session" => Some(Global),
        _ => None,
    } {
        return rule;
    }
    if path.starts_with("/api/term/") {
        return Workspace(PanePath);
    }
    // Everything unclassified — pkg, subman, gitcred, playwright,
    // remote-control, the mail surface, the preview proxy, the webhook and
    // endpoint-binary exceptions — is installation-wide until proven
    // otherwise.
    Global
}

/// Middleware entry point. Resolves the caller, applies [`rule_for`] when it
/// is a workspace-scoped agent, and hands the decision downstream in the
/// request extensions for [`crate::auth::AuthUser`] to pick up.
pub(crate) async fn enforce(
    State(state): State<AppState>,
    request: Request,
    next: Next,
) -> Response {
    let (parts, body) = request.into_parts();
    let presented = crate::auth::bearer_token(&parts).or_else(|| crate::auth::query_token(&parts));
    let caller = match presented
        .as_deref()
        .filter(|t| t.starts_with(crate::apigrant::TOKEN_PREFIX))
    {
        Some(token) => match state.api_tokens.lookup(token) {
            Some(session) => Caller::Agent(session),
            // A revoked or forged capability. Never fall through to the JWT
            // path — the prefix says what this claims to be.
            None => {
                return ApiError::unauthorized().into_response();
            }
        },
        None => Caller::User,
    };

    // Only a workspace-scoped grant narrows anything; everyone else is
    // unaffected and never pays for body buffering. Note the extension is
    // inserted ONLY for agent callers — a `Caller::User` marker would tell
    // `AuthUser` the request is already authenticated and skip the JWT check.
    let Some(granted) = caller.scoped_workspace().map(str::to_owned) else {
        return next.run(insert_caller(parts, body, caller)).await;
    };

    let rule = rule_for(parts.uri.path());
    let carrier = match rule {
        Rule::Public | Rule::FilteredState => {
            return next.run(insert_caller(parts, body, caller)).await;
        }
        Rule::Global => {
            return denied(parts.uri.path(), &granted).into_response();
        }
        Rule::Workspace(carrier) => carrier,
    };

    // Params live in the query string and/or the JSON body; buffer once and
    // re-emit so the handler still sees an intact request.
    let bytes = match axum::body::to_bytes(body, BODY_LIMIT).await {
        Ok(bytes) => bytes,
        Err(_) => return ApiError::bad_request("request body too large").into_response(),
    };
    let params = match merge_params(parts.uri.query(), &bytes) {
        Ok(params) => params,
        Err(key) => return ambiguous(parts.uri.path(), &granted, &key).into_response(),
    };

    let resolved = match resolve(&state, carrier, &params, parts.uri.path()).await {
        Ok(resolved) => resolved,
        Err(error) => return error.into_response(),
    };
    match resolved {
        Some(workspace) if workspace == granted => {
            next.run(insert_caller(parts, Body::from(bytes), caller))
                .await
        }
        _ => denied(parts.uri.path(), &granted).into_response(),
    }
}

/// Reassemble the request, tagging it with the resolved caller — but only
/// for agents. `AuthUser` treats the extension as proof of authentication, so
/// marking a tokenless request as `Caller::User` would make every route open.
fn insert_caller(mut parts: axum::http::request::Parts, body: Body, caller: Caller) -> Request {
    if matches!(caller, Caller::Agent(_)) {
        parts.extensions.insert(caller);
    }
    Request::from_parts(parts, body)
}

/// A request this layer cannot read unambiguously. Naming the key is safe —
/// it came from the caller's own request — and tells an honest client exactly
/// what to drop.
fn ambiguous(path: &str, granted: &str, key: &str) -> ApiError {
    ApiError::forbidden(format!(
        "{path} carries conflicting values for {key:?} in the query string and the body, \
         so it cannot be checked against this agent's grant (workspace {granted})"
    ))
}

/// The 403 body. It names the caller's own workspace and nothing else —
/// echoing *which* workspace an id belongs to would let a scoped agent probe
/// the rest of the installation one id at a time.
fn denied(path: &str, granted: &str) -> ApiError {
    ApiError::forbidden(format!(
        "{path} is outside this agent's grant (workspace {granted})"
    ))
}

/// Every top-level parameter the request carries, from the query string and
/// the JSON body. `Err(key)` when the two sources disagree about `key`.
///
/// Disagreement has to be fatal rather than resolved by a precedence rule.
/// The bridge's GET handlers read `Query` and ignore the body; its POST
/// handlers read the body and ignore the query. Picking either side as the
/// winner therefore leaves the other side free to carry the *real* target
/// past this layer while a decoy satisfies it — a workspace-scoped
/// capability could name someone else's workspace in a GET query and hide
/// its own id in the body. Refusing the ambiguity closes that regardless of
/// which side any given handler happens to read. No honest caller sends one
/// parameter twice with two values.
fn merge_params(query: Option<&str>, body: &Bytes) -> Result<Value, String> {
    let mut map = serde_json::Map::new();
    let mut put = |key: String, value: Value| match map.get(&key) {
        // Also catches `?w=a&w=b`: axum's `Query` rejects duplicates with a
        // 400, but that is the handler's doing, not this layer's, and a route
        // that parses its query by hand would not.
        Some(existing) if *existing != value => Err(key),
        _ => {
            map.insert(key, value);
            Ok(())
        }
    };
    for (key, value) in query.map(crate::auth::query_pairs).unwrap_or_default() {
        put(key, Value::String(value))?;
    }
    if let Ok(Value::Object(fields)) = serde_json::from_slice::<Value>(body) {
        for (key, value) in fields {
            put(key, value)?;
        }
    }
    Ok(Value::Object(map))
}

fn field<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str)
}

/// The board child a [`Carrier::BoardChild`] request names: `id` for the
/// column/tag routes, `column` for `/api/task/archive_column`, which has no
/// `id` of its own.
fn board_child_id(params: &Value) -> Option<&str> {
    field(params, "id").or_else(|| field(params, "column"))
}

/// Resolve a request to the workspace it acts on. `None` means "could not be
/// tied to any workspace", which the caller turns into a 403 — never an
/// allow.
async fn resolve(
    state: &AppState,
    carrier: Carrier,
    params: &Value,
    path: &str,
) -> Result<Option<String>, ApiError> {
    let workspace = match carrier {
        Carrier::WorkspaceId => field(params, "workspace_id").map(str::to_owned),
        Carrier::WorkspaceField => field(params, "workspace").map(str::to_owned),
        Carrier::BoardOrWorkspace => match field(params, "board") {
            Some(board) => board_workspace(state, board).await?,
            None => field(params, "workspace").map(str::to_owned),
        },
        Carrier::Board => match field(params, "board") {
            Some(board) => board_workspace(state, board).await?,
            None => None,
        },
        Carrier::BoardAsId => match field(params, "id") {
            Some(board) => board_workspace(state, board).await?,
            None => None,
        },
        // `task.get` reports the board's workspace at the TOP level (board id
        // != workspace id for extra boards) — not inside `task`.
        Carrier::Task => match field(params, "id") {
            Some(id) => {
                daemon_lookup(
                    state,
                    "task.get",
                    serde_json::json!({"id": id, "with_children": false}),
                    &["workspace"],
                )
                .await?
            }
            None => None,
        },
        Carrier::Chat => match field(params, "id") {
            Some(id) => {
                daemon_lookup(
                    state,
                    "chat.get",
                    serde_json::json!({"id": id}),
                    &["chat", "workspace"],
                )
                .await?
            }
            None => None,
        },
        Carrier::Agent => match field(params, "id") {
            Some(id) => {
                daemon_lookup(
                    state,
                    "agent.get",
                    serde_json::json!({"id": id}),
                    &["agent", "workspace"],
                )
                .await?
            }
            None => None,
        },
        Carrier::BoardChild => match board_child_id(params) {
            Some(id) => board_child_workspace(state, id).await?,
            None => None,
        },
        Carrier::Tab => field(params, "tab_id").and_then(|id| state.sessions.tab_workspace(id)),
        Carrier::Pane => field(params, "pane_id").and_then(|id| state.sessions.pane_workspace(id)),
        Carrier::PanePath => path
            .rsplit('/')
            .next()
            .and_then(|id| state.sessions.pane_workspace(id)),
        // Both ends must land in the same workspace, or nothing resolves.
        Carrier::PaneMove => {
            let from = field(params, "pane_id").and_then(|id| state.sessions.pane_workspace(id));
            match (from, field(params, "to_tab_id")) {
                (Some(from), Some(tab)) => state
                    .sessions
                    .tab_workspace(tab)
                    .filter(|to| *to == from)
                    .map(|_| from),
                // No destination tab = a new tab in the pane's own workspace.
                (from, None) => from,
                (None, _) => None,
            }
        }
        Carrier::TaskReassign => {
            let source = match field(params, "id") {
                Some(id) => {
                    daemon_lookup(
                        state,
                        "task.get",
                        serde_json::json!({"id": id, "with_children": false}),
                        &["workspace"],
                    )
                    .await?
                }
                None => None,
            };
            let target = match field(params, "board") {
                Some(board) => board_workspace(state, board).await?,
                None => field(params, "workspace").map(str::to_owned),
            };
            match (source, target) {
                (Some(source), Some(target)) if source == target => Some(source),
                _ => None,
            }
        }
        Carrier::FsPath => confined(state, field(params, "path")),
        Carrier::FsDir => confined(state, field(params, "dir")),
    };
    Ok(workspace)
}

/// Which workspace root contains `path`. Uses the fs handlers' own
/// confinement, so `..` cannot walk out of a workspace and a not-yet-existing
/// file (`/api/fs/write` creates one) still resolves to its workspace.
fn confined(state: &AppState, path: Option<&str>) -> Option<String> {
    let path = path?;
    state
        .sessions
        .snapshot()
        .workspaces
        .into_iter()
        .find(|workspace| crate::files::contains(std::path::Path::new(&workspace.root), path))
        .map(|workspace| workspace.id)
}

/// `board.list` with no workspace returns every board with its workspace —
/// one call answers board→workspace for any board id.
async fn board_workspace(state: &AppState, board: &str) -> Result<Option<String>, ApiError> {
    // A workspace's default board reuses the workspace id, so the common case
    // needs no daemon round-trip at all.
    if state
        .sessions
        .snapshot()
        .workspaces
        .iter()
        .any(|w| w.id == board)
    {
        return Ok(Some(board.to_string()));
    }
    let boards = crate::taskman::call(&state.cfg.taskd_sock, "board.list", serde_json::json!({}))
        .await
        .map_err(|e| ApiError::internal(format!("resolve board scope: {e:?}")))?;
    Ok(boards["boards"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|b| b["id"].as_str() == Some(board))
        .and_then(|b| b["workspace"].as_str())
        .map(str::to_owned))
}

/// Column and tag ids are only meaningful inside a board, and the daemon has
/// no reverse index for them. Scan the caller's own boards: a hit proves the
/// id is theirs, a miss denies — which is the fail-closed answer either way.
async fn board_child_workspace(state: &AppState, id: &str) -> Result<Option<String>, ApiError> {
    let boards = crate::taskman::call(&state.cfg.taskd_sock, "board.list", serde_json::json!({}))
        .await
        .map_err(|e| ApiError::internal(format!("resolve board scope: {e:?}")))?;
    let boards: Vec<(String, String)> = boards["boards"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|b| {
            Some((
                b["id"].as_str()?.to_owned(),
                b["workspace"].as_str()?.to_owned(),
            ))
        })
        .collect();
    for (board, workspace) in boards {
        let found = crate::taskman::call(
            &state.cfg.taskd_sock,
            "column.list",
            serde_json::json!({ "board": board }),
        )
        .await
        .map(|v| {
            v["columns"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|c| c["id"].as_str() == Some(id))
        })
        .unwrap_or(false)
            || crate::taskman::call(
                &state.cfg.taskd_sock,
                "tag.list",
                serde_json::json!({ "board": board }),
            )
            .await
            .map(|v| {
                v["tags"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|t| t["id"].as_str() == Some(id))
            })
            .unwrap_or(false);
        if found {
            return Ok(Some(workspace));
        }
    }
    Ok(None)
}

/// One daemon read, walking `path` into the response for a workspace id. A
/// daemon error resolves to `None` (→ 403) rather than a 500: an unknown id
/// must not be distinguishable from someone else's id.
async fn daemon_lookup(
    state: &AppState,
    method: &str,
    params: Value,
    path: &[&str],
) -> Result<Option<String>, ApiError> {
    let Ok(value) = crate::taskman::call(&state.cfg.taskd_sock, method, params).await else {
        return Ok(None);
    };
    let mut cursor = &value;
    for key in path {
        match cursor.get(key) {
            Some(next) => cursor = next,
            None => return Ok(None),
        }
    }
    Ok(cursor.as_str().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unclassified_paths_fail_closed() {
        assert_eq!(rule_for("/api/pkg/install"), Rule::Global);
        assert_eq!(rule_for("/api/subman/accounts"), Rule::Global);
        assert_eq!(rule_for("/api/gitcred/save"), Rule::Global);
        assert_eq!(rule_for("/api/remote-control/call"), Rule::Global);
        assert_eq!(rule_for("/api/playwright/status"), Rule::Global);
        assert_eq!(rule_for("/preview/http/example.com"), Rule::Global);
        // A route nobody has thought about yet.
        assert_eq!(rule_for("/api/brand/new/thing"), Rule::Global);
    }

    #[test]
    fn installation_wide_surfaces_are_global() {
        for path in [
            "/api/workspace/create",
            "/api/workspace/close",
            "/api/memory/vault/create",
            "/api/memory/vault/delete",
            "/api/task/defaults",
            "/api/task/agents",
            "/api/task/mailboxes",
            // Self-update: every route, spelled out rather than left to the
            // fail-closed default.
            "/api/update/status",
            "/api/update/runs",
            "/api/update/output",
            "/api/update/run",
            "/api/update/stage",
            "/api/update/confirm",
            "/api/update/rollback",
        ] {
            assert_eq!(rule_for(path), Rule::Global, "{path}");
        }
    }

    /// The vault-content routes carry a `workspace_id`, which makes
    /// `Workspace(WorkspaceId)` the tempting classification — and the wrong
    /// one. They reach the daemon with its grantless ADMIN token, so a
    /// workspace-scoped agent allowed through would read and write every vault
    /// in its workspace regardless of the per-vault grants in workspace.wcl.
    #[test]
    fn vault_contents_are_global_not_workspace_scoped() {
        for path in [
            "/api/memory/graph",
            "/api/memory/node",
            "/api/memory/node/save",
            "/api/memory/node/delete",
            "/api/memory/link/add",
            "/api/memory/link/delete",
            "/api/memory/search",
        ] {
            assert_eq!(rule_for(path), Rule::Global, "{path}");
        }
        // The vault *list* stays workspace-scoped: it only names vaults, and
        // an agent legitimately discovers what its workspace has.
        assert_eq!(
            rule_for("/api/memory/vaults"),
            Rule::Workspace(Carrier::WorkspaceId)
        );
    }

    #[test]
    fn workspace_routes_name_their_carrier() {
        assert_eq!(
            rule_for("/api/workspace/agent_def/save"),
            Rule::Workspace(Carrier::WorkspaceId)
        );
        assert_eq!(
            rule_for("/api/test/runs"),
            Rule::Workspace(Carrier::WorkspaceField)
        );
        assert_eq!(
            rule_for("/api/task/create"),
            Rule::Workspace(Carrier::BoardOrWorkspace)
        );
        assert_eq!(rule_for("/api/task/move"), Rule::Workspace(Carrier::Task));
        // Archive: the listing is board-scoped, the bulk archive is keyed on a
        // column and the restore on a task. All three are classified, because
        // an unclassified route is installation-wide.
        assert_eq!(
            rule_for("/api/task/archived"),
            Rule::Workspace(Carrier::BoardOrWorkspace)
        );
        assert_eq!(
            rule_for("/api/task/archive_column"),
            Rule::Workspace(Carrier::BoardChild)
        );
        assert_eq!(
            rule_for("/api/task/unarchive"),
            Rule::Workspace(Carrier::Task)
        );
        // Two-ended moves check both ends.
        assert_eq!(
            rule_for("/api/pane/move"),
            Rule::Workspace(Carrier::PaneMove)
        );
        assert_eq!(
            rule_for("/api/task/reassign"),
            Rule::Workspace(Carrier::TaskReassign)
        );
        assert_eq!(rule_for("/api/term/p7"), Rule::Workspace(Carrier::PanePath));
        assert_eq!(rule_for("/api/fs/read"), Rule::Workspace(Carrier::FsPath));
        assert_eq!(rule_for("/api/git/status"), Rule::Workspace(Carrier::FsDir));
    }

    /// `BoardChild` reads `id` — except on `/api/task/archive_column`, whose
    /// only board child is `column`. Without the fallback that request
    /// resolves to no workspace at all, which is a 403 for a legitimate
    /// workspace-scoped agent.
    #[test]
    fn board_child_falls_back_to_the_column_field() {
        assert_eq!(
            board_child_id(&serde_json::json!({"id": "c-1"})),
            Some("c-1")
        );
        assert_eq!(
            board_child_id(&serde_json::json!({"column": "c-done", "board": "ws1"})),
            Some("c-done")
        );
        // An explicit `id` still wins, and neither key is not a resolution.
        assert_eq!(
            board_child_id(&serde_json::json!({"id": "c-1", "column": "c-2"})),
            Some("c-1")
        );
        assert_eq!(board_child_id(&serde_json::json!({"board": "ws1"})), None);
    }

    #[test]
    fn discovery_routes_stay_reachable() {
        assert_eq!(rule_for("/api/bridge/info"), Rule::Public);
        assert_eq!(rule_for("/api/task/info"), Rule::Public);
        assert_eq!(rule_for("/api/state"), Rule::FilteredState);
    }

    #[test]
    fn params_take_from_both_sources_but_refuse_a_disagreement() {
        // Disjoint keys merge.
        let params = merge_params(
            Some("workspace_id=ws1&other=x"),
            &Bytes::from_static(br#"{"n":3}"#),
        )
        .unwrap();
        assert_eq!(field(&params, "workspace_id"), Some("ws1"));
        assert_eq!(field(&params, "other"), Some("x"));
        assert_eq!(params.get("n").and_then(Value::as_i64), Some(3));

        // Agreeing on a key is fine — it is only a disagreement that hides
        // one value from this layer and shows the other to the handler.
        let params = merge_params(
            Some("workspace_id=ws1"),
            &Bytes::from_static(br#"{"workspace_id":"ws1"}"#),
        )
        .unwrap();
        assert_eq!(field(&params, "workspace_id"), Some("ws1"));

        // Disagreeing is fatal, and the error names the key.
        assert_eq!(
            merge_params(
                Some("workspace_id=ws2"),
                &Bytes::from_static(br#"{"workspace_id":"ws1"}"#),
            ),
            Err("workspace_id".to_string())
        );
        // A type mismatch counts: "5" and 5 are not the same parameter.
        assert!(merge_params(Some("id=5"), &Bytes::from_static(br#"{"id":5}"#)).is_err());
        // So does a repeated query key with two values.
        assert_eq!(
            merge_params(Some("workspace_id=ws1&workspace_id=ws2"), &Bytes::new()),
            Err("workspace_id".to_string())
        );
        // …but a repeated key with the same value is not a disagreement.
        assert!(merge_params(Some("w=ws1&w=ws1"), &Bytes::new()).is_ok());

        // No body, percent-encoded query.
        let params = merge_params(Some("path=%2Fhome%2Fa+b"), &Bytes::new()).unwrap();
        assert_eq!(field(&params, "path"), Some("/home/a b"));

        // A non-object body is simply ignored.
        let params = merge_params(Some("workspace=ws1"), &Bytes::from_static(b"[1,2]")).unwrap();
        assert_eq!(field(&params, "workspace"), Some("ws1"));

        // Neither: nothing resolves, which denies.
        let params = merge_params(None, &Bytes::new()).unwrap();
        assert_eq!(field(&params, "workspace"), None);
    }

    /* --------------- end-to-end, through the real router ---------------- */

    use crate::workspace_store::{AgentDef, ApiGrant, ApiScope};
    use axum::http::StatusCode;
    use tower::ServiceExt;

    struct Harness {
        router: axum::Router,
        state: AppState,
        workspaces: Vec<String>,
        run_calls: std::path::PathBuf,
        _temp: tempfile::TempDir,
    }

    /// A recording `aciddog-run` inside the test's own tempdir. Routes under
    /// test shell out to `aciddog-run sessions --json`, and the real binary
    /// answers about the *live machine* — these assertions would then depend
    /// on what happens to be running on the host, one route change away from
    /// being a mutating call (t-baa63c101d9f). The stub records its argv and
    /// answers with an empty session list.
    fn recording_run_bin(dir: &std::path::Path) -> (std::path::PathBuf, std::path::PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let bin_dir = dir.join("bin");
        std::fs::create_dir_all(&bin_dir).unwrap();
        let bin = bin_dir.join("aciddog-run");
        let calls = bin_dir.join("calls");
        std::fs::write(
            &bin,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> {calls}\n\
                 if [ \"$1\" = sessions ]; then echo '{{\"sessions\":[]}}'; fi\nexit 0\n",
                calls = calls.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        (bin, calls)
    }

    fn def(scope: ApiScope) -> AgentDef {
        AgentDef {
            name: "meta".into(),
            harness: "claude".into(),
            model: None,
            prompt: None,
            system_prompt: None,
            system_prompt_mode: None,
            subscription: None,
            vaults: Vec::new(),
            disabled_tools: Vec::new(),
            remotes: Vec::new(),
            api: Some(ApiGrant { scope }),
            pinned: false,
            task_worktree: true,
            mailbox: true,
            leader: false,
        }
    }

    /// Two real workspaces behind the real router, so requests travel the
    /// same path production ones do — middleware included.
    fn harness() -> Harness {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let (run_bin, run_calls) = recording_run_bin(&root);
        let mut cfg = crate::config::Config::for_tests(&root, Some("x".repeat(32)));
        cfg.aciddog_run_bin = run_bin.to_string_lossy().into_owned();
        let cfg = std::sync::Arc::new(cfg);
        std::fs::create_dir_all(&cfg.workspaces_dir).unwrap();
        let bus = forge_server::EventBus::new();
        let (sessions, _exit) = crate::sessions::Sessions::new_with_workspace_base(
            cfg.shell.clone(),
            cfg.scrollback_bytes,
            cfg.home.clone(),
            cfg.fs_root.clone(),
            cfg.aciddog_run_bin.clone(),
            "/nonexistent/aciddog-subman".into(),
            cfg.gitcred_dir.clone(),
            bus.clone(),
            cfg.workspaces_dir.clone(),
            false,
        );
        let workspaces = vec![
            sessions
                .create_workspace(Some("alpha".into()), None)
                .unwrap(),
            sessions
                .create_workspace(Some("beta".into()), None)
                .unwrap(),
        ];
        let (_taskd_tx, taskd_available) = tokio::sync::watch::channel(false);
        let state = AppState {
            cfg: cfg.clone(),
            desktops: crate::desktop::new_tracker(),
            sessions,
            pkg_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            subman_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            git_locks: crate::gitrepo::GitLocks::default(),
            taskd_available,
            agent_supervisor: std::sync::Arc::new(tokio::sync::Mutex::new(Default::default())),
            agent_supervisor_notify: std::sync::Arc::new(tokio::sync::Notify::new()),
            script_runs: std::sync::Arc::new(tokio::sync::Mutex::new(Default::default())),
            runner_config_lock: std::sync::Arc::new(tokio::sync::Mutex::new(())),
            tests: crate::testrunner::TestRuns::new(cfg.clone(), bus.clone()),
            crons: crate::cron::CronRuntime::default(),
            api_tokens: crate::apigrant::ApiTokens::ephemeral(),
            updates: crate::selfupdate::UpdateRuns::new(cfg.clone(), bus.clone()),
            cpu_sampler: crate::overview::CpuTracker::default(),
        };
        Harness {
            router: super::super::router(state.clone()),
            state,
            workspaces,
            run_calls,
            _temp: temp,
        }
    }

    impl Harness {
        /// Every `aciddog-run` invocation the routes made, one argv per line.
        fn run_calls(&self) -> Vec<String> {
            std::fs::read_to_string(&self.run_calls)
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        fn token(&self, workspace: &str, scope: ApiScope) -> String {
            self.state
                .api_tokens
                .issue(workspace, &def(scope), "meta-1")
                .unwrap()
        }

        async fn get(&self, uri: &str, token: Option<&str>) -> (StatusCode, String) {
            self.send(axum::http::Method::GET, uri, token, None).await
        }

        async fn post(&self, uri: &str, token: Option<&str>, body: Value) -> StatusCode {
            self.send(axum::http::Method::POST, uri, token, Some(body))
                .await
                .0
        }

        async fn send(
            &self,
            method: axum::http::Method,
            uri: &str,
            token: Option<&str>,
            body: Option<Value>,
        ) -> (StatusCode, String) {
            let mut builder = Request::builder().method(method).uri(uri);
            if let Some(token) = token {
                builder = builder.header("Authorization", format!("Bearer {token}"));
            }
            let request = match body {
                Some(body) => builder
                    .header("Content-Type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
                None => builder.body(Body::empty()).unwrap(),
            };
            let response = self.router.clone().oneshot(request).await.unwrap();
            let status = response.status();
            let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, String::from_utf8_lossy(&bytes).into_owned())
        }
    }

    #[tokio::test]
    async fn a_workspace_grant_reaches_its_own_workspace_and_nothing_else() {
        let h = harness();
        let (mine, theirs) = (&h.workspaces[0], &h.workspaces[1]);
        let token = h.token(mine, ApiScope::Workspace);

        // Its own workspace: allowed, and the handler answers for real — the
        // session list comes from the tempdir stub, not from the host daemon.
        let (status, _) = h
            .get(
                &format!("/api/workspace/agents?workspace_id={mine}"),
                Some(&token),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(h.run_calls(), vec!["sessions --json".to_string()]);

        // Someone else's workspace: refused, and the message says why.
        let (status, body) = h
            .get(
                &format!("/api/workspace/agents?workspace_id={theirs}"),
                Some(&token),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert!(body.contains("outside this agent's grant"), "{body}");
        assert!(body.contains(mine), "{body}");
        // …and it must not confirm which workspace the refused id belongs to,
        // or a scoped agent could probe the installation one id at a time.
        assert!(!body.contains(theirs), "{body}");

        // A body carries the id just as well as a query string.
        assert_eq!(
            h.post(
                "/api/workspace/rename",
                Some(&token),
                serde_json::json!({"workspace_id": theirs, "name": "hijacked"}),
            )
            .await,
            StatusCode::FORBIDDEN
        );

        // No workspace at all resolves to nothing, which denies.
        let (status, _) = h.get("/api/workspace/agents", Some(&token)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// The bridge's GET handlers read `Query` and never look at the body, so
    /// a decoy body must not be able to satisfy the scope check on behalf of
    /// a query that names someone else's workspace. Before the conflict rule
    /// this returned 200 with the other workspace's definitions.
    #[tokio::test]
    async fn a_get_query_param_cannot_be_masked_by_a_decoy_body() {
        let h = harness();
        let (mine, theirs) = (&h.workspaces[0], &h.workspaces[1]);
        let token = h.token(mine, ApiScope::Workspace);
        let request = Request::builder()
            .method(axum::http::Method::GET)
            .uri(format!("/api/workspace/agents?workspace_id={theirs}"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({ "workspace_id": mine }).to_string(),
            ))
            .unwrap();
        let response = h.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        let body = axum::body::to_bytes(response.into_body(), 1 << 20)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&body);
        assert!(body.contains("conflicting values"), "{body}");
        assert!(body.contains("workspace_id"), "{body}");
    }

    /// …and the mirror image: a POST handler reads the body, so a decoy
    /// *query* must not satisfy the check on its behalf either. No
    /// Workspace-classified POST route reads `Query` today; the conflict rule
    /// is what keeps that from mattering if one ever does.
    #[tokio::test]
    async fn a_post_body_param_cannot_be_masked_by_a_decoy_query() {
        let h = harness();
        let (mine, theirs) = (&h.workspaces[0], &h.workspaces[1]);
        let token = h.token(mine, ApiScope::Workspace);
        let request = Request::builder()
            .method(axum::http::Method::POST)
            .uri(format!("/api/workspace/rename?workspace_id={mine}"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({ "workspace_id": theirs, "name": "hijacked" }).to_string(),
            ))
            .unwrap();
        let response = h.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
    }

    /// An agreeing query and body is an ordinary request, not an attack.
    #[tokio::test]
    async fn a_query_and_body_that_agree_are_allowed_through() {
        let h = harness();
        let mine = &h.workspaces[0];
        let token = h.token(mine, ApiScope::Workspace);
        let request = Request::builder()
            .method(axum::http::Method::GET)
            .uri(format!("/api/workspace/agents?workspace_id={mine}"))
            .header("Authorization", format!("Bearer {token}"))
            .header("Content-Type", "application/json")
            .body(Body::from(
                serde_json::json!({ "workspace_id": mine }).to_string(),
            ))
            .unwrap();
        let response = h.router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn a_workspace_grant_is_refused_installation_wide_and_unclassified_routes() {
        let h = harness();
        let token = h.token(&h.workspaces[0], ApiScope::Workspace);
        for path in [
            "/api/workspace/create",
            "/api/pkg/install",
            "/api/subman/switch",
            "/api/gitcred/save",
            "/api/task/defaults",
            "/api/memory/node/save",
            "/api/memory/link/add",
        ] {
            assert_eq!(
                h.post(path, Some(&token), serde_json::json!({})).await,
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        // …including for its OWN workspace: naming a vault it was never
        // granted is exactly what these routes must not let it do.
        let (status, _) = h
            .get(
                &format!(
                    "/api/memory/graph?vault=workspace/secrets&workspace_id={}",
                    h.workspaces[0]
                ),
                Some(&token),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        // Fail-closed: a route the table has never heard of.
        let (status, _) = h.get("/api/brand/new/thing", Some(&token)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    /// Self-update replaces the binaries (or the container) every workspace
    /// shares, so a workspace-scoped capability must not reach any of it —
    /// read routes included, since the run history names other workspaces'
    /// activity. A Global grant is what the ticket requires to pass.
    #[tokio::test]
    async fn update_routes_refuse_a_workspace_grant_and_admit_a_global_one() {
        let h = harness();
        let scoped = h.token(&h.workspaces[0], ApiScope::Workspace);
        let global = h.token(&h.workspaces[0], ApiScope::Global);

        for path in [
            "/api/update/run",
            "/api/update/stage",
            "/api/update/confirm",
            "/api/update/rollback",
        ] {
            assert_eq!(
                h.post(path, Some(&scoped), serde_json::json!({})).await,
                StatusCode::FORBIDDEN,
                "{path}"
            );
            // The Global grant is not refused by the policy layer. The handler
            // is free to reject the empty body on its own terms — that is a
            // different answer than "outside your grant".
            assert_ne!(
                h.post(path, Some(&global), serde_json::json!({})).await,
                StatusCode::FORBIDDEN,
                "{path}"
            );
        }
        for path in [
            "/api/update/status",
            "/api/update/runs",
            "/api/update/output?run=up-1",
        ] {
            let (status, body) = h.get(path, Some(&scoped)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {body}");
            let (status, _) = h.get(path, Some(&global)).await;
            assert_ne!(status, StatusCode::FORBIDDEN, "{path}");
        }
    }

    #[tokio::test]
    async fn a_global_grant_is_never_narrowed() {
        let h = harness();
        let theirs = &h.workspaces[1];
        let token = h.token(&h.workspaces[0], ApiScope::Global);

        for uri in [
            format!("/api/workspace/agents?workspace_id={theirs}"),
            "/api/bridge/info".to_string(),
            "/api/state".to_string(),
        ] {
            let (status, _) = h.get(&uri, Some(&token)).await;
            assert_ne!(status, StatusCode::FORBIDDEN, "{uri}");
        }
        // Installation-wide routes are open to it too (400/500 from the
        // handler is fine — what matters is that policy did not refuse).
        assert_ne!(
            h.post("/api/workspace/create", Some(&token), serde_json::json!({}))
                .await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn state_is_filtered_for_a_scoped_grant_and_whole_for_everyone_else() {
        let h = harness();
        let (mine, theirs) = (h.workspaces[0].clone(), h.workspaces[1].clone());
        let scoped = h.token(&mine, ApiScope::Workspace);

        let (status, body) = h.get("/api/state", Some(&scoped)).await;
        assert_eq!(status, StatusCode::OK);
        let snapshot: Value = serde_json::from_str(&body).unwrap();
        let ids: Vec<&str> = snapshot["workspaces"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|w| w["id"].as_str())
            .collect();
        assert_eq!(ids, vec![mine.as_str()]);
        assert!(snapshot["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["workspace_id"] == Value::String(mine.clone())));
        // Layouts are keyed by tab id; the other workspace's must be gone.
        let tabs: Vec<&str> = snapshot["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["id"].as_str())
            .collect();
        for key in snapshot["layouts"].as_object().unwrap().keys() {
            assert!(tabs.contains(&key.as_str()), "leaked layout {key}");
        }

        // A global grant still sees everything.
        let global = h.token(&mine, ApiScope::Global);
        let (_, body) = h.get("/api/state", Some(&global)).await;
        let snapshot: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(snapshot["workspaces"].as_array().unwrap().len(), 2);
        assert!(body.contains(&theirs));
    }

    #[tokio::test]
    async fn a_revoked_or_forged_capability_is_401_not_a_fallthrough() {
        let h = harness();
        let token = h.token(&h.workspaces[0], ApiScope::Global);
        h.state.api_tokens.revoke(&token);
        let (status, _) = h.get("/api/bridge/info", Some(&token)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        let (status, _) = h.get("/api/bridge/info", Some("aciddog_agt_made-up")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn users_are_unaffected_by_the_policy_layer() {
        let h = harness();
        let theirs = &h.workspaces[1];
        // No agent token: auth is on, so this is a plain 401 from AuthUser —
        // never a 403 from the scope check.
        let (status, _) = h
            .get(
                &format!("/api/workspace/agents?workspace_id={theirs}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn fs_routes_are_confined_to_the_granted_workspace_root() {
        let h = harness();
        let mine = h.state.sessions.workspace_root(&h.workspaces[0]).unwrap();
        let theirs = h.state.sessions.workspace_root(&h.workspaces[1]).unwrap();
        let token = h.token(&h.workspaces[0], ApiScope::Workspace);

        let (status, _) = h
            .get(
                &format!("/api/fs/list?path={}", mine.display()),
                Some(&token),
            )
            .await;
        assert_eq!(status, StatusCode::OK);

        let (status, _) = h
            .get(
                &format!("/api/fs/list?path={}", theirs.display()),
                Some(&token),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        // …and `..` cannot walk out of it either.
        let (status, _) = h
            .get(
                &format!("/api/fs/list?path={}/..", mine.display()),
                Some(&token),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }

    #[tokio::test]
    async fn pane_and_tab_ids_resolve_to_their_workspace() {
        let h = harness();
        let token = h.token(&h.workspaces[0], ApiScope::Workspace);
        let theirs = h
            .state
            .sessions
            .create_tab(&h.workspaces[1], Some("other".into()))
            .unwrap();
        let mine = h
            .state
            .sessions
            .create_tab(&h.workspaces[0], Some("ours".into()))
            .unwrap();

        assert_eq!(
            h.post(
                "/api/tab/rename",
                Some(&token),
                serde_json::json!({"tab_id": theirs, "name": "nope"}),
            )
            .await,
            StatusCode::FORBIDDEN
        );
        assert_ne!(
            h.post(
                "/api/tab/rename",
                Some(&token),
                serde_json::json!({"tab_id": mine, "name": "fine"}),
            )
            .await,
            StatusCode::FORBIDDEN
        );
        // An id that exists nowhere denies rather than defaulting to allow.
        assert_eq!(
            h.post(
                "/api/pane/focus",
                Some(&token),
                serde_json::json!({"pane_id": "p-nonexistent"}),
            )
            .await,
            StatusCode::FORBIDDEN
        );
    }

    #[tokio::test]
    async fn a_pane_cannot_be_moved_into_another_workspaces_tab() {
        let h = harness();
        let token = h.token(&h.workspaces[0], ApiScope::Workspace);
        let tab = h
            .state
            .sessions
            .create_tab(&h.workspaces[0], Some("ours".into()))
            .unwrap();
        // A Files pane: no PTY is spawned, so the test leaves no processes.
        let pane = h
            .state
            .sessions
            .open_pane(crate::sessions::OpenPane {
                tab_id: tab.clone(),
                kind: crate::sessions::PaneKind::Files,
                cwd: None,
                url: None,
                target: None,
                agent: None,
                agent_name: None,
                subman_login: None,
            })
            .unwrap()
            .id;
        let theirs = h
            .state
            .sessions
            .create_tab(&h.workspaces[1], Some("other".into()))
            .unwrap();

        // Both ends inside the grant: allowed.
        assert_ne!(
            h.post(
                "/api/pane/move",
                Some(&token),
                serde_json::json!({"pane_id": pane, "to_tab_id": tab}),
            )
            .await,
            StatusCode::FORBIDDEN
        );
        // Own pane, someone else's destination tab: refused.
        assert_eq!(
            h.post(
                "/api/pane/move",
                Some(&token),
                serde_json::json!({"pane_id": pane, "to_tab_id": theirs}),
            )
            .await,
            StatusCode::FORBIDDEN
        );
    }

    #[test]
    fn denials_name_the_grant_but_never_another_workspace() {
        let body = format!("{:?}", denied("/api/pkg/install", "ws1"));
        assert!(body.contains("outside this agent's grant"), "{body}");
        assert!(body.contains("/api/pkg/install"), "{body}");
        assert!(body.contains("ws1"), "{body}");
    }
}
