//! Package authoring drafts: one bridge-managed writable checkout per
//! configured package repo (under `cfg.pkg_drafts_dir`), independent of any
//! workspace. The UI works through typed repository/package/item operations;
//! this module resolves those onto backing files and targeted manifest edits,
//! scaffolds through the aciddog-pkg authoring CLI, and "push" publishes the checkout (lint +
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
use wcl_lang::{Document, Value as WclValue};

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
                "no package repo named '{repo}' — add it from Packages → Build packages"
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

fn wcl_label(block: &wcl_lang::Block<'_>) -> Option<String> {
    block
        .labels()
        .ok()?
        .into_iter()
        .next()
        .and_then(|v| wcl_value_string(&v))
}

fn wcl_value_string(value: &WclValue) -> Option<String> {
    match value {
        WclValue::Utf8(s) | WclValue::Ascii(s) | WclValue::Identifier(s) | WclValue::Symbol(s) => {
            Some(s.clone())
        }
        _ => None,
    }
}

fn wcl_string(value: &str) -> String {
    // WCL accepts JSON string literal escaping. Keeping this in one helper
    // also prevents form values from ever becoming WCL syntax.
    serde_json::to_string(value).expect("strings always serialize")
}

fn open_wcl(source: &str, path: &Path) -> Result<Document, PkgError> {
    Document::open(source, &path.display().to_string())
        .map_err(|e| PkgError::InvalidInput(format!("{} is not valid WCL: {e:?}", path.display())))
}

fn replace_span(source: &str, span: wcl_lang::ast::Span, replacement: &str) -> String {
    let mut out = String::with_capacity(source.len() + replacement.len());
    out.push_str(&source[..span.start]);
    out.push_str(replacement);
    out.push_str(&source[span.end..]);
    out
}

