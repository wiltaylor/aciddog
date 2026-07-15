//! Package authoring drafts: one bridge-managed writable checkout per
//! configured package repo (under `cfg.pkg_drafts_dir`), independent of any
//! workspace. The UI edits files here, scaffolds packages/items through the
//! aciddog-pkg authoring CLI, and "push" publishes the checkout (lint +
//! version bump + tag + push via `package publish`) then fans the update out
//! to every deployed target.
//!
//! Draft file I/O deliberately does NOT ride `/api/fs/*`: `cfg.fs_root` may
//! exclude the drafts dir (it falls back to workspaces_dir when that lives
//! outside $HOME). The draft endpoints confine to the draft checkout itself.
//!
//! Git credentials come from the per-repo pkgcred assignments
//! (`pkgcred::env_for_all` — per-URL helpers via GIT_CONFIG_* env), the same
//! path every aciddog-pkg child uses; git ≥ 2.31 reads them for the bridge's
//! own git invocations too.
//!
//! Locking: per-draft mutations serialize on `state.git_locks.repo(draft)`;
//! CLI steps additionally take `pkg_lock` (always draft-lock first), and
//! `pkg_lock` is NEVER held across `pkg_sync::sync_workspace` (it locks
//! internally — a tokio Mutex is not reentrant).

use std::path::{Path, PathBuf};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::files;
use crate::pkg::{self, PkgError};
use crate::routes::AppState;

const FAST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone, Serialize, Default)]
pub struct DraftStatus {
    pub cloned: bool,
    pub dirty: bool,
    pub ahead: u32,
    pub behind: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    pub url_mismatch: bool,
    pub path: String,
}

/* ------------------------------ git runner ------------------------------- */

/// Hermetic git invocation with explicit env pairs (the pkgcred per-URL
/// credential helpers). Mirrors gitrepo::git_repo's baseline.
async fn draft_git(
    cwd: Option<&Path>,
    args: &[&str],
    env: &[(String, String)],
    timeout: Duration,
) -> Result<std::process::Output, PkgError> {
    let mut cmd = tokio::process::Command::new("git");
    if let Some(dir) = cwd {
        cmd.arg("-C").arg(dir);
    }
    cmd.args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env_remove("GIT_ASKPASS")
        .env_remove("SSH_ASKPASS")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    for (k, v) in env {
        cmd.env(k, v);
    }
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(out) => out.map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: e.to_string(),
        }),
        Err(_) => Err(PkgError::Timeout(format!(
            "git {} timed out after {}s",
            args.first().unwrap_or(&""),
            timeout.as_secs()
        ))),
    }
}

