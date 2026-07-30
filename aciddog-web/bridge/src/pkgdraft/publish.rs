//! Publish/push: the push handler with its deployed-target fan-out, plus
//! GitHub owner listing and remote repo connect/create.

use std::path::{Path, PathBuf};

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::git::{Git, Op};
use crate::pkg::{self, PkgError};
use crate::routes::AppState;

use super::items::wcl_string;
use super::repo::{draft_cred, ensure_and_refresh, repo_url, status};
use super::{draft_dir, err_text, FAST_TIMEOUT};

fn candidate_credential_env(
    state: &AppState,
    url: &str,
    credential: Option<&str>,
) -> Result<Vec<(String, String)>, PkgError> {
    let Some(credential) = credential.filter(|s| !s.trim().is_empty()) else {
        return Ok(pkg::repo_cred_env(&state.cfg));
    };
    pkg::validate_name(credential)?;
    crate::gitcred::load(&state.cfg.gitcred_dir, credential)
        .map_err(|e| PkgError::InvalidInput(format!("credential: {e:?}")))?;
    let mut pairs: Vec<(String, String)> = crate::pkgcred::assignments(&state.cfg.gitcred_dir)
        .into_iter()
        .map(|a| (a.url, a.credential))
        .collect();
    pairs.push((url.to_string(), credential.to_string()));
    Ok(crate::pkgcred::git_env(&state.cfg.gitcred_dir, &pairs))
}

async fn github_json(request: reqwest::RequestBuilder) -> Result<serde_json::Value, PkgError> {
    let response = request
        .send()
        .await
        .map_err(|e| PkgError::InvalidInput(format!("GitHub request failed: {e}")))?;
    let status = response.status();
    let value: Value = response.json().await.map_err(|e| {
        PkgError::InvalidInput(format!("GitHub returned an unreadable response: {e}"))
    })?;
    if !status.is_success() {
        let message = value["message"].as_str().unwrap_or("request rejected");
        return Err(PkgError::InvalidInput(format!(
            "GitHub {}: {message}",
            status.as_u16()
        )));
    }
    Ok(value)
}

/// Unauthenticated client scaffold; callers add the token per request via
/// `bearer_auth` so it never sits in default headers or logs.
fn github_client() -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static("application/vnd.github+json"),
    );
    headers.insert(
        reqwest::header::HeaderName::from_static("x-github-api-version"),
        reqwest::header::HeaderValue::from_static("2022-11-28"),
    );
    reqwest::Client::builder()
        .default_headers(headers)
        .user_agent("aciddog-web")
        .build()
        .expect("static GitHub client configuration")
}

/// Resolve a stored github_token credential to its secret. The token is only
/// ever used server-side for api.github.com calls — it never reaches a
/// response body or log line.
fn github_token_for(state: &AppState, credential: &str) -> Result<String, PkgError> {
    pkg::validate_name(credential)?;
    let cred = crate::gitcred::load(&state.cfg.gitcred_dir, credential)
        .map_err(|e| PkgError::InvalidInput(format!("credential: {e:?}")))?;
    if cred.kind != crate::gitcred::CredKind::GithubToken {
        return Err(PkgError::InvalidInput(
            "a GitHub token credential is required".into(),
        ));
    }
    cred.secret()
        .map_err(|e| PkgError::InvalidInput(format!("credential: {e:?}")))
}

#[derive(Deserialize)]
pub struct GithubOwnersQ {
    credential: String,
}