fn deindent_values(body: &str) -> String {
    let mut lines: Vec<&str> = body.lines().collect();
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
    let indent = lines
        .iter()
        .filter(|line| !line.trim().is_empty())
        .map(|line| line.len() - line.trim_start().len())
        .min()
        .unwrap_or(0);
    lines
        .iter()
        .map(|line| {
            if line.trim().is_empty() {
                ""
            } else {
                &line[indent.min(line.len())..]
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn indent_values(body: &str) -> String {
    body.trim_matches('\n')
        .lines()
        .map(|line| {
            if line.is_empty() {
                String::new()
            } else {
                format!("      {line}")
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn settings_values(
    source: &str,
    path: &Path,
    harness: &str,
    scope: &str,
) -> Result<String, PkgError> {
    let doc = open_wcl(source, path)?;
    let package = doc
        .block("package")
        .ok_or_else(|| PkgError::InvalidInput("package.wcl has no package block".into()))?;
    for block in package.blocks().filter(|b| b.kind() == "settings") {
        let block_scope = block
            .field("scope")
            .and_then(|f| f.value().ok())
            .and_then(wcl_value_string)
            .unwrap_or_else(|| "any".into());
        if wcl_label(&block).as_deref() != Some(harness) || block_scope != scope {
            continue;
        }
        let values = block
            .blocks()
            .find(|b| b.kind() == "values")
            .ok_or_else(|| PkgError::InvalidInput("settings block has no values block".into()))?;
        let span = values.span();
        let text = &source[span.start..span.end];
        let start = text.find('{').ok_or_else(|| {
            PkgError::InvalidInput("settings values block has no opening brace".into())
        })?;
        let end = text.rfind('}').ok_or_else(|| {
            PkgError::InvalidInput("settings values block has no closing brace".into())
        })?;
        return Ok(deindent_values(&text[start + 1..end]));
    }
    Err(PkgError::InvalidInput(format!(
        "no {harness} settings for scope {scope}"
    )))
}

fn replace_settings(
    source: &str,
    path: &Path,
    harness: &str,
    scope: &str,
    values: &str,
) -> Result<String, PkgError> {
    let doc = open_wcl(source, path)?;
    let package = doc
        .block("package")
        .ok_or_else(|| PkgError::InvalidInput("package.wcl has no package block".into()))?;
    for block in package.blocks().filter(|b| b.kind() == "settings") {
        let block_scope = block
            .field("scope")
            .and_then(|f| f.value().ok())
            .and_then(wcl_value_string)
            .unwrap_or_else(|| "any".into());
        if wcl_label(&block).as_deref() != Some(harness) || block_scope != scope {
            continue;
        }
        let body = indent_values(values);
        let body_line = if body.is_empty() {
            String::new()
        } else {
            format!("{body}\n")
        };
        let replacement = format!(
            "settings {} {{\n    scope = {}\n    values {{\n{}    }}\n  }}",
            wcl_string(harness),
            wcl_string(scope),
            body_line
        );
        return Ok(replace_span(source, block.span(), &replacement));
    }
    Err(PkgError::InvalidInput(format!(
        "no {harness} settings for scope {scope}"
    )))
}

fn remove_child_block(
    source: &str,
    path: &Path,
    top_kind: &str,
    child_kind: &str,
    label: &str,
    scope: Option<&str>,
) -> Result<String, PkgError> {
    let doc = open_wcl(source, path)?;
    let top = doc
        .block(top_kind)
        .ok_or_else(|| PkgError::InvalidInput(format!("missing {top_kind} block")))?;
    for block in top.blocks().filter(|b| b.kind() == child_kind) {
        if wcl_label(&block).as_deref() != Some(label) {
            continue;
        }
        if let Some(wanted) = scope {
            let actual = block
                .field("scope")
                .and_then(|f| f.value().ok())
                .and_then(wcl_value_string)
                .unwrap_or_else(|| "any".into());
            if actual != wanted {
                continue;
            }
        }
        return Ok(replace_span(source, block.span(), ""));
    }
    Err(PkgError::InvalidInput(format!(
        "no {child_kind} named '{label}'"
    )))
}

fn replace_hook_event(
    source: &str,
    path: &Path,
    name: &str,
    event: &str,
) -> Result<String, PkgError> {
    let doc = open_wcl(source, path)?;
    let package = doc
        .block("package")
        .ok_or_else(|| PkgError::InvalidInput("package.wcl has no package block".into()))?;
    let hook = package
        .blocks()
        .find(|b| b.kind() == "hook" && wcl_label(b).as_deref() == Some(name))
        .ok_or_else(|| PkgError::InvalidInput(format!("no hook '{name}'")))?;
    if let Some(field) = hook.field("event") {
        return Ok(replace_span(
            source,
            field.span(),
            &format!("event = {}", wcl_string(event)),
        ));
    }
    let insert = hook.span().end.saturating_sub(1);
    Ok(replace_span(
        source,
        wcl_lang::ast::Span::new(insert, insert),
        &format!("\n    event = {}\n  ", wcl_string(event)),
    ))
}

async fn inspect_tree(state: &AppState, repo: &str) -> Result<Value, PkgError> {
    let dir = draft_dir(&state.cfg, repo);
    let out = pkg::run_pkg(
        &state.cfg,
        &["repo", "inspect", &dir.display().to_string(), "--json"],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    pkg::json_result(out)
}

fn package_row<'a>(tree: &'a Value, package: &str) -> Result<&'a Value, PkgError> {
    tree["packages"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["name"].as_str() == Some(package))
        })
        .ok_or_else(|| PkgError::InvalidInput(format!("no package '{package}'")))
}

fn package_dir_from_tree(draft: &Path, tree: &Value, package: &str) -> Result<PathBuf, PkgError> {
    let rel = package_row(tree, package)?["path"]
        .as_str()
        .ok_or_else(|| PkgError::InvalidInput(format!("package '{package}' has no path")))?;
    resolve_draft_rel(draft, rel.trim_start_matches("./"))
}

fn item_row<'a>(
    package: &'a Value,
    kind: &str,
    name: &str,
    scope: Option<&str>,
) -> Result<&'a Value, PkgError> {
    let key = match kind {
        "skill" => "skills",
        "agent" => "agents",
        "command" => "commands",
        "hook" => "hooks",
        "settings" => "settings",
        _ => {
            return Err(PkgError::InvalidInput(format!(
                "unknown item kind '{kind}'"
            )))
        }
    };
    package[key]
        .as_array()
        .and_then(|rows| {
            rows.iter().find(|row| {
                let row_name = if kind == "settings" {
                    row["harness"].as_str()
                } else {
                    row["name"].as_str()
                };
                row_name == Some(name)
                    && (kind != "settings" || row["scope"].as_str() == scope.or(Some("any")))
            })
        })
        .ok_or_else(|| PkgError::InvalidInput(format!("no {kind} '{name}'")))
}

fn item_rel_file(kind: &str, row: &Value) -> Option<String> {
    match kind {
        "skill" => row["file"].as_str(),
        "agent" | "command" => row["path"].as_str(),
        "hook" => row["command"].as_str().filter(|p| p.starts_with("./")),
        _ => None,
    }
    .map(|s| s.trim_start_matches("./").to_string())
}

async fn lint_package(state: &AppState, dir: &Path) -> Result<(), PkgError> {
    let out = pkg::run_pkg(
        &state.cfg,
        &["package", "lint", &dir.display().to_string()],
        None,
        FAST_TIMEOUT,
    )
    .await?;
    pkg::text_result(out).map(|_| ())
}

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

fn github_client(token: &str) -> reqwest::Client {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::ACCEPT,
        reqwest::header::HeaderValue::from_static("application/vnd.github+json"),
    );
    headers.insert(
        reqwest::header::HeaderName::from_static("x-github-api-version"),
        reqwest::header::HeaderValue::from_static("2022-11-28"),
    );
    // Header construction cannot fail for a token already accepted by the
    // credential store. bearer_auth adds it per request without logging it.
    let _ = token;
    reqwest::Client::builder()
        .default_headers(headers)
        .user_agent("aciddog-web")
        .build()
        .expect("static GitHub client configuration")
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
    pkg::validate_name(&q.credential)?;
    let cred = crate::gitcred::load(&state.cfg.gitcred_dir, &q.credential)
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
    let client = github_client(&token);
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
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent).map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: format!("create {}: {e}", parent.display()),
        })?;
    }
    let env = candidate_credential_env(state, &url, credential)?;
    let clone = draft_git(
        None,
        &["clone", "--", &url, &dir.display().to_string()],
        &env,
        pkg::slow(&state.cfg),
    )
    .await?;
    if let Err(e) = git_text(clone) {
        let _ = std::fs::remove_dir_all(&dir);
        return Err(e);
    }

    let mut initialized = false;
    if !dir.join("repo.wcl").is_file() {
        let head = draft_git(
            Some(&dir),
            &["rev-parse", "--verify", "HEAD"],
            &[],
            FAST_TIMEOUT,
        )
        .await?;
        if head.status.success() {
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
        .map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: format!("write repo.wcl: {e}"),
        })?;
        let sym = draft_git(
            Some(&dir),
            &["symbolic-ref", "HEAD", "refs/heads/main"],
            &[],
            FAST_TIMEOUT,
        )
        .await?;
        git_text(sym)?;
        git_text(draft_git(Some(&dir), &["add", "repo.wcl"], &[], FAST_TIMEOUT).await?)?;
        git_text(
            draft_git(
                Some(&dir),
                &[
                    "-c",
                    "user.name=Aciddog",
                    "-c",
                    "user.email=aciddog@localhost",
                    "commit",
                    "-m",
                    "Initialize Aciddog package repository",
                ],
                &[],
                FAST_TIMEOUT,
            )
            .await?,
        )?;
        let push = draft_git(
            Some(&dir),
            &["push", "-u", "origin", "HEAD:main"],
            &env,
            pkg::slow(&state.cfg),
        )
        .await?;
        if let Err(e) = git_text(push) {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(e);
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
            let client = github_client(&token);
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

#[derive(Deserialize)]
pub struct ItemQ {
    repo: String,
    package: String,
    kind: String,
    name: String,
    #[serde(default)]
    scope: Option<String>,
}

/// GET /api/pkg/draft/item — resolve a declared item to the exact file the
/// harness receives. Settings are the deliberate exception: only the source
/// inside `values {}` is returned, never package.wcl itself.
pub async fn item_get_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ItemQ>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&q.repo)?;
    pkg::validate_name(&q.package)?;
    pkg::validate_name(&q.name)?;
    if !ITEM_KINDS.contains(&q.kind.as_str()) {
        return Err(PkgError::InvalidInput(format!("unknown item kind '{}'", q.kind)).into());
    }
    let draft = draft_dir(&state.cfg, &q.repo);
    let tree = inspect_tree(&state, &q.repo).await?;
    let package = package_row(&tree, &q.package)?;
    let row = item_row(package, &q.kind, &q.name, q.scope.as_deref())?;
    if q.kind == "settings" {
        let package_dir = package_dir_from_tree(&draft, &tree, &q.package)?;
        let manifest = package_dir.join("package.wcl");
        let source = std::fs::read_to_string(&manifest).map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: format!("read {}: {e}", manifest.display()),
        })?;
        let scope = q.scope.as_deref().unwrap_or("any");
        let content = settings_values(&source, &manifest, &q.name, scope)?;
        return Ok(Json(json!({
            "content": content, "filename": format!("{}-settings.wcl", q.name),
            "event": null, "scope": scope,
        })));
    }
    let rel = item_rel_file(&q.kind, row).ok_or_else(|| {
        PkgError::InvalidInput(format!(
            "{} '{}' has no editable backing file",
            q.kind, q.name
        ))
    })?;
    let package_dir = package_dir_from_tree(&draft, &tree, &q.package)?;
    let abs = resolve_draft_rel(&package_dir, &rel)?;
    let content = std::fs::read_to_string(&abs).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("read {}: {e}", abs.display()),
    })?;
    Ok(Json(json!({
        "content": content,
        "filename": abs.file_name().and_then(|n| n.to_str()).unwrap_or(&q.name),
        "event": row["event"],
        "scope": null,
    })))
}