fn git_text(out: std::process::Output) -> Result<String, PkgError> {
    if !out.status.success() {
        return Err(PkgError::CliFailed {
            status: out.status.code(),
            stderr: pkg::sanitize_cli_output(if out.stderr.is_empty() {
                &out.stdout
            } else {
                &out.stderr
            }),
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/* ------------------------------- core ops -------------------------------- */

fn draft_dir(cfg: &crate::config::Config, repo: &str) -> PathBuf {
    // `repo` passed validate_name (kebab-case) — safe as a path segment.
    cfg.pkg_drafts_dir.join(repo)
}

/// The configured URL of a package repo (from `repo list --json`).
async fn repo_url(state: &AppState, repo: &str) -> Result<String, PkgError> {
    let out = pkg::run_pkg(&state.cfg, &["repo", "list", "--json"], None, FAST_TIMEOUT).await?;
    let v = pkg::json_result(out)?;
    v["repos"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["name"].as_str() == Some(repo))
                .and_then(|r| r["url"].as_str().map(str::to_owned))
        })
        .ok_or_else(|| {
            PkgError::InvalidInput(format!(
                "no package repo named '{repo}' — see Settings → Repositories"
            ))
        })
}

async fn status(
    cfg: &crate::config::Config,
    repo: &str,
    expected_url: Option<&str>,
) -> DraftStatus {
    let dir = draft_dir(cfg, repo);
    let mut st = DraftStatus {
        path: dir.display().to_string(),
        ..Default::default()
    };
    if !dir.join(".git").exists() {
        return st;
    }
    st.cloned = true;
    if let Ok(out) = draft_git(Some(&dir), &["status", "--porcelain"], &[], FAST_TIMEOUT).await {
        st.dirty = !out.stdout.is_empty();
    }
    if let Some(expected) = expected_url {
        if let Ok(out) = draft_git(
            Some(&dir),
            &["remote", "get-url", "origin"],
            &[],
            FAST_TIMEOUT,
        )
        .await
        {
            let actual = String::from_utf8_lossy(&out.stdout).trim().to_string();
            st.url_mismatch = out.status.success() && actual != expected;
        }
    }
    if let Ok(out) = draft_git(
        Some(&dir),
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        &[],
        FAST_TIMEOUT,
    )
    .await
    {
        if out.status.success() {
            let sym = String::from_utf8_lossy(&out.stdout).trim().to_string();
            st.branch = sym.strip_prefix("origin/").map(str::to_owned);
        }
    }
    if let Some(branch) = st.branch.clone() {
        if let Ok(out) = draft_git(
            Some(&dir),
            &[
                "rev-list",
                "--left-right",
                "--count",
                &format!("HEAD...origin/{branch}"),
            ],
            &[],
            FAST_TIMEOUT,
        )
        .await
        {
            if out.status.success() {
                let text = String::from_utf8_lossy(&out.stdout);
                let mut parts = text.split_whitespace();
                st.ahead = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                st.behind = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
            }
        }
    }
    st
}

/// Clone-if-missing, then refresh: fetch, and fast-forward when the tree is
/// clean with nothing local. Caller holds the draft lock.
async fn ensure_and_refresh(state: &AppState, repo: &str) -> Result<DraftStatus, PkgError> {
    let url = repo_url(state, repo).await?;
    let dir = draft_dir(&state.cfg, repo);
    let env = pkg::repo_cred_env(&state.cfg);
    let slow = pkg::slow(&state.cfg);

    if !dir.join(".git").exists() {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent).map_err(|e| PkgError::CliFailed {
                status: None,
                stderr: format!("create {}: {e}", parent.display()),
            })?;
        }
        let out = draft_git(
            None,
            &["clone", "--", &url, &dir.display().to_string()],
            &env,
            slow,
        )
        .await?;
        git_text(out)?;
    }
    let _ = draft_git(
        Some(&dir),
        &["remote", "set-head", "origin", "--auto"],
        &env,
        FAST_TIMEOUT,
    )
    .await;
    let out = draft_git(
        Some(&dir),
        &["fetch", "--tags", "--force", "origin"],
        &env,
        slow,
    )
    .await?;
    git_text(out)?;

    let st = status(&state.cfg, repo, Some(&url)).await;
    if st.cloned && !st.dirty && st.ahead == 0 && !st.url_mismatch {
        if let Some(branch) = &st.branch {
            let _ = draft_git(
                Some(&dir),
                &["merge", "--ff-only", &format!("origin/{branch}")],
                &[],
                FAST_TIMEOUT,
            )
            .await;
        }
    }
    Ok(status(&state.cfg, repo, Some(&url)).await)
}

/// Discard every local change (and re-clone on an origin-URL mismatch).
/// Caller holds the draft lock.
async fn reset(state: &AppState, repo: &str) -> Result<DraftStatus, PkgError> {
    let url = repo_url(state, repo).await?;
    let dir = draft_dir(&state.cfg, repo);
    let st = status(&state.cfg, repo, Some(&url)).await;
    if st.cloned && st.url_mismatch {
        std::fs::remove_dir_all(&dir).map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: format!("remove {}: {e}", dir.display()),
        })?;
        return ensure_and_refresh(state, repo).await;
    }
    if !st.cloned {
        return ensure_and_refresh(state, repo).await;
    }
    let env = pkg::repo_cred_env(&state.cfg);
    let out = draft_git(
        Some(&dir),
        &["fetch", "--tags", "--force", "origin"],
        &env,
        pkg::slow(&state.cfg),
    )
    .await?;
    git_text(out)?;
    if let Some(branch) = &st.branch {
        let out = draft_git(
            Some(&dir),
            &["reset", "--hard", &format!("origin/{branch}")],
            &[],
            FAST_TIMEOUT,
        )
        .await?;
        git_text(out)?;
    }
    let out = draft_git(Some(&dir), &["clean", "-fd"], &[], FAST_TIMEOUT).await?;
    git_text(out)?;
    Ok(status(&state.cfg, repo, Some(&url)).await)
}