/// GET /api/pkg/draft/github/owners — user + organisations available to a
/// stored GitHub token. Secret material never leaves the bridge.
pub async fn github_owners_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<GithubOwnersQ>,
) -> Result<Json<Value>, ApiError> {
    let token = github_token_for(&state, &q.credential)?;
    let client = github_client();
    let user = github_json(
        client
            .get("https://api.github.com/user")
            .bearer_auth(&token),
    )
    .await?;
    let login = user["login"]
        .as_str()
        .ok_or_else(|| PkgError::InvalidInput("GitHub user response has no login".into()))?;
    let orgs = github_json(
        client
            .get("https://api.github.com/user/orgs?per_page=100")
            .bearer_auth(&token),
    )
    .await?;
    let mut owners = vec![json!({ "login": login, "kind": "user" })];
    if let Some(rows) = orgs.as_array() {
        owners.extend(rows.iter().filter_map(|row| {
            row["login"]
                .as_str()
                .map(|login| json!({ "login": login, "kind": "organization" }))
        }));
    }
    Ok(Json(json!({ "owners": owners })))
}

#[derive(Deserialize)]
pub struct GithubReposQ {
    credential: String,
    /// Optional case-insensitive substring filter on full_name.
    #[serde(default)]
    q: String,
}

/// GET /api/pkg/draft/github/repos — repositories the stored token can see
/// (owned + collaborator + org), newest-updated first, so an existing package
/// repo can be picked instead of typing its URL. Paged fetch capped at 300
/// rows (the UI filters further); the token never leaves the bridge.
pub async fn github_repos_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<GithubReposQ>,
) -> Result<Json<Value>, ApiError> {
    let token = github_token_for(&state, &q.credential)?;
    let client = github_client();
    let filter = q.q.trim().to_lowercase();
    let mut rows = Vec::new();
    for page in 1..=3 {
        let batch = github_json(
            client
                .get(format!(
                    "https://api.github.com/user/repos?per_page=100&sort=updated&page={page}"
                ))
                .bearer_auth(&token),
        )
        .await?;
        let Some(list) = batch.as_array() else { break };
        for repo in list {
            let Some(full) = repo["full_name"].as_str() else {
                continue;
            };
            if !filter.is_empty() && !full.to_lowercase().contains(&filter) {
                continue;
            }
            rows.push(json!({
                "full_name": full,
                "name": repo["name"],
                "private": repo["private"],
                "description": repo["description"],
                "clone_url": repo["clone_url"],
                "updated_at": repo["updated_at"],
            }));
        }
        if list.len() < 100 {
            break;
        }
    }
    Ok(Json(json!({ "repos": rows })))
}

#[derive(Deserialize)]
pub struct RepoConnectReq {
    /// connect | github
    mode: String,
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    owner: Option<String>,
    #[serde(default)]
    private: Option<bool>,
    #[serde(default)]
    credential: Option<String>,
}