#[derive(Deserialize)]
pub struct ItemSaveReq {
    repo: String,
    package: String,
    kind: String,
    name: String,
    content: String,
    #[serde(default)]
    scope: Option<String>,
    #[serde(default)]
    event: Option<String>,
}

/// POST /api/pkg/draft/item — save an exact Markdown/shell file or a
/// values-only settings WCL fragment. Manifest WCL is never accepted from
/// the browser.
pub async fn item_save_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ItemSaveReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    pkg::validate_name(&req.package)?;
    pkg::validate_name(&req.name)?;
    if req.content.len() > 2 * 1024 * 1024 {
        return Err(PkgError::InvalidInput("item content exceeds 2 MiB".into()).into());
    }
    if !ITEM_KINDS.contains(&req.kind.as_str()) {
        return Err(PkgError::InvalidInput(format!("unknown item kind '{}'", req.kind)).into());
    }
    let draft = draft_dir(&state.cfg, &req.repo);
    let lock = state.git_locks.repo(&draft);
    let _lock = lock.lock().await;
    let tree = inspect_tree(&state, &req.repo).await?;
    let package = package_row(&tree, &req.package)?;
    let row = item_row(package, &req.kind, &req.name, req.scope.as_deref())?;
    let package_dir = package_dir_from_tree(&draft, &tree, &req.package)?;

    if req.kind == "settings" {
        let scope = req.scope.as_deref().unwrap_or("any");
        if !SETTINGS_SCOPES.contains(&scope) {
            return Err(PkgError::InvalidInput(format!("unknown settings scope '{scope}'")).into());
        }
        let manifest = package_dir.join("package.wcl");
        let previous = std::fs::read_to_string(&manifest).map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: format!("read {}: {e}", manifest.display()),
        })?;
        let next = replace_settings(&previous, &manifest, &req.name, scope, &req.content)?;
        std::fs::write(&manifest, next).map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: format!("write {}: {e}", manifest.display()),
        })?;
        if let Err(e) = lint_package(&state, &package_dir).await {
            let _ = std::fs::write(&manifest, previous);
            return Err(PkgError::InvalidInput(format!(
                "settings are not valid WCL: {}",
                err_text(&e)
            ))
            .into());
        }
    } else {
        let rel = item_rel_file(&req.kind, row).ok_or_else(|| {
            PkgError::InvalidInput(format!(
                "{} '{}' has no editable backing file",
                req.kind, req.name
            ))
        })?;
        let abs = resolve_draft_rel(&package_dir, &rel)?;
        let previous_content = std::fs::read(&abs).map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: format!("read {}: {e}", abs.display()),
        })?;
        std::fs::write(&abs, req.content).map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: format!("write {}: {e}", abs.display()),
        })?;
        if req.kind == "hook" {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&abs, std::fs::Permissions::from_mode(0o755)).map_err(
                |e| PkgError::CliFailed {
                    status: None,
                    stderr: format!("chmod {}: {e}", abs.display()),
                },
            )?;
        }
        if req.kind == "hook" {
            let event = req
                .event
                .as_deref()
                .unwrap_or_else(|| row["event"].as_str().unwrap_or("stop"));
            if !HOOK_EVENTS.contains(&event) {
                let _ = std::fs::write(&abs, &previous_content);
                return Err(PkgError::InvalidInput(format!("unknown hook event '{event}'")).into());
            }
            let manifest = package_dir.join("package.wcl");
            let previous_manifest =
                std::fs::read_to_string(&manifest).map_err(|e| PkgError::CliFailed {
                    status: None,
                    stderr: format!("read {}: {e}", manifest.display()),
                })?;
            let next = match replace_hook_event(&previous_manifest, &manifest, &req.name, event) {
                Ok(next) => next,
                Err(e) => {
                    let _ = std::fs::write(&abs, &previous_content);
                    return Err(e.into());
                }
            };
            std::fs::write(&manifest, next).map_err(|e| PkgError::CliFailed {
                status: None,
                stderr: format!("write {}: {e}", manifest.display()),
            })?;
            if let Err(e) = lint_package(&state, &package_dir).await {
                let _ = std::fs::write(&manifest, previous_manifest);
                let _ = std::fs::write(&abs, &previous_content);
                return Err(
                    PkgError::InvalidInput(format!("hook is invalid: {}", err_text(&e))).into(),
                );
            }
        }
    }
    Ok(Json(json!({ "saved": true })))
}