/// Structural confinement for draft-relative paths: relative, lexically
/// clean, never inside .git. Returns the absolute path under the draft.
fn resolve_draft_rel(draft: &Path, rel: &str) -> Result<PathBuf, PkgError> {
    if rel.is_empty() || rel.len() > 1024 {
        return Err(PkgError::InvalidInput("empty or oversized path".into()));
    }
    let p = Path::new(rel);
    if p.is_absolute()
        || p.components()
            .any(|c| !matches!(c, std::path::Component::Normal(seg) if seg != ".git"))
    {
        return Err(PkgError::InvalidInput(format!(
            "invalid draft path '{rel}' (must be relative, no '..', not .git)"
        )));
    }
    Ok(draft.join(p))
}

/* -------------------------------- handlers ------------------------------- */

/// GET /api/pkg/draft/repos — configured repos joined with credential
/// assignments and draft checkout status.
pub async fn repos_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let out = pkg::run_pkg(&state.cfg, &["repo", "list", "--json"], None, FAST_TIMEOUT).await?;
    let v = pkg::json_result(out)?;
    let assigned = crate::pkgcred::assignments(&state.cfg.gitcred_dir);
    let mut rows = Vec::new();
    if let Some(repos) = v["repos"].as_array() {
        for r in repos {
            let name = r["name"].as_str().unwrap_or_default().to_string();
            let url = r["url"].as_str().unwrap_or_default().to_string();
            let credential = assigned
                .iter()
                .find(|a| a.name == name)
                .map(|a| a.credential.clone());
            let draft = status(&state.cfg, &name, Some(&url)).await;
            rows.push(json!({
                "name": name, "url": url, "credential": credential, "draft": draft,
            }));
        }
    }
    Ok(Json(json!({ "repos": rows })))
}

#[derive(Deserialize)]
pub struct RepoReq {
    repo: String,
}

/// POST /api/pkg/draft/ensure — clone if missing + refresh.
pub async fn ensure_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RepoReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    let dir = draft_dir(&state.cfg, &req.repo);
    let lock = state.git_locks.repo(&dir);
    let _lock = lock.lock().await;
    let st = ensure_and_refresh(&state, &req.repo).await?;
    Ok(Json(json!({ "status": st })))
}

/// POST /api/pkg/draft/reset — discard local edits.
pub async fn reset_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RepoReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    let dir = draft_dir(&state.cfg, &req.repo);
    let lock = state.git_locks.repo(&dir);
    let _lock = lock.lock().await;
    let st = reset(&state, &req.repo).await?;
    Ok(Json(json!({ "status": st })))
}

#[derive(Deserialize)]
pub struct TreeQ {
    repo: String,
}

/// GET /api/pkg/draft/tree?repo= — the checkout's full authoring tree
/// (aciddog-pkg repo inspect) plus its absolute root and status.
pub async fn tree_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<TreeQ>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&q.repo)?;
    let url = repo_url(&state, &q.repo).await?;
    let dir = draft_dir(&state.cfg, &q.repo);
    if !dir.join(".git").exists() {
        return Err(PkgError::InvalidInput(format!(
            "draft for '{}' is not prepared yet — call ensure first",
            q.repo
        ))
        .into());
    }
    let out = pkg::run_pkg(
        &state.cfg,
        &["repo", "inspect", &dir.display().to_string(), "--json"],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    let mut v = pkg::json_result(out)?;
    v["root"] = json!(dir.display().to_string());
    v["status"] =
        serde_json::to_value(status(&state.cfg, &q.repo, Some(&url)).await).unwrap_or(Value::Null);
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct FileQ {
    repo: String,
    path: String,
}

/// GET /api/pkg/draft/file?repo=&path= — read a file inside the draft.
pub async fn file_get_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<FileQ>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&q.repo)?;
    let draft = draft_dir(&state.cfg, &q.repo);
    let abs = resolve_draft_rel(&draft, &q.path)?;
    let v = files::read_file(&draft, &abs.display().to_string())
        .await
        .map_err(PkgError::Fs)?;
    Ok(Json(v))
}