async fn prepare_and_register_repo(
    state: &AppState,
    name: &str,
    description: &str,
    url: &str,
    credential: Option<&str>,
) -> Result<Value, PkgError> {
    let url = pkg::parse_repo_url(url, &state.cfg.fs_root)?;
    let dir = draft_dir(&state.cfg, name);
    if dir.exists() {
        return Err(PkgError::InvalidInput(format!(
            "a local authoring checkout already exists for '{name}'"
        )));
    }
    let parent = dir.parent().ok_or_else(|| {
        PkgError::Internal(format!("draft path has no parent: {}", dir.display()))
    })?;
    std::fs::create_dir_all(parent)
        .map_err(|e| PkgError::Internal(format!("create {}: {e}", parent.display())))?;
    let env = candidate_credential_env(state, &url, credential)?;
    let cred = draft_cred(&env);
    // The clone's handle is the parent — the checkout does not exist yet.
    if let Err(e) = Git::at(parent)
        .cred(cred)
        .timeout(pkg::slow(&state.cfg))
        .run(Op::Clone {
            url: &url,
            into: &dir.display().to_string(),
        })
        .await
    {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e.into());
    }

    let git = Git::at(&dir);
    let mut initialized = false;
    if !dir.join("repo.wcl").is_file() {
        // A question, not a failure: a HEAD that resolves means the clone
        // brought commits, and a non-empty repo with no repo.wcl is somebody
        // else's repository. `probe` is what keeps that "no" out of the
        // classified path.
        if git.probe(Op::RefExists("HEAD")).await? {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(PkgError::InvalidInput(
                "the repository is not empty and does not contain a valid repo.wcl; it was not modified"
                    .into(),
            ));
        }
        let description_line = if description.trim().is_empty() {
            String::new()
        } else {
            format!("\n  description = {}", wcl_string(description.trim()))
        };
        std::fs::write(
            dir.join("repo.wcl"),
            format!("repo {} {{{description_line}\n}}\n", wcl_string(name)),
        )
        .map_err(|e| PkgError::Internal(format!("write repo.wcl: {e}")))?;
        // An empty clone has no branch yet; name it before the first commit
        // so the push below has `main` to set upstream on.
        git.run(Op::SetHeadBranch("main")).await?;
        git.run(Op::Stage("repo.wcl")).await?;
        git.run(Op::Commit("Initialize Aciddog package repository"))
            .await?;
        if let Err(e) = Git::at(&dir)
            .cred(cred)
            .timeout(pkg::slow(&state.cfg))
            .run(Op::Push {
                refspec: "HEAD:main",
                set_upstream: true,
                follow_tags: false,
            })
            .await
        {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e.into());
        }
        initialized = true;
    }

    // Validate before adding it to the global catalog.
    let inspected = pkg::run_pkg(
        &state.cfg,
        &["repo", "inspect", &dir.display().to_string(), "--json"],
        None,
        FAST_TIMEOUT,
    )
    .await
    .and_then(pkg::json_result);
    if let Err(e) = inspected {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }
    let mut args = vec!["repo", "add", url.as_str(), "--name", name];
    let add = pkg::run_pkg_env(&state.cfg, &args, None, pkg::slow(&state.cfg), &env)
        .await
        .and_then(pkg::text_result);
    args.clear();
    if let Err(e) = add {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }
    if let Some(credential) = credential.filter(|s| !s.trim().is_empty()) {
        crate::pkgcred::assign(&state.cfg.gitcred_dir, name, &url, credential)?;
    }
    Ok(json!({ "name": name, "url": url, "initialized": initialized }))
}