#[derive(Deserialize)]
pub struct ItemDeleteReq {
    repo: String,
    package: String,
    kind: String,
    name: String,
    #[serde(default)]
    scope: Option<String>,
}

/// POST /api/pkg/draft/item/delete — remove both the declaration and its
/// backing file. A failed manifest reload restores both.
pub async fn item_delete_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<ItemDeleteReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    pkg::validate_name(&req.package)?;
    pkg::validate_name(&req.name)?;
    if !ITEM_KINDS.contains(&req.kind.as_str()) {
        return Err(PkgError::InvalidInput(format!("unknown item kind '{}'", req.kind)).into());
    }
    let draft = draft_dir(&state.cfg, &req.repo);
    let lock = state.git_locks.repo(&draft);
    let _lock = lock.lock().await;
    let tree = inspect_tree(&state, &req.repo).await?;
    let package = package_row(&tree, &req.package)?;
    let row = item_row(package, &req.kind, &req.name, req.scope.as_deref())?;
    let package_dir = package_dir_from_tree(&draft, &tree, &req.package)?;
    let manifest = package_dir.join("package.wcl");
    let previous = std::fs::read_to_string(&manifest).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("read {}: {e}", manifest.display()),
    })?;
    let block_kind = req.kind.as_str();
    let next = remove_child_block(
        &previous,
        &manifest,
        "package",
        block_kind,
        &req.name,
        (req.kind == "settings").then(|| req.scope.as_deref().unwrap_or("any")),
    )?;

    let mut backup: Option<(PathBuf, PathBuf)> = None;
    if let Some(rel) = item_rel_file(&req.kind, row) {
        let abs = if req.kind == "skill" {
            // A skill is installed as a directory; remove the whole declared
            // directory, not only its primary SKILL.md.
            abs_skill_dir(&package_dir, row)?
        } else {
            resolve_draft_rel(&package_dir, &rel)?
        };
        if abs.exists() {
            let tmp = package_dir.join(format!(".aciddog-delete-{}-{}", req.kind, req.name));
            if tmp.exists() {
                let _ = if tmp.is_dir() {
                    std::fs::remove_dir_all(&tmp)
                } else {
                    std::fs::remove_file(&tmp)
                };
            }
            std::fs::rename(&abs, &tmp).map_err(|e| PkgError::CliFailed {
                status: None,
                stderr: format!("stage delete {}: {e}", abs.display()),
            })?;
            backup = Some((tmp, abs));
        }
    }
    std::fs::write(&manifest, next).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("write {}: {e}", manifest.display()),
    })?;
    if let Err(e) = lint_package(&state, &package_dir).await {
        let _ = std::fs::write(&manifest, previous);
        if let Some((tmp, abs)) = &backup {
            let _ = std::fs::rename(tmp, abs);
        }
        return Err(PkgError::InvalidInput(format!(
            "removing the item would break the package: {}",
            err_text(&e)
        ))
        .into());
    }
    if let Some((tmp, _)) = backup {
        if tmp.is_dir() {
            let _ = std::fs::remove_dir_all(tmp);
        } else {
            let _ = std::fs::remove_file(tmp);
        }
    }
    Ok(Json(json!({ "deleted": true })))
}