#[derive(Deserialize)]
pub struct FileWriteReq {
    repo: String,
    path: String,
    content: String,
}

/// POST /api/pkg/draft/file — write (create or overwrite) a file inside the
/// draft. Saving a manifest also lints it; a lint failure never fails the
/// save (the user is mid-edit), it rides back as `lint.error`.
pub async fn file_write_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<FileWriteReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    let draft = draft_dir(&state.cfg, &req.repo);
    if !draft.join(".git").exists() {
        return Err(PkgError::InvalidInput("draft is not prepared".into()).into());
    }
    let abs = resolve_draft_rel(&draft, &req.path)?;
    files::write_file(&draft, &abs.display().to_string(), req.content)
        .await
        .map_err(PkgError::Fs)?;

    let lint = match abs.file_name().and_then(|n| n.to_str()) {
        Some("package.wcl") => {
            let pkg_dir = abs.parent().unwrap_or(&draft).display().to_string();
            let out = pkg::run_pkg(
                &state.cfg,
                &["package", "lint", &pkg_dir],
                None,
                FAST_TIMEOUT,
            )
            .await?;
            Some(match pkg::text_result(out) {
                Ok(_) => json!({ "ok": true }),
                Err(PkgError::CliFailed { stderr, .. }) => {
                    json!({ "ok": false, "error": stderr })
                }
                Err(e) => return Err(e.into()),
            })
        }
        Some("repo.wcl") => {
            let out = pkg::run_pkg(
                &state.cfg,
                &["repo", "inspect", &draft.display().to_string(), "--json"],
                None,
                FAST_TIMEOUT,
            )
            .await?;
            Some(match pkg::json_result(out) {
                Ok(_) => json!({ "ok": true }),
                Err(PkgError::CliFailed { stderr, .. }) => {
                    json!({ "ok": false, "error": stderr })
                }
                Err(e) => return Err(e.into()),
            })
        }
        _ => None,
    };
    Ok(Json(json!({ "path": req.path, "lint": lint })))
}

/// POST /api/pkg/draft/delete — remove a file or directory inside the draft
/// (the escape hatch for mis-scaffolded items; manifest blocks are edited by
/// hand). Symlinks are removed, never followed.
pub async fn delete_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<FileQ>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    let draft = draft_dir(&state.cfg, &req.repo);
    let abs = resolve_draft_rel(&draft, &req.path)?;
    let meta = std::fs::symlink_metadata(&abs)
        .map_err(|_| PkgError::InvalidInput(format!("no such path '{}'", req.path)))?;
    let result = if meta.file_type().is_dir() {
        std::fs::remove_dir_all(&abs)
    } else {
        std::fs::remove_file(&abs)
    };
    result.map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("delete {}: {e}", req.path),
    })?;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize)]
pub struct PackageNewReq {
    repo: String,
    name: String,
}

/// POST /api/pkg/draft/package/new — scaffold + register a package.
pub async fn package_new_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PackageNewReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    pkg::validate_name(&req.name)?;
    let dir = draft_dir(&state.cfg, &req.repo);
    if !dir.join(".git").exists() {
        return Err(PkgError::InvalidInput("draft is not prepared".into()).into());
    }
    let lock = state.git_locks.repo(&dir);
    let _lock = lock.lock().await;
    let out = pkg::run_pkg(
        &state.cfg,
        &[
            "repo",
            "add-package",
            &req.name,
            "--dir",
            &dir.display().to_string(),
        ],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    Ok(Json(json!({ "output": pkg::text_result(out)? })))
}

