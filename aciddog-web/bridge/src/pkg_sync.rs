//! Declarative workspace packages. `package` blocks in `workspace.wcl` are
//! desired state; this module converges the workspace's deployed packages to
//! them via `aciddog-pkg sync --scope project`, one invocation per deploy
//! root: the workspace root (declarations without `into`), each targeted
//! repo checkout, and each existing worktree of repos whose declarations
//! have `worktrees = true`.
//!
//! Convergence runs at bridge boot (there is no server-side "workspace open"
//! event — workspaces materialize at boot and creation), inline after every
//! package edit, on the manual sync action, and fire-and-forget when a new
//! worktree is created. A failed sync never rolls back the wcl edit: the
//! declared list is desired state and the failure rides on the workspace's
//! `pkg_sync` status until a later sync converges.

use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::pkg::{self, PkgError};
use crate::routes::AppState;
use crate::sessions::PkgSyncStatus;
use crate::workspace_store::{self, PackageDecl, RepoDef};

fn error_text(e: &PkgError) -> String {
    match e {
        PkgError::InvalidInput(m) | PkgError::Timeout(m) | PkgError::Internal(m) => m.clone(),
        PkgError::NotInstalled(bin) => format!("{bin} is not installed"),
        PkgError::CliFailed { stderr, .. } => stderr.clone(),
        PkgError::Fs(e) => format!("{e:?}"),
    }
}

fn autosync_disabled() -> bool {
    std::env::var("HERDR_WEB_PKG_AUTOSYNC").is_ok_and(|v| v == "0")
}

/// One `aciddog-pkg sync` invocation: a deploy root plus the specs declared
/// for it.
struct SyncGroup {
    dir: PathBuf,
    label: String,
    specs: Vec<String>,
    /// Only when every declaration in the group opts out — git exclusion is
    /// per-invocation in the CLI, and excluding is the safe default.
    no_git_exclude: bool,
}

fn make_group(dir: PathBuf, label: String, decls: &[&PackageDecl]) -> SyncGroup {
    SyncGroup {
        dir,
        label,
        specs: decls.iter().map(|d| d.spec()).collect(),
        no_git_exclude: !decls.is_empty() && decls.iter().all(|d| !d.git_exclude),
    }
}

/// Group declarations by deploy root. Missing repo checkouts are skipped
/// with a warning (declared but not yet cloned) — the next sync after the
/// clone converges them.
fn sync_groups(root: &Path, repos: &[RepoDef], decls: &[PackageDecl]) -> Vec<SyncGroup> {
    let mut groups = Vec::new();
    let root_decls: Vec<&PackageDecl> = decls.iter().filter(|d| d.into.is_none()).collect();
    groups.push(make_group(
        root.to_path_buf(),
        "workspace root".into(),
        &root_decls,
    ));
    // Keep configured repositories in the convergence set even when their
    // final package was just removed or moved to another target. Otherwise
    // the old checkout (and its worktrees) would retain a stale deployment.
    // Declaration targets are included too so a hand-edited/orphaned block
    // can still be cleaned up after its repo definition disappears.
    let repo_names: std::collections::BTreeSet<&str> = repos
        .iter()
        .map(|repo| repo.name.as_str())
        .chain(decls.iter().filter_map(|decl| decl.into.as_deref()))
        .collect();
    for repo in repo_names {
        let repo_dir = root.join(repo);
        if !repo_dir.join(".git").exists() {
            tracing::warn!(repo = %repo, "package sync: repo is not cloned yet; skipping");
            continue;
        }
        let repo_decls: Vec<&PackageDecl> = decls
            .iter()
            .filter(|d| d.into.as_deref() == Some(repo))
            .collect();
        groups.push(make_group(repo_dir.clone(), repo.to_string(), &repo_decls));
        // Every existing worktree converges to the worktree-enabled subset —
        // an empty subset still removes previously deployed packages.
        let wt_decls: Vec<&PackageDecl> =
            repo_decls.iter().filter(|d| d.worktrees).copied().collect();
        if let Ok(entries) = std::fs::read_dir(repo_dir.join(".tree")) {
            for e in entries.flatten() {
                let path = e.path();
                if !path.is_dir() {
                    continue;
                }
                let label = format!(
                    "{repo}/.tree/{}",
                    e.file_name().to_str().unwrap_or_default()
                );
                groups.push(make_group(path, label, &wt_decls));
            }
        }
    }
    groups
}