fn abs_skill_dir(package_dir: &Path, row: &Value) -> Result<PathBuf, PkgError> {
    let rel = row["path"]
        .as_str()
        .ok_or_else(|| PkgError::InvalidInput("skill has no declared path".into()))?;
    resolve_draft_rel(package_dir, rel.trim_start_matches("./"))
}

#[derive(Deserialize)]
pub struct SkillQ {
    repo: String,
    package: String,
    name: String,
    #[serde(default)]
    path: Option<String>,
}

#[derive(Deserialize)]
pub struct SkillFileReq {
    repo: String,
    package: String,
    name: String,
    path: String,
    content: String,
}

#[derive(Deserialize)]
pub struct SkillPathReq {
    repo: String,
    package: String,
    name: String,
    path: String,
}

#[derive(Serialize)]
struct SkillEntry {
    path: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u64>,
}

async fn skill_dir_from_request(
    state: &AppState,
    repo: &str,
    package: &str,
    name: &str,
) -> Result<PathBuf, PkgError> {
    pkg::validate_name(repo)?;
    pkg::validate_name(package)?;
    pkg::validate_name(name)?;
    let draft = draft_dir(&state.cfg, repo);
    let tree = inspect_tree(state, repo).await?;
    let package_row = package_row(&tree, package)?;
    let skill = item_row(package_row, "skill", name, None)?;
    let package_dir = package_dir_from_tree(&draft, &tree, package)?;
    let dir = abs_skill_dir(&package_dir, skill)?;
    ensure_path_has_no_symlinks(&draft, &dir, false)?;
    let metadata = std::fs::symlink_metadata(&dir).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("read skill directory {}: {e}", dir.display()),
    })?;
    if !metadata.is_dir() {
        return Err(PkgError::InvalidInput(format!(
            "skill '{}' path is not a directory",
            name
        )));
    }
    Ok(dir)
}

/// Check every existing component below `root` without following symlinks.
/// `allow_missing` is used by create operations after the parent chain has
/// been checked under the per-repository mutation lock.
fn ensure_path_has_no_symlinks(
    root: &Path,
    target: &Path,
    allow_missing: bool,
) -> Result<(), PkgError> {
    let rel = target
        .strip_prefix(root)
        .map_err(|_| PkgError::InvalidInput("path escapes the skill directory".into()))?;
    let mut current = root.to_path_buf();
    for component in rel.components() {
        let std::path::Component::Normal(segment) = component else {
            return Err(PkgError::InvalidInput("invalid skill path".into()));
        };
        current.push(segment);
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(PkgError::InvalidInput(format!(
                    "symbolic links are not editable in skills ({})",
                    current.display()
                )));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound && allow_missing => break,
            Err(e) => {
                return Err(PkgError::CliFailed {
                    status: None,
                    stderr: format!("inspect {}: {e}", current.display()),
                });
            }
        }
    }
    Ok(())
}

fn resolve_skill_rel(
    skill_dir: &Path,
    rel: &str,
    allow_missing: bool,
) -> Result<PathBuf, PkgError> {
    let target = resolve_draft_rel(skill_dir, rel)?;
    ensure_path_has_no_symlinks(skill_dir, &target, allow_missing)?;
    Ok(target)
}