/// POST /api/pkg/draft/repo — connect a Git remote, initialize an empty one,
/// or create the remote on GitHub first.
pub async fn repo_connect_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RepoConnectReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.name)?;
    if req.description.len() > 500 {
        return Err(
            PkgError::InvalidInput("description must be at most 500 characters".into()).into(),
        );
    }
    let credential = req.credential.as_deref().filter(|s| !s.trim().is_empty());
    let _pkg = state.pkg_lock.lock().await;
    let (url, web_url) = match req.mode.as_str() {
        "connect" => (
            req.url
                .as_deref()
                .ok_or_else(|| PkgError::InvalidInput("repository URL is required".into()))?
                .to_string(),
            None,
        ),
        "github" => {
            let credential = credential
                .ok_or_else(|| PkgError::InvalidInput("select a GitHub token credential".into()))?;
            let owner = req
                .owner
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .ok_or_else(|| PkgError::InvalidInput("GitHub owner is required".into()))?;
            if !owner.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') {
                return Err(PkgError::InvalidInput("invalid GitHub owner".into()).into());
            }
            let cred = crate::gitcred::load(&state.cfg.gitcred_dir, credential)
                .map_err(|e| PkgError::InvalidInput(format!("credential: {e:?}")))?;
            if cred.kind != crate::gitcred::CredKind::GithubToken {
                return Err(PkgError::InvalidInput(
                    "GitHub repository creation requires a GitHub token credential".into(),
                )
                .into());
            }
            let token = cred
                .secret()
                .map_err(|e| PkgError::InvalidInput(format!("credential: {e:?}")))?;
            let client = github_client();
            let user = github_json(
                client
                    .get("https://api.github.com/user")
                    .bearer_auth(&token),
            )
            .await?;
            let login = user["login"].as_str().unwrap_or_default();
            let endpoint = if owner.eq_ignore_ascii_case(login) {
                "https://api.github.com/user/repos".to_string()
            } else {
                format!("https://api.github.com/orgs/{owner}/repos")
            };
            let created = github_json(client.post(endpoint).bearer_auth(&token).json(&json!({
                "name": req.name,
                "description": req.description,
                "private": req.private.unwrap_or(true),
                "auto_init": false,
            })))
            .await?;
            let clone_url = created["clone_url"]
                .as_str()
                .ok_or_else(|| PkgError::InvalidInput("GitHub response has no clone URL".into()))?
                .to_string();
            let web_url = created["html_url"].as_str().map(str::to_owned);
            (clone_url, web_url)
        }
        _ => {
            return Err(
                PkgError::InvalidInput(format!("unknown repository mode '{}'", req.mode)).into(),
            )
        }
    };

    match prepare_and_register_repo(
        &state,
        &req.name,
        &req.description,
        &url,
        credential,
    )
    .await
    {
        Ok(mut value) => {
            value["web_url"] = json!(web_url);
            Ok(Json(value))
        }
        Err(e) if req.mode == "github" => Err(PkgError::InvalidInput(format!(
            "GitHub repository was created{} but Aciddog could not initialize it: {}. Connect the repository to retry.",
            web_url
                .as_deref()
                .map(|u| format!(" at {u}"))
                .unwrap_or_default(),
            err_text(&e)
        ))
        .into()),
        Err(e) => Err(e.into()),
    }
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
        // `--follow-tags`: the version tag an earlier `package publish` wrote
        // is still local, and re-pushing the commits without it leaves the
        // repo tagless at that revision.
        Git::at(&dir)
            .cred(draft_cred(&env))
            .timeout(slow)
            .run(Op::Push {
                refspec: "HEAD",
                set_upstream: false,
                follow_tags: true,
            })
            .await
            .map_err(PkgError::from)?;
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
            &state.cfg,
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
                        &state.cfg,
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
                &state.cfg,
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