/// Run the groups under the global pkg lock (one converge at a time; manual
/// actions queue behind the boot reconcile like every other pkg mutation).
async fn run_groups(state: &AppState, groups: &[SyncGroup]) -> Result<String, PkgError> {
    let _lock = state.pkg_lock.lock().await;
    let mut outputs = Vec::new();
    for g in groups {
        // Nothing declared and nothing ever installed here: skip rather than
        // spawn a CLI run that would be a guaranteed no-op.
        if g.specs.is_empty() && !g.dir.join(".aciddog-pkg").is_dir() {
            continue;
        }
        let mut args: Vec<&str> = vec!["sync"];
        args.extend(g.specs.iter().map(String::as_str));
        args.extend(["--scope", "project"]);
        if g.specs.is_empty() {
            args.push("--empty-ok");
        }
        if g.no_git_exclude {
            args.push("--no-git-exclude");
        }
        // sync fetches the package repos — private ones need their creds.
        let env = pkg::repo_cred_env(&state.cfg);
        let out =
            pkg::run_pkg_env(&state.cfg, &args, Some(&g.dir), pkg::slow(&state.cfg), &env).await?;
        let text = pkg::text_result(out)?;
        outputs.push(format!("[{}] {}", g.label, text));
    }
    Ok(outputs.join("\n"))
}

/// Converge one workspace to its declared package list, tracking the outcome
/// on the workspace's `pkg_sync` status.
pub async fn sync_workspace(state: &AppState, workspace_id: &str) -> Result<String, PkgError> {
    let Some(root) = state.sessions.workspace_root(workspace_id) else {
        return Err(PkgError::InvalidInput(format!(
            "unknown workspace {workspace_id}"
        )));
    };
    if !root.join("workspace.wcl").is_file() {
        return Ok(String::new()); // in-memory/fallback workspace: nothing declared
    }
    let ws = {
        let root = root.clone();
        // A blocking task that did not join is the bridge's own failure, not
        // a CLI's — nothing was spawned here (#18).
        tokio::task::spawn_blocking(move || workspace_store::read(&root))
            .await
            .map_err(|e| PkgError::Internal(format!("read workspace.wcl: {e}")))?
            .map_err(|e| PkgError::InvalidInput(format!("{e:#}")))?
    };
    converge(state, workspace_id, &root, &ws).await
}

/// Converge to an **already-parsed** declaration list.
///
/// The add/remove handlers have just written the file and hold its parse, so
/// re-reading it here was the second parse of one edit (#39) — and a racy one:
/// it converges to whatever is on disk *now*, which after a concurrent save is
/// not what this request was answered about.
async fn converge(
    state: &AppState,
    workspace_id: &str,
    root: &Path,
    ws: &workspace_store::StoredWorkspace,
) -> Result<String, PkgError> {
    state
        .sessions
        .set_pkg_sync(workspace_id, PkgSyncStatus::now("syncing", None));
    let groups = sync_groups(root, &ws.repos, &ws.packages);
    let result = run_groups(state, &groups).await;
    match &result {
        Ok(_) => state
            .sessions
            .set_pkg_sync(workspace_id, PkgSyncStatus::now("ok", None)),
        Err(e) => state.sessions.set_pkg_sync(
            workspace_id,
            PkgSyncStatus::now("error", Some(error_text(e))),
        ),
    }
    result
}