fn collect_skill_entries(
    skill_dir: &Path,
    dir: &Path,
    entries: &mut Vec<SkillEntry>,
) -> Result<(), PkgError> {
    if entries.len() > 2_000 {
        return Err(PkgError::InvalidInput(
            "skill contains more than 2,000 files and folders".into(),
        ));
    }
    let rows = std::fs::read_dir(dir).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("list {}: {e}", dir.display()),
    })?;
    for row in rows {
        if entries.len() >= 2_000 {
            return Err(PkgError::InvalidInput(
                "skill contains more than 2,000 files and folders".into(),
            ));
        }
        let row = row.map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: format!("list {}: {e}", dir.display()),
        })?;
        let path = row.path();
        let metadata = std::fs::symlink_metadata(&path).map_err(|e| PkgError::CliFailed {
            status: None,
            stderr: format!("inspect {}: {e}", path.display()),
        })?;
        // A package may contain a symlink committed outside this editor. Do
        // not expose or follow it through the browser API.
        if metadata.file_type().is_symlink() {
            continue;
        }
        let rel = path
            .strip_prefix(skill_dir)
            .expect("walk remains inside skill directory")
            .to_string_lossy()
            .replace('\\', "/");
        if metadata.is_dir() {
            entries.push(SkillEntry {
                path: rel,
                kind: "folder",
                size: None,
            });
            collect_skill_entries(skill_dir, &path, entries)?;
        } else if metadata.is_file() {
            entries.push(SkillEntry {
                path: rel,
                kind: "file",
                size: Some(metadata.len()),
            });
        }
    }
    Ok(())
}

/// GET /api/pkg/draft/skill/tree — list the files installed with one skill.
pub async fn skill_tree_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<SkillQ>,
) -> Result<Json<Value>, ApiError> {
    let dir = skill_dir_from_request(&state, &q.repo, &q.package, &q.name).await?;
    let mut entries = Vec::new();
    collect_skill_entries(&dir, &dir, &mut entries)?;
    entries.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Json(json!({ "entries": entries })))
}

/// GET /api/pkg/draft/skill/file — read a text file relative to the declared
/// skill directory. The directory path itself is never accepted from the UI.
pub async fn skill_file_get_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<SkillQ>,
) -> Result<Json<Value>, ApiError> {
    let rel = q
        .path
        .as_deref()
        .ok_or_else(|| PkgError::InvalidInput("skill file path is required".into()))?;
    let dir = skill_dir_from_request(&state, &q.repo, &q.package, &q.name).await?;
    let path = resolve_skill_rel(&dir, rel, false)?;
    let metadata = std::fs::symlink_metadata(&path).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("read {}: {e}", path.display()),
    })?;
    if !metadata.is_file() || metadata.len() > 2 * 1024 * 1024 {
        return Err(PkgError::InvalidInput(
            "skill file must be a text file no larger than 2 MiB".into(),
        )
        .into());
    }
    let content = std::fs::read_to_string(&path)
        .map_err(|_| PkgError::InvalidInput(format!("'{rel}' is not a UTF-8 text file")))?;
    Ok(Json(json!({ "content": content, "filename": rel })))
}

/// POST /api/pkg/draft/skill/file — create or update one text file.
pub async fn skill_file_save_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<SkillFileReq>,
) -> Result<Json<Value>, ApiError> {
    if req.content.len() > 2 * 1024 * 1024 {
        return Err(PkgError::InvalidInput("skill file exceeds 2 MiB".into()).into());
    }
    let draft = draft_dir(&state.cfg, &req.repo);
    let lock = state.git_locks.repo(&draft);
    let _lock = lock.lock().await;
    let dir = skill_dir_from_request(&state, &req.repo, &req.package, &req.name).await?;
    let path = resolve_skill_rel(&dir, &req.path, true)?;
    let parent = path
        .parent()
        .ok_or_else(|| PkgError::InvalidInput("skill file needs a parent folder".into()))?;
    ensure_path_has_no_symlinks(&dir, parent, false)?;
    if !parent.is_dir() {
        return Err(
            PkgError::InvalidInput(format!("create the folder for '{}' first", req.path)).into(),
        );
    }
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if !metadata.is_file() => {
            return Err(PkgError::InvalidInput(format!(
                "'{}' is not an editable text file",
                req.path
            ))
            .into());
        }
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(PkgError::CliFailed {
                status: None,
                stderr: format!("inspect {}: {e}", path.display()),
            }
            .into());
        }
    }
    std::fs::write(&path, req.content).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("write {}: {e}", path.display()),
    })?;
    if is_script_path(&path) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).map_err(|e| {
            PkgError::CliFailed {
                status: None,
                stderr: format!("chmod {}: {e}", path.display()),
            }
        })?;
    }
    Ok(Json(json!({ "saved": true })))
}

fn is_script_path(path: &Path) -> bool {
    matches!(
        path.extension().and_then(|extension| extension.to_str()),
        Some("sh" | "bash" | "py" | "pl" | "rb")
    )
}

/// POST /api/pkg/draft/skill/folder — create one or more nested folders.
pub async fn skill_folder_create_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<SkillPathReq>,
) -> Result<Json<Value>, ApiError> {
    let draft = draft_dir(&state.cfg, &req.repo);
    let lock = state.git_locks.repo(&draft);
    let _lock = lock.lock().await;
    let dir = skill_dir_from_request(&state, &req.repo, &req.package, &req.name).await?;
    let path = resolve_skill_rel(&dir, &req.path, true)?;
    std::fs::create_dir_all(&path).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("create folder {}: {e}", path.display()),
    })?;
    Ok(Json(json!({ "created": true })))
}

