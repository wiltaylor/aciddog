//! Draft repo management: hermetic git runner, checkout status,
//! ensure/refresh, reset, and the repo listing handler.

use std::path::Path;
use std::time::Duration;

use axum::extract::State;
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::pkg::{self, PkgError};
use crate::routes::AppState;

use super::{draft_dir, DraftStatus, FAST_TIMEOUT};

/* ------------------------------ git runner ------------------------------- */

/// Hermetic git invocation with explicit env pairs (the pkgcred per-URL
/// credential helpers). Mirrors gitrepo::git_repo's baseline.
pub(super) async fn draft_git(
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
    // Two reasons, not one. This is git itself, so an inherited malformed set
    // takes every draft clone/fetch/push away; and `env` is an
    // independently-built `GIT_CONFIG_*` set (pkgcred's per-URL helpers)
    // landing on whatever the bridge already carries, which is the collision
    // the guard also reports (t-51e53d5a3f64).
    crate::gitcred::guard_command_env(
        &mut cmd,
        &format!("draft git {}", args.first().copied().unwrap_or("")),
        env,
    );
    match tokio::time::timeout(timeout, cmd.output()).await {
        Ok(out) => out.map_err(|e| PkgError::CliFailed {
            bin: GIT.into(),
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

/// The child this module runs. It is a literal in the `Command::new` above,
/// so unlike the shared runner's callers there is nothing to thread through —
/// but the failures still have to say it, because a refused draft `git push`
/// reaching the browser as an aciddog-pkg failure is the exact misdirection
/// #18 exists to end.
const GIT: &str = "git";

/// The draft-git counterpart of `pkg::text_result`, and it defers to
/// `pkg::cli_failure` for the failure so the sanitizing and the shape stay in
/// one place.
pub(super) fn git_text(out: std::process::Output) -> Result<String, PkgError> {
    if !out.status.success() {
        return Err(pkg::cli_failure(pkg::CliRun::new(GIT, out)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/* ------------------------------- core ops -------------------------------- */

pub(super) async fn repo_url(state: &AppState, repo: &str) -> Result<String, PkgError> {
    let out = pkg::run_pkg(&state.cfg, &["repo", "list", "--json"], None, FAST_TIMEOUT).await?;
    let v = pkg::json_result(out)?;
    let row = v["repos"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|r| r["name"].as_str() == Some(repo))
                .cloned()
        })
        .ok_or_else(|| {
            PkgError::InvalidInput(format!(
                "no package repo named '{repo}' — add it from Packages → Build packages"
            ))
        })?;
    // Read-only repos (the container's built-in one) can be installed from
    // but never authored — this resolver is the choke point for every draft
    // operation.
    if row["readonly"].as_bool().unwrap_or(false) {
        return Err(PkgError::InvalidInput(format!(
            "repo '{repo}' is read-only (built into this installation) — its packages cannot \
             be modified"
        )));
    }
    row["url"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| PkgError::InvalidInput(format!("repo '{repo}' has no url")))
}

pub(super) async fn status(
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
pub(super) async fn ensure_and_refresh(
    state: &AppState,
    repo: &str,
) -> Result<DraftStatus, PkgError> {
    let url = repo_url(state, repo).await?;
    let dir = draft_dir(&state.cfg, repo);
    let env = pkg::repo_cred_env(&state.cfg);
    let slow = pkg::slow(&state.cfg);

    if !dir.join(".git").exists() {
        if let Some(parent) = dir.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| PkgError::Internal(format!("create {}: {e}", parent.display())))?;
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
pub(super) async fn reset(state: &AppState, repo: &str) -> Result<DraftStatus, PkgError> {
    let url = repo_url(state, repo).await?;
    let dir = draft_dir(&state.cfg, repo);
    let st = status(&state.cfg, repo, Some(&url)).await;
    if st.cloned && st.url_mismatch {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| PkgError::Internal(format!("remove {}: {e}", dir.display())))?;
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
            // Read-only repos can't be authored — keep them out of the
            // Build-packages surface entirely (they still show up in
            // search/install).
            if r["readonly"].as_bool().unwrap_or(false) {
                continue;
            }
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

#[cfg(test)]
mod tests {
    use aciddog_common::gitconfig;

    use super::*;

    /// Draft git is the bridge running git itself, *and* the one place a
    /// second, independently-built `GIT_CONFIG_*` set (pkgcred's per-URL
    /// helpers) is applied over whatever the bridge inherited — so it is both
    /// halves of t-51e53d5a3f64 in one function. A count that outruns its
    /// pairs must never reach the child: it would cost every draft clone,
    /// fetch and push, with an error naming a config key rather than the
    /// credential machinery.
    #[tokio::test]
    async fn draft_git_repairs_a_truncated_git_config_set() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().to_path_buf();
        // Over-declared count with no pairs behind it: fatal to git as it
        // stands, whatever else the environment holds.
        let env = [(gitconfig::COUNT.to_string(), "20".to_string())];

        let out = draft_git(
            Some(&dir),
            &["init", "-q", "-b", "main"],
            &env,
            FAST_TIMEOUT,
        )
        .await
        .expect("git ran");
        assert!(
            out.status.success(),
            "git refused the repaired set: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let out = draft_git(Some(&dir), &["rev-parse", "--git-dir"], &env, FAST_TIMEOUT)
            .await
            .expect("git ran");
        assert!(
            out.status.success(),
            "git refused the repaired set: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(String::from_utf8_lossy(&out.stdout).contains(".git"));
    }
}