pub const ITEM_KINDS: &[&str] = &["skill", "agent", "command", "hook", "settings"];
/// Keep in sync with aciddog-pkg's authoring::HOOK_EVENTS / model/load.rs.
pub const HOOK_EVENTS: &[&str] = &[
    "stop",
    "user_prompt",
    "pre_tool",
    "post_tool",
    "session_start",
    "notification",
];
/// Keep in sync with aciddog-pkg's authoring::SETTINGS_SCOPES.
pub const SETTINGS_SCOPES: &[&str] = &["any", "user", "project", "sub"];

#[derive(Deserialize)]
pub struct ItemAddReq {
    repo: String,
    package: String,
    kind: String,
    /// Item name; for settings: the target harness.
    name: String,
    #[serde(default)]
    event: Option<String>,
    /// Settings only: any | user | project | sub.
    #[serde(default)]
    scope: Option<String>,
}

/// POST /api/pkg/draft/item/add — scaffold an item into a package.
pub async fn item_add_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ItemAddReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    pkg::validate_name(&req.package)?;
    pkg::validate_name(&req.name)?;
    if !ITEM_KINDS.contains(&req.kind.as_str()) {
        return Err(PkgError::InvalidInput(format!(
            "unknown item kind '{}' ({})",
            req.kind,
            ITEM_KINDS.join(" | ")
        ))
        .into());
    }
    let event = req.event.as_deref().unwrap_or("stop");
    if !HOOK_EVENTS.contains(&event) {
        return Err(PkgError::InvalidInput(format!(
            "unknown hook event '{event}' ({})",
            HOOK_EVENTS.join(" | ")
        ))
        .into());
    }
    let scope = req.scope.as_deref().unwrap_or("any");
    if !SETTINGS_SCOPES.contains(&scope) {
        return Err(PkgError::InvalidInput(format!(
            "unknown settings scope '{scope}' ({})",
            SETTINGS_SCOPES.join(" | ")
        ))
        .into());
    }
    if req.kind == "settings" && !crate::sessions::HARNESSES.contains(&req.name.as_str()) {
        return Err(PkgError::InvalidInput(format!(
            "settings items are named after a harness (expected one of: {})",
            crate::sessions::HARNESSES.join(", ")
        ))
        .into());
    }
    let dir = draft_dir(&state.cfg, &req.repo);
    if !dir.join(".git").exists() {
        return Err(PkgError::InvalidInput("draft is not prepared".into()).into());
    }
    let lock = state.git_locks.repo(&dir);
    let _lock = lock.lock().await;

    // Resolve the package's directory from the checkout's repo.wcl.
    let out = pkg::run_pkg(
        &state.cfg,
        &["repo", "inspect", &dir.display().to_string(), "--json"],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    let tree = pkg::json_result(out)?;
    let rel = tree["packages"]
        .as_array()
        .and_then(|ps| {
            ps.iter()
                .find(|p| p["name"].as_str() == Some(req.package.as_str()))
                .and_then(|p| p["path"].as_str().map(str::to_owned))
        })
        .ok_or_else(|| {
            PkgError::InvalidInput(format!(
                "no package '{}' in repo '{}'",
                req.package, req.repo
            ))
        })?;
    let pkg_dir = resolve_draft_rel(&dir, rel.trim_start_matches("./"))?;

    let out = pkg::run_pkg(
        &state.cfg,
        &[
            "package",
            "add",
            &req.kind,
            &req.name,
            "--dir",
            &pkg_dir.display().to_string(),
            "--scope",
            scope,
            "--event",
            event,
        ],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    Ok(Json(json!({ "output": pkg::text_result(out)? })))
}

/* --------------------------------- push ---------------------------------- */

#[derive(Deserialize)]
pub struct PushReq {
    repo: String,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    bump: Option<String>,
}

/// POST /api/pkg/draft/push — publish the draft (lint, bump+tag when the
/// repo is tagged, commit, push) and fan the update out to every deployed
/// target. Update failures never fail the push (the commit is already
/// upstream); they report as per-target rows.
pub async fn push_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PushReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    let bump = req.bump.as_deref().unwrap_or("patch");
    if !["patch", "minor", "major", "none"].contains(&bump) {
        return Err(PkgError::InvalidInput(format!("invalid bump '{bump}'")).into());
    }
    let message = match req.message.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(m) => {
            if m.len() > 500 || m.chars().any(|c| c.is_control() && c != '\n') {
                return Err(PkgError::InvalidInput(
                    "commit message: max 500 chars, no control characters".into(),
                )
                .into());
            }
            Some(m.to_string())
        }
    };

    let url = repo_url(&state, &req.repo).await?;
    let dir = draft_dir(&state.cfg, &req.repo);
    let draft_lock = state.git_locks.repo(&dir);
    let _draft = draft_lock.lock().await;

    // Refresh first so behind-ness is judged against the real upstream.
    ensure_and_refresh(&state, &req.repo).await?;
    let st = status(&state.cfg, &req.repo, Some(&url)).await;
    if st.url_mismatch {
        return Err(PkgError::InvalidInput(
            "the draft's origin no longer matches the configured repo URL — reset the draft".into(),
        )
        .into());
    }
    if st.behind > 0 {
        return Err(PkgError::InvalidInput(format!(
            "upstream moved ({} new commit(s)) while the draft has local changes — \
             reset the draft or reconcile it manually; there is no merge flow yet",
            st.behind
        ))
        .into());
    }
    if !st.dirty && st.ahead == 0 {
        return Err(
            PkgError::InvalidInput("nothing to publish — the draft is clean".into()).into(),
        );
    }

    let env = pkg::repo_cred_env(&state.cfg);
    let slow = pkg::slow(&state.cfg);

    // Publish (or, for a clean-but-ahead draft left by an earlier failed
    // push, just push the pending commits).
    let published: Value = if st.dirty {
        let _pkg = state.pkg_lock.lock().await;
        let dir_str = dir.display().to_string();
        let mut args = vec![
            "package", "publish", "--dir", &dir_str, "--json", "--bump", bump,
        ];
        if let Some(m) = &message {
            args.extend(["--message", m]);
        }
        let out = pkg::run_pkg_env(&state.cfg, &args, None, slow, &env).await?;
        pkg::json_result(out)?
    } else {
        let out = draft_git(
            Some(&dir),
            &["push", "--follow-tags", "origin", "HEAD"],
            &env,
            slow,
        )
        .await?;
        git_text(out)?;
        json!({ "repo": req.repo, "branch": st.branch, "sha": null, "tag": null,
                "packages": [], "repo_manifest_changed": false,
                "note": "re-pushed pending commits" })
    };

    // Make the new revision resolvable, then fan out. Fan-out targets every
    // installed package whose lockfile says it came from this repo — update
    // is idempotent, untouched packages report "up to date".
    let mut updates: Vec<Value> = Vec::new();
    {
        let _pkg = state.pkg_lock.lock().await;
        let out = pkg::run_pkg_env(&state.cfg, &["repo", "refresh"], None, slow, &env).await;
        match out.and_then(pkg::text_result) {
            Ok(_) => {}
            Err(e) => updates.push(json!({
                "target": "repo refresh", "status": "error", "detail": err_text(&e),
            })),
        }

        // Global (user) scope.
        update_target(
            &state,
            &req.repo,
            &["--scope", "user"],
            None,
            &mut updates,
            "global",
        )
        .await;

        // Subscription pairs.
        if let Ok(out) =
            pkg::run_pkg(&state.cfg, &["sub", "list", "--json"], None, FAST_TIMEOUT).await
        {
            if let Ok(v) = pkg::json_result(out) {
                let pairs: Vec<(String, String)> = v["pairs"]
                    .as_array()
                    .map(|rows| {
                        rows.iter()
                            .filter_map(|p| {
                                Some((
                                    p["harness"].as_str()?.to_string(),
                                    p["account"].as_str()?.to_string(),
                                ))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                for (h, a) in pairs {
                    update_target(
                        &state,
                        &req.repo,
                        &["--scope", "sub", "--harness", &h, "--account", &a],
                        None,
                        &mut updates,
                        &format!("subscription {h}/{a}"),
                    )
                    .await;
                }
            }
        }
    } // pkg_lock dropped — sync_workspace locks internally.

    for ws in state.sessions.snapshot().workspaces {
        if !ws.packages.is_empty() {
            // Declarative workspaces converge whole (root, into-repos and
            // worktrees included).
            let (status_str, detail) = match crate::pkg_sync::sync_workspace(&state, &ws.id).await {
                Ok(out) => ("ok", out),
                Err(e) => ("error", err_text(&e)),
            };
            updates.push(json!({
                "target": format!("workspace {}", ws.name),
                "status": status_str, "detail": detail,
            }));
            continue;
        }
        // Imperative project installs at the workspace root and repo
        // checkouts (worktree-level imperative installs are out of scope).
        let root = PathBuf::from(&ws.root);
        let mut dirs = vec![root.clone()];
        dirs.extend(ws.repos.iter().map(|r| root.join(&r.name)));
        for d in dirs {
            if !d.join(".aciddog-pkg/project.lock.wcl").is_file() {
                continue;
            }
            let _pkg = state.pkg_lock.lock().await;
            update_target(
                &state,
                &req.repo,
                &["--scope", "project"],
                Some(&d),
                &mut updates,
                &format!("workspace {} ({})", ws.name, d.display()),
            )
            .await;
        }
    }

    Ok(Json(json!({ "published": published, "updates": updates })))
}

fn err_text(e: &PkgError) -> String {
    match e {
        PkgError::InvalidInput(m) | PkgError::Timeout(m) => m.clone(),
        PkgError::NotInstalled(b) => format!("{b} is not installed"),
        PkgError::CliFailed { stderr, .. } => stderr.clone(),
        PkgError::Fs(e) => format!("{e:?}"),
    }
}

/// Update every package at one target whose lockfile attributes it to
/// `repo`. Caller holds pkg_lock. Targets without matching packages are
/// omitted from the report.
async fn update_target(
    state: &AppState,
    repo: &str,
    scope_args: &[&str],
    cwd: Option<&Path>,
    updates: &mut Vec<Value>,
    label: &str,
) {
    let mut list_args = vec!["list", "--json"];
    list_args.extend_from_slice(scope_args);
    let names: Vec<String> = match pkg::run_pkg(&state.cfg, &list_args, cwd, FAST_TIMEOUT)
        .await
        .and_then(pkg::json_result)
    {
        Ok(v) => v["packages"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .filter(|r| r["repo"].as_str() == Some(repo))
                    .filter_map(|r| r["name"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default(),
        Err(e) => {
            updates.push(json!({
                "target": label, "status": "error",
                "detail": format!("list failed: {}", err_text(&e)),
            }));
            return;
        }
    };
    if names.is_empty() {
        return;
    }
    let mut args = vec!["update".to_string()];
    args.extend(names.iter().cloned());
    args.extend(scope_args.iter().map(|s| s.to_string()));
    let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let env = pkg::repo_cred_env(&state.cfg);
    let result = pkg::run_pkg_env(&state.cfg, &arg_refs, cwd, pkg::slow(&state.cfg), &env)
        .await
        .and_then(pkg::text_result);
    match result {
        Ok(out) => updates.push(json!({ "target": label, "status": "ok", "detail": out })),
        Err(e) => updates.push(json!({
            "target": label, "status": "error", "detail": err_text(&e),
        })),
    }
}

/* --------------------------------- tests --------------------------------- */

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_paths_are_structurally_confined() {
        let draft = Path::new("/drafts/core");
        assert!(resolve_draft_rel(draft, "packages/x/SKILL.md").is_ok());
        assert!(resolve_draft_rel(draft, "repo.wcl").is_ok());
        assert!(resolve_draft_rel(draft, "").is_err());
        assert!(resolve_draft_rel(draft, "/etc/passwd").is_err());
        assert!(resolve_draft_rel(draft, "../escape").is_err());
        assert!(resolve_draft_rel(draft, "a/../../b").is_err());
        assert!(resolve_draft_rel(draft, "./x").is_err());
        assert!(resolve_draft_rel(draft, ".git/config").is_err());
        assert!(resolve_draft_rel(draft, "a/.git/hooks").is_err());
        assert!(resolve_draft_rel(draft, &"x".repeat(2000)).is_err());
    }
}