/// POST /api/pkg/draft/skill/delete — remove a supporting file or folder.
/// SKILL.md remains the protected entry point for the declared skill.
pub async fn skill_path_delete_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<SkillPathReq>,
) -> Result<Json<Value>, ApiError> {
    if req.path == "SKILL.md" {
        return Err(PkgError::InvalidInput("SKILL.md cannot be deleted".into()).into());
    }
    let draft = draft_dir(&state.cfg, &req.repo);
    let lock = state.git_locks.repo(&draft);
    let _lock = lock.lock().await;
    let dir = skill_dir_from_request(&state, &req.repo, &req.package, &req.name).await?;
    let path = resolve_skill_rel(&dir, &req.path, false)?;
    let metadata = std::fs::symlink_metadata(&path).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("inspect {}: {e}", path.display()),
    })?;
    if metadata.is_dir() {
        std::fs::remove_dir_all(&path)
    } else {
        std::fs::remove_file(&path)
    }
    .map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("delete {}: {e}", path.display()),
    })?;
    Ok(Json(json!({ "deleted": true })))
}

#[derive(Deserialize)]
pub struct PackageMetaReq {
    repo: String,
    package: String,
    description: String,
    #[serde(default)]
    license: Option<String>,
}

fn replace_package_metadata(
    source: &str,
    path: &Path,
    description: &str,
    license: Option<&str>,
) -> Result<String, PkgError> {
    let doc = open_wcl(source, path)?;
    let package = doc
        .block("package")
        .ok_or_else(|| PkgError::InvalidInput("package.wcl has no package block".into()))?;
    let description_span = package
        .field("description")
        .ok_or_else(|| PkgError::InvalidInput("package has no description field".into()))?
        .span();
    let mut edits = vec![(
        description_span,
        format!("description = {}", wcl_string(description)),
    )];
    if let Some(field) = package.field("license") {
        edits.push((
            field.span(),
            match license.filter(|s| !s.trim().is_empty()) {
                Some(value) => format!("license = {}", wcl_string(value.trim())),
                None => String::new(),
            },
        ));
    } else if let Some(value) = license.filter(|s| !s.trim().is_empty()) {
        let span = package.span();
        let insert = span.end.saturating_sub(1);
        edits.push((
            wcl_lang::ast::Span::new(insert, insert),
            format!("\n  license = {}\n", wcl_string(value.trim())),
        ));
    }
    edits.sort_by_key(|(span, _)| std::cmp::Reverse(span.start));
    let mut out = source.to_string();
    for (span, replacement) in edits {
        out = replace_span(&out, span, &replacement);
    }
    Ok(out)
}

/// POST /api/pkg/draft/package — update form-owned package metadata.
pub async fn package_save_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PackageMetaReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    pkg::validate_name(&req.package)?;
    if req.description.trim().is_empty() || req.description.len() > 500 {
        return Err(PkgError::InvalidInput("description must be 1-500 characters".into()).into());
    }
    let draft = draft_dir(&state.cfg, &req.repo);
    let lock = state.git_locks.repo(&draft);
    let _lock = lock.lock().await;
    let tree = inspect_tree(&state, &req.repo).await?;
    let package_dir = package_dir_from_tree(&draft, &tree, &req.package)?;
    let manifest = package_dir.join("package.wcl");
    let previous = std::fs::read_to_string(&manifest).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("read {}: {e}", manifest.display()),
    })?;
    let next = replace_package_metadata(
        &previous,
        &manifest,
        req.description.trim(),
        req.license.as_deref(),
    )?;
    std::fs::write(&manifest, next).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("write {}: {e}", manifest.display()),
    })?;
    if let Err(e) = lint_package(&state, &package_dir).await {
        let _ = std::fs::write(&manifest, previous);
        return Err(PkgError::InvalidInput(format!(
            "package metadata is invalid: {}",
            err_text(&e)
        ))
        .into());
    }
    Ok(Json(json!({ "saved": true })))
}

#[derive(Deserialize)]
pub struct PackageDeleteReq {
    repo: String,
    package: String,
}