/// Update every package at one target whose lockfile attributes it to
/// `repo`. Caller holds pkg_lock. Targets without matching packages are
/// omitted from the report.
///
/// Takes the config rather than the whole `AppState` because that is all it
/// ever read — and because the fan-out is the half of this module worth
/// testing on its own (#35): every one of its four outcomes is a row the UI
/// renders, and none of them was reachable from a test while the signature
/// demanded an application.
async fn update_target(
    cfg: &crate::config::Config,
    repo: &str,
    scope_args: &[&str],
    cwd: Option<&Path>,
    updates: &mut Vec<Value>,
    label: &str,
) {
    let mut list_args = vec!["list", "--json"];
    list_args.extend_from_slice(scope_args);
    let names: Vec<String> = match pkg::run_pkg(cfg, &list_args, cwd, FAST_TIMEOUT)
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
    let env = pkg::repo_cred_env(cfg);
    let result = pkg::run_pkg_env(cfg, &arg_refs, cwd, pkg::slow(cfg), &env)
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

/// This module's first tests (#35). 668 lines of publish → fan-out
/// orchestration had none, because every path through it forks `aciddog-pkg`
/// and runs git against a real remote — so a test either drove the host's own
/// package installation or never got past the first call.
///
/// Both halves are fixtures now. The CLI is a scripted fake sibling
/// (`config::testing`), and the "remote" is a bare git repo in the test's own
/// tempdir — **real git, deliberately not a fake**: the draft's
/// dirty/ahead/behind state is what decides which branch of the handler runs,
/// so a fake git deciding it would leave the test asserting its own fixture.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::Caller;
    use crate::config::testing::{Answer, FakeBin, Siblings};
    use crate::config::Config;
    use axum::response::IntoResponse;

    /// Raw git for fixture setup — `crate::git` is under test here, not a tool
    /// to build the world with.
    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// A bare repo standing in for the package repo's remote, with one commit
    /// on `main` so `origin/HEAD` resolves — `status` reads the branch off it,
    /// and every ahead/behind number is measured against it.
    fn seed_origin(root: &Path) -> PathBuf {
        let work = root.join("origin-work");
        std::fs::create_dir_all(&work).unwrap();
        git(&work, &["init", "-q", "-b", "main"]);
        std::fs::write(work.join("repo.wcl"), "repo \"demo\" {}\n").unwrap();
        git(&work, &["add", "."]);
        git(&work, &["commit", "-q", "-m", "init"]);
        let origin = root.join("origin.git");
        git(
            root,
            &[
                "clone",
                "-q",
                "--bare",
                &work.display().to_string(),
                &origin.display().to_string(),
            ],
        );
        origin
    }

    /// The draft checkout the handler would otherwise clone itself.
    /// Pre-cloning is how a test gets to *dirty* it: `push_handler` refreshes
    /// before it judges, and there is no seam between the two.
    fn clone_draft(cfg: &Config, repo: &str, origin: &Path) -> PathBuf {
        let dir = draft_dir(cfg, repo);
        std::fs::create_dir_all(&cfg.pkg_drafts_dir).unwrap();
        git(
            &cfg.pkg_drafts_dir,
            &[
                "clone",
                "-q",
                &origin.display().to_string(),
                &dir.display().to_string(),
            ],
        );
        dir
    }

    /// One deployed target of each kind, which is the fan-out's whole subject:
    /// user scope, one subscription pair, and a package list mixing this
    /// repo's packages with another repo's — only ours may be touched, or a
    /// push here silently changes somebody else's deployment.
    fn cli_answers(origin: &Path) -> Vec<Answer> {
        vec![
            Answer::ok(
                "repo list --json",
                json!({"repos": [{"name": "demo", "url": origin.display().to_string()}]})
                    .to_string(),
            ),
            Answer::ok(
                "package publish --dir",
                json!({"repo": "demo", "branch": "main", "sha": "abc1234",
                       "tag": "v0.2.0", "packages": [{"name": "alpha", "version": "0.2.0"}],
                       "repo_manifest_changed": false})
                .to_string(),
            ),
            Answer::ok("repo refresh", "refreshed 1 repo"),
            Answer::ok(
                "list --json --scope user",
                json!({"packages": [{"name": "alpha", "repo": "demo"},
                                    {"name": "unrelated", "repo": "other"}]})
                .to_string(),
            ),
            Answer::ok("update alpha --scope user", "alpha 0.1.0 -> 0.2.0"),
            Answer::ok(
                "sub list --json",
                json!({"pairs": [{"harness": "claude", "account": "work"}]}).to_string(),
            ),
            // The pair holds none of this repo's packages: no row at all.
            Answer::ok(
                "list --json --scope sub",
                json!({"packages": []}).to_string(),
            ),
        ]
    }

    struct Fixture {
        state: AppState,
        pkg: FakeBin,
        origin: PathBuf,
        draft: PathBuf,
        /// The application the state was cut from, and the tempdir the whole
        /// fixture lives in — both alive as long as the fixture is.
        _harness: crate::routes::testkit::Harness,
        _temp: tempfile::TempDir,
    }

    /// A config with a fake `aciddog-pkg` and a real bare remote, wrapped in
    /// the shared application with that config swapped in.
    ///
    /// Only `cfg` decides which sibling a handler reaches, so everything else
    /// — the session store the fan-out walks for workspace targets, the two
    /// locks it takes — comes from the one harness rather than a fourth
    /// hand-written `AppState` literal.
    fn fixture(answers: impl Fn(&Path) -> Vec<Answer>) -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut cfg = crate::config::testing::config(&root);
        let origin = seed_origin(&root);
        let pkg = Siblings::new(&cfg).install(&mut cfg, "aciddog-pkg", &answers(&origin));
        let draft = clone_draft(&cfg, "demo", &origin);
        let harness = crate::routes::testkit::harness();
        let mut state = harness.state.clone();
        state.cfg = std::sync::Arc::new(cfg);
        Fixture {
            state,
            pkg,
            origin,
            draft,
            _harness: harness,
            _temp: temp,
        }
    }

    /// A config with a fake CLI and nothing else — for the fan-out unit, whose
    /// signature is now the config alone.
    fn bare(answers: &[Answer]) -> (tempfile::TempDir, Config, FakeBin) {
        let temp = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(temp.path()).unwrap();
        let mut cfg = crate::config::testing::config(&root);
        let pkg = Siblings::new(&cfg).install(&mut cfg, "aciddog-pkg", answers);
        (temp, cfg, pkg)
    }

    fn req(repo: &str, bump: Option<&str>, message: Option<&str>) -> PushReq {
        PushReq {
            repo: repo.to_string(),
            bump: bump.map(str::to_string),
            message: message.map(str::to_string),
        }
    }

    async fn push(f: &Fixture, req: PushReq) -> Result<Value, ApiError> {
        push_handler(AuthUser(Caller::User), State(f.state.clone()), Json(req))
            .await
            .map(|json| json.0)
    }

    /// The whole orchestration in one pass: publish the dirty draft, make the
    /// new revision resolvable, then visit every deployed target.
    ///
    /// The argv is asserted as a *sequence*, because the order is load-bearing
    /// twice: `repo refresh` must precede every update (an update resolving
    /// the old revision installs the version just superseded), and each list
    /// must precede its own update (only packages this repo owns may move).
    #[tokio::test]
    async fn publishing_a_dirty_draft_fans_the_update_out_to_every_deployed_target() {
        let f = fixture(cli_answers);
        // Untracked scaffolding: what a half-authored package looks like.
        std::fs::write(f.draft.join("new-package.wcl"), "package \"alpha\" {}\n").unwrap();

        let body = push(&f, req("demo", Some("minor"), Some("add alpha")))
            .await
            .unwrap();

        assert_eq!(body["published"]["tag"], "v0.2.0");
        assert_eq!(body["published"]["packages"][0]["name"], "alpha");
        // One row per target that had something to update. The subscription
        // pair holds none of this repo's packages, so it is *omitted* rather
        // than reported as a no-op — the report is a list of what moved.
        assert_eq!(
            body["updates"],
            json!([{"target": "global", "status": "ok", "detail": "alpha 0.1.0 -> 0.2.0"}])
        );

        assert_eq!(
            f.pkg.calls(),
            vec![
                // The resolver runs twice: the handler's own url check, then
                // `ensure_and_refresh`'s.
                "repo list --json".to_string(),
                "repo list --json".to_string(),
                format!(
                    "package publish --dir {} --json --bump minor --message add alpha",
                    f.draft.display()
                ),
                "repo refresh".to_string(),
                "list --json --scope user".to_string(),
                "update alpha --scope user".to_string(),
                "sub list --json".to_string(),
                "list --json --scope sub --harness claude --account work".to_string(),
            ],
            "the fan-out visited the wrong targets, or in the wrong order"
        );
    }

    /// `--message` is absent rather than empty when the operator gave none:
    /// the CLI writes its own commit subject, and an empty `-m` would replace
    /// it with nothing.
    #[tokio::test]
    async fn an_omitted_message_is_not_sent_as_an_empty_one() {
        let f = fixture(cli_answers);
        std::fs::write(f.draft.join("new-package.wcl"), "package \"alpha\" {}\n").unwrap();

        push(&f, req("demo", None, Some("   "))).await.unwrap();

        let publish = f
            .pkg
            .calls()
            .into_iter()
            .find(|c| c.starts_with("package publish"))
            .expect("the draft was dirty");
        assert!(!publish.contains("--message"), "{publish}");
        // …and the bump defaults to the smallest one that still moves the
        // version, because a publish that changes no version is not one.
        assert!(publish.ends_with("--bump patch"), "{publish}");
    }

    /// A draft left clean-but-ahead by an earlier failed push is not
    /// re-published — the bump and the tag already happened, and a second
    /// `package publish` would bump again. It pushes the pending commits
    /// instead, **with their tags**: the tag the first attempt wrote is still
    /// local, and a commit-only push leaves the repo tagless at the revision
    /// its manifest claims.
    #[tokio::test]
    async fn a_clean_but_ahead_draft_re_pushes_its_commits_and_tags() {
        let f = fixture(cli_answers);
        std::fs::write(f.draft.join("alpha.wcl"), "package \"alpha\" {}\n").unwrap();
        git(&f.draft, &["add", "."]);
        git(&f.draft, &["commit", "-q", "-m", "publish alpha 0.2.0"]);
        // Annotated, like `aciddog-pkg package publish` writes them:
        // `--follow-tags` carries annotated tags only, so a lightweight one
        // would be left behind here and the assertion below would be about
        // the fixture rather than about the push.
        git(&f.draft, &["tag", "-a", "v0.2.0", "-m", "alpha 0.2.0"]);

        let body = push(&f, req("demo", None, None)).await.unwrap();
        assert_eq!(body["published"]["note"], "re-pushed pending commits");
        assert_eq!(body["published"]["branch"], "main");

        // The remote really moved, tag and all — this is `crate::git` pushing
        // to a real repository, not an assertion about a fake.
        let read = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&f.origin)
                .args(args)
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        assert_eq!(read(&["tag", "--list"]), "v0.2.0");
        assert_eq!(
            read(&["log", "-1", "--format=%s", "main"]),
            "publish alpha 0.2.0"
        );

        // Nothing was published a second time, and the fan-out still ran.
        let calls = f.pkg.calls();
        assert!(
            !calls.iter().any(|c| c.starts_with("package publish")),
            "{calls:?}"
        );
        assert!(calls.contains(&"repo refresh".to_string()), "{calls:?}");
        assert_eq!(
            body["updates"],
            json!([{"target": "global", "status": "ok", "detail": "alpha 0.1.0 -> 0.2.0"}])
        );
    }

    /// Refusals, and what they cost. Each of these is judged *before* the CLI
    /// is reached, so the assertion is as much about the calls that did not
    /// happen: a publish attempted on a malformed request is a version bump
    /// and a tag nobody asked for.
    #[tokio::test]
    async fn a_bad_request_is_refused_before_anything_is_published() {
        let f = fixture(cli_answers);
        let long = "x".repeat(501);

        for (bump, message) in [
            (Some("massive"), None),
            (Some("PATCH"), None),
            (None, Some(long.as_str())),
            (None, Some("first\rsecond")),
        ] {
            let error = push(&f, req("demo", bump, message))
                .await
                .expect_err("refused");
            assert_eq!(
                error.into_response().status(),
                axum::http::StatusCode::BAD_REQUEST
            );
        }
        // A repo name that is not a name never reaches the resolver either.
        assert!(push(&f, req("../etc", None, None)).await.is_err());
        assert!(
            f.pkg.calls().is_empty(),
            "the CLI ran for a refused request: {:?}",
            f.pkg.calls()
        );
    }

    /// A clean draft with nothing ahead has nothing to publish, and saying so
    /// is the point: `package publish` on an unchanged tree still bumps the
    /// version and writes a tag, so an empty push would ship a release whose
    /// content is identical to the last one.
    #[tokio::test]
    async fn a_clean_draft_is_refused_rather_than_republished() {
        let f = fixture(cli_answers);
        let error = push(&f, req("demo", None, None))
            .await
            .expect_err("nothing to publish");
        let rendered = format!("{error:?}");
        assert!(rendered.contains("nothing to publish"), "{rendered}");
        assert!(
            !f.pkg
                .calls()
                .iter()
                .any(|c| c.starts_with("package publish")),
            "{:?}",
            f.pkg.calls()
        );
    }

    /// An unknown repo is the caller's mistake, and the message names where to
    /// add it. This resolver is also what refuses the container's read-only
    /// built-in repo, so every draft operation depends on it answering.
    #[tokio::test]
    async fn an_unconfigured_repo_is_refused_by_the_resolver() {
        let f = fixture(|_| {
            vec![Answer::ok(
                "repo list --json",
                json!({"repos": [{"name": "other", "url": "https://example.invalid/o"}]})
                    .to_string(),
            )]
        });
        let error = push(&f, req("demo", None, None))
            .await
            .expect_err("no repo");
        assert!(format!("{error:?}").contains("no package repo named"));
    }

    /* ----------------------- the fan-out, per target ---------------------- */

    /// A target whose package list cannot be read is reported and skipped, not
    /// updated blind: those names decide which packages move, and an update
    /// with no names would be an update of *everything* at that target.
    #[tokio::test]
    async fn a_target_whose_list_fails_is_reported_and_not_updated() {
        let (_temp, cfg, pkg) = bare(&[Answer::fail(
            "list --json",
            "error: no lockfile at this scope",
            1,
        )]);

        let mut updates = Vec::new();
        update_target(
            &cfg,
            "demo",
            &["--scope", "user"],
            None,
            &mut updates,
            "global",
        )
        .await;

        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0]["target"], "global");
        assert_eq!(updates[0]["status"], "error");
        assert!(
            updates[0]["detail"]
                .as_str()
                .unwrap()
                .contains("list failed"),
            "{updates:?}"
        );
        assert_eq!(pkg.calls(), vec!["list --json --scope user".to_string()]);
    }

    /// A target holding none of this repo's packages produces no row at all.
    /// The alternative — a row per target per push — is a report where the
    /// three that matter are lost among a dozen "up to date"s.
    #[tokio::test]
    async fn a_target_with_no_packages_from_this_repo_is_omitted() {
        let (_temp, cfg, pkg) = bare(&[Answer::ok(
            "list --json",
            json!({"packages": [{"name": "unrelated", "repo": "other"}]}).to_string(),
        )]);

        let mut updates = Vec::new();
        update_target(
            &cfg,
            "demo",
            &["--scope", "user"],
            None,
            &mut updates,
            "global",
        )
        .await;

        assert!(updates.is_empty(), "{updates:?}");
        assert_eq!(
            pkg.calls(),
            vec!["list --json --scope user".to_string()],
            "an update ran for a target holding nothing of ours"
        );
    }

    /// An update that fails is a row, never a failed push: by the time the
    /// fan-out runs the commit is already upstream, so failing the request
    /// would report a publish that happened as one that did not.
    #[tokio::test]
    async fn an_update_failure_is_a_row_rather_than_a_failed_push() {
        let (temp, cfg, pkg) = bare(&[
            Answer::ok(
                "list --json",
                json!({"packages": [{"name": "alpha", "repo": "demo"},
                                    {"name": "beta", "repo": "demo"}]})
                .to_string(),
            ),
            Answer::fail("update", "alpha: version 0.2.0 not found in repo", 1),
        ]);
        let project = temp.path().join("workspace");
        std::fs::create_dir_all(&project).unwrap();

        let mut updates = Vec::new();
        update_target(
            &cfg,
            "demo",
            &["--scope", "project"],
            Some(&project),
            &mut updates,
            "workspace alpha",
        )
        .await;

        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0]["target"], "workspace alpha");
        assert_eq!(updates[0]["status"], "error");
        assert!(
            updates[0]["detail"]
                .as_str()
                .unwrap()
                .contains("not found in repo"),
            "{updates:?}"
        );
        // Every matching package in one invocation, and the scope on both
        // calls — a `list` scoped to the target with an `update` that was not
        // would update the user's copies instead.
        assert_eq!(
            pkg.calls(),
            vec![
                "list --json --scope project".to_string(),
                "update alpha beta --scope project".to_string(),
            ]
        );
    }
}