/// Boot reconcile: converge every package-declaring workspace once, in a
/// detached task (never blocks startup; failures surface on `pkg_sync`).
/// Kill-switch: HERDR_WEB_PKG_AUTOSYNC=0.
pub fn spawn_boot_reconcile(state: AppState) {
    if autosync_disabled() {
        tracing::info!("workspace package autosync disabled (HERDR_WEB_PKG_AUTOSYNC=0)");
        return;
    }
    tokio::spawn(async move {
        for ws in state.sessions.snapshot().workspaces {
            if ws.packages.is_empty() {
                continue;
            }
            if let Err(e) = sync_workspace(&state, &ws.id).await {
                tracing::warn!(workspace = %ws.id, "boot package sync: {}", error_text(&e));
            }
        }
    });
}

/// Fire-and-forget deploy of a repo's worktree-enabled declarations into a
/// freshly created worktree (worktree create handler, agent spawns, ticket
/// worktrees). Failures log; a later manual sync converges.
pub fn spawn_worktree_sync(state: &AppState, root: &Path, repo: &str, worktree: &Path) {
    if autosync_disabled() {
        return;
    }
    if !root.join("workspace.wcl").is_file() {
        return;
    }
    let state = state.clone();
    let root = root.to_path_buf();
    let repo = repo.to_string();
    let worktree = worktree.to_path_buf();
    tokio::spawn(async move {
        let decls = {
            let root = root.clone();
            match tokio::task::spawn_blocking(move || workspace_store::read(&root)).await {
                Ok(Ok(ws)) => ws.packages,
                _ => return,
            }
        };
        let wt_decls: Vec<&PackageDecl> = decls
            .iter()
            .filter(|d| d.into.as_deref() == Some(repo.as_str()) && d.worktrees)
            .collect();
        if wt_decls.is_empty() {
            return;
        }
        let label = format!(
            "{repo}/{}",
            worktree
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("worktree")
        );
        let group = make_group(worktree, label, &wt_decls);
        if let Err(e) = run_groups(&state, &[group]).await {
            tracing::warn!(repo = %repo, "worktree package sync: {}", error_text(&e));
        }
    });
}

/* ------------------------------- handlers -------------------------------- */

fn require_ws_root(state: &AppState, workspace_id: &str) -> Result<PathBuf, ApiError> {
    let root = state
        .sessions
        .workspace_root(workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {workspace_id}")))?;
    if !root.join("workspace.wcl").is_file() {
        return Err(ApiError::bad_request(
            "this workspace has no workspace.wcl (in-memory workspace)",
        ));
    }
    Ok(root)
}

fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
pub struct PackageAddReq {
    workspace_id: String,
    name: String,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    version: Option<String>,
    #[serde(default)]
    into: Option<String>,
    #[serde(default = "default_true")]
    worktrees: bool,
    #[serde(default = "default_true")]
    git_exclude: bool,
}

/// POST /api/workspace/package/add — declare (or update) a package in
/// workspace.wcl, then converge inline. The wcl edit persists even when the
/// sync fails (desired state; the error rides on `pkg_sync`).
pub async fn package_add_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PackageAddReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.name)?;
    if let Some(repo) = &req.repo {
        pkg::validate_name(repo)?;
    }
    if let Some(into) = &req.into {
        pkg::validate_name(into)?;
    }
    if let Some(version) = &req.version {
        if !workspace_store::valid_version_tag(version) {
            return Err(ApiError::bad_request("invalid version tag"));
        }
    }
    let root = require_ws_root(&state, &req.workspace_id)?;
    let decl = PackageDecl {
        name: req.name,
        repo: req.repo,
        version: req.version,
        into: req.into,
        worktrees: req.worktrees,
        git_exclude: req.git_exclude,
    };
    let (stored, ()) =
        crate::routes::save_defs(&state, &req.workspace_id, "add package", move |ws| {
            workspace_store::upsert_package(ws, decl)
        })
        .await?;
    state
        .sessions
        .publish_workspace_defs(&req.workspace_id, &stored, "packages_changed");
    let output = converge(&state, &req.workspace_id, &root, &stored).await?;
    Ok(Json(json!({ "output": output })))
}