/// POST /api/pkg/draft/package/delete — remove the repo declaration and
/// package directory as one rollback-safe operation.
pub async fn package_delete_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<PackageDeleteReq>,
) -> Result<Json<Value>, ApiError> {
    pkg::validate_name(&req.repo)?;
    pkg::validate_name(&req.package)?;
    let draft = draft_dir(&state.cfg, &req.repo);
    let lock = state.git_locks.repo(&draft);
    let _lock = lock.lock().await;
    let tree = inspect_tree(&state, &req.repo).await?;
    let package_dir = package_dir_from_tree(&draft, &tree, &req.package)?;
    let manifest = draft.join("repo.wcl");
    let previous = std::fs::read_to_string(&manifest).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("read {}: {e}", manifest.display()),
    })?;
    let next = remove_child_block(&previous, &manifest, "repo", "package", &req.package, None)?;
    let backup = draft.with_file_name(format!(".{}-{}-delete", req.repo, req.package));
    if backup.exists() {
        let _ = std::fs::remove_dir_all(&backup);
    }
    std::fs::rename(&package_dir, &backup).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("stage package delete: {e}"),
    })?;
    std::fs::write(&manifest, next).map_err(|e| PkgError::CliFailed {
        status: None,
        stderr: format!("write {}: {e}", manifest.display()),
    })?;
    let check = pkg::run_pkg(
        &state.cfg,
        &["repo", "inspect", &draft.display().to_string(), "--json"],
        None,
        FAST_TIMEOUT,
    )
    .await
    .and_then(pkg::json_result);
    if let Err(e) = check {
        let _ = std::fs::write(&manifest, previous);
        let _ = std::fs::rename(&backup, &package_dir);
        return Err(PkgError::InvalidInput(format!(
            "removing the package would break the repository: {}",
            err_text(&e)
        ))
        .into());
    }
    let _ = std::fs::remove_dir_all(backup);
    Ok(Json(json!({ "deleted": true })))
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

    #[test]
    fn skill_tree_lists_nested_files_without_following_symlinks() {
        let temp = tempfile::tempdir().unwrap();
        let skill = temp.path().join("skill");
        std::fs::create_dir_all(skill.join("references")).unwrap();
        std::fs::write(skill.join("SKILL.md"), "# Skill\n").unwrap();
        std::fs::write(skill.join("references/guide.md"), "# Guide\n").unwrap();

        #[cfg(unix)]
        std::os::unix::fs::symlink(temp.path(), skill.join("outside-link")).unwrap();

        let mut entries = Vec::new();
        collect_skill_entries(&skill, &skill, &mut entries).unwrap();
        entries.sort_by(|a, b| a.path.cmp(&b.path));
        let paths: Vec<_> = entries.iter().map(|entry| entry.path.as_str()).collect();
        assert_eq!(paths, vec!["SKILL.md", "references", "references/guide.md"]);

        #[cfg(unix)]
        assert!(resolve_skill_rel(&skill, "outside-link/secret", false).is_err());
        assert!(resolve_skill_rel(&skill, "../outside", true).is_err());
    }

    #[test]
    fn settings_editor_round_trips_only_values_body() {
        let source = r#"package "demo" {
  version = "0.1.0"
  description = "demo"
  // keep this comment
  settings "codex" {
    scope = "user"
    values {
      model = "gpt-5"
      permissions {
        allow = ["shell"]
      }
    }
  }
}
"#;
        let path = Path::new("package.wcl");
        assert_eq!(
            settings_values(source, path, "codex", "user").unwrap(),
            "model = \"gpt-5\"\npermissions {\n  allow = [\"shell\"]\n}"
        );
        let next = replace_settings(
            source,
            path,
            "codex",
            "user",
            "model = \"gpt-5.1\"\nreasoning = \"high\"",
        )
        .unwrap();
        assert!(next.contains("// keep this comment"));
        assert!(next.contains("model = \"gpt-5.1\""));
        assert_eq!(
            settings_values(&next, path, "codex", "user").unwrap(),
            "model = \"gpt-5.1\"\nreasoning = \"high\""
        );
    }

    #[test]
    fn structured_block_removal_preserves_other_items() {
        let source = r#"package "demo" {
  version = "0.1.0"
  description = "demo"
  // precious
  agent "reviewer" { path = "./agents/reviewer.md" }
  skill "helper" { path = "./skills/helper" }
}
"#;
        let next = remove_child_block(
            source,
            Path::new("package.wcl"),
            "package",
            "agent",
            "reviewer",
            None,
        )
        .unwrap();
        assert!(!next.contains("agent \"reviewer\""));
        assert!(next.contains("skill \"helper\""));
        assert!(next.contains("// precious"));
    }

    #[test]
    fn hook_event_edit_is_targeted() {
        let source = r#"package "demo" {
  version = "0.1.0"
  description = "demo"
  // keep
  hook "notify" {
    event = "stop"
    command = "./hooks/notify.sh"
  }
}
"#;
        let next =
            replace_hook_event(source, Path::new("package.wcl"), "notify", "notification").unwrap();
        assert!(next.contains("event = \"notification\""));
        assert!(next.contains("command = \"./hooks/notify.sh\""));
        assert!(next.contains("// keep"));
    }

    #[test]
    fn package_metadata_edit_keeps_items_and_escapes_text() {
        let source = r#"package "demo" {
  version = "0.1.0"
  description = "old"
  skill "helper" { path = "./skills/helper" }
}
"#;
        let next = replace_package_metadata(
            source,
            Path::new("package.wcl"),
            "new \"quoted\" description",
            Some("MIT"),
        )
        .unwrap();
        assert!(next.contains("description = \"new \\\"quoted\\\" description\""));
        assert!(next.contains("license = \"MIT\""));
        assert!(next.contains("skill \"helper\""));
    }
}