#[derive(Deserialize)]
pub struct PackageRemoveReq {
    workspace_id: String,
    name: String,
}

/// POST /api/workspace/package/remove — drop the declaration and converge
/// (the sync's removal pass undeploys it).
pub async fn package_remove_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PackageRemoveReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.name)?;
    let root = require_ws_root(&state, &req.workspace_id)?;
    let name = req.name.clone();
    let (stored, ()) =
        crate::routes::save_defs(&state, &req.workspace_id, "remove package", move |ws| {
            workspace_store::delete_package(ws, &name)
        })
        .await?;
    state
        .sessions
        .publish_workspace_defs(&req.workspace_id, &stored, "packages_changed");
    let output = converge(&state, &req.workspace_id, &root, &stored).await?;
    Ok(Json(json!({ "output": output })))
}

#[derive(Deserialize)]
pub struct SyncReq {
    workspace_id: String,
}

/// POST /api/workspace/packages/sync — manual convergence.
pub async fn packages_sync_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<SyncReq>,
) -> Result<Json<Value>, ApiError> {
    require_ws_root(&state, &req.workspace_id)?;
    let output = sync_workspace(&state, &req.workspace_id).await?;
    Ok(Json(json!({ "output": output })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn repo(name: &str) -> RepoDef {
        RepoDef {
            name: name.into(),
            url: format!("https://example.com/{name}.git"),
            credential: None,
        }
    }

    fn package(name: &str, into: Option<&str>, worktrees: bool) -> PackageDecl {
        PackageDecl {
            name: name.into(),
            repo: Some("catalog".into()),
            version: None,
            into: into.map(str::to_owned),
            worktrees,
            git_exclude: true,
        }
    }

    #[test]
    fn configured_repos_remain_sync_groups_after_package_moves_to_workspace() {
        let temp = tempfile::tempdir().unwrap();
        let repo_dir = temp.path().join("app");
        std::fs::create_dir_all(repo_dir.join(".git")).unwrap();
        std::fs::create_dir_all(repo_dir.join(".tree/feature")).unwrap();

        let groups = sync_groups(
            temp.path(),
            &[repo("app")],
            &[package("base-settings", None, true)],
        );

        let root = groups
            .iter()
            .find(|group| group.label == "workspace root")
            .unwrap();
        assert_eq!(root.specs, ["catalog/base-settings"]);
        let checkout = groups.iter().find(|group| group.label == "app").unwrap();
        assert!(checkout.specs.is_empty());
        let worktree = groups
            .iter()
            .find(|group| group.label == "app/.tree/feature")
            .unwrap();
        assert!(worktree.specs.is_empty());
    }

    #[test]
    fn repo_packages_flow_to_worktrees_only_when_enabled() {
        let temp = tempfile::tempdir().unwrap();
        let repo_dir = temp.path().join("app");
        std::fs::create_dir_all(repo_dir.join(".git")).unwrap();
        std::fs::create_dir_all(repo_dir.join(".tree/feature")).unwrap();
        let declarations = [
            package("agent-tools", Some("app"), true),
            package("checkout-only", Some("app"), false),
        ];

        let groups = sync_groups(temp.path(), &[repo("app")], &declarations);

        let checkout = groups.iter().find(|group| group.label == "app").unwrap();
        assert_eq!(
            checkout.specs,
            ["catalog/agent-tools", "catalog/checkout-only"]
        );
        let worktree = groups
            .iter()
            .find(|group| group.label == "app/.tree/feature")
            .unwrap();
        assert_eq!(worktree.specs, ["catalog/agent-tools"]);
    }
}
