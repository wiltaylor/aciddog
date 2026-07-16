//! Draft tree + file editing: path confinement, targeted WCL manifest
//! edits, tree/file/item/package handlers, and the rollback helper.

use std::path::{Path, PathBuf};

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use wcl_lang::{Document, Value as WclValue};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::files;
use crate::pkg::{self, PkgError};
use crate::routes::AppState;

use super::repo::{repo_url, status};
use super::skills::abs_skill_dir;
use super::{draft_dir, err_text, FAST_TIMEOUT, HOOK_EVENTS, ITEM_KINDS, SETTINGS_SCOPES};

/// Best-effort restore of a file after failed validation. Returns a hint to
/// append to the user-facing error when the restore itself fails (the draft
/// checkout is then inconsistent and Reset is the way out).
fn rollback_write(path: &Path, previous: impl AsRef<[u8]>) -> &'static str {
    match std::fs::write(path, previous.as_ref()) {
        Ok(()) => "",
        Err(error) => {
            tracing::warn!(path = %path.display(), error = %error,
                "rollback write failed; draft checkout left inconsistent");
            " (rollback failed — the draft may be inconsistent; use Reset to recover)"
        }
    }
}

/// Structural confinement for draft-relative paths: relative, lexically
/// clean, never inside .git. Returns the absolute path under the draft.
pub(super) fn resolve_draft_rel(draft: &Path, rel: &str) -> Result<PathBuf, PkgError> {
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

pub(super) fn wcl_string(value: &str) -> String {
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

pub(super) async fn inspect_tree(state: &AppState, repo: &str) -> Result<Value, PkgError> {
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

pub(super) fn package_row<'a>(tree: &'a Value, package: &str) -> Result<&'a Value, PkgError> {
    tree["packages"]
        .as_array()
        .and_then(|rows| {
            rows.iter()
                .find(|row| row["name"].as_str() == Some(package))
        })
        .ok_or_else(|| PkgError::InvalidInput(format!("no package '{package}'")))
}

pub(super) fn package_dir_from_tree(
    draft: &Path,
    tree: &Value,
    package: &str,
) -> Result<PathBuf, PkgError> {
    let rel = package_row(tree, package)?["path"]
        .as_str()
        .ok_or_else(|| PkgError::InvalidInput(format!("package '{package}' has no path")))?;
    resolve_draft_rel(draft, rel.trim_start_matches("./"))
}

pub(super) fn item_row<'a>(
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
            let hint = rollback_write(&manifest, previous);
            return Err(PkgError::InvalidInput(format!(
                "settings are not valid WCL: {}{hint}",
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
                let hint = rollback_write(&abs, &previous_content);
                return Err(
                    PkgError::InvalidInput(format!("unknown hook event '{event}'{hint}")).into(),
                );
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
                    rollback_write(&abs, &previous_content);
                    return Err(e.into());
                }
            };
            std::fs::write(&manifest, next).map_err(|e| PkgError::CliFailed {
                status: None,
                stderr: format!("write {}: {e}", manifest.display()),
            })?;
            if let Err(e) = lint_package(&state, &package_dir).await {
                let hint = [
                    rollback_write(&manifest, previous_manifest),
                    rollback_write(&abs, &previous_content),
                ]
                .into_iter()
                .find(|h| !h.is_empty())
                .unwrap_or("");
                return Err(PkgError::InvalidInput(format!(
                    "hook is invalid: {}{hint}",
                    err_text(&e)
                ))
                .into());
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
        let hint = rollback_write(&manifest, previous);
        return Err(PkgError::InvalidInput(format!(
            "package metadata is invalid: {}{hint}",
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
        let mut hint = rollback_write(&manifest, previous);
        if let Err(error) = std::fs::rename(&backup, &package_dir) {
            tracing::warn!(from = %backup.display(), to = %package_dir.display(), error = %error,
                "rollback rename failed; draft checkout left inconsistent");
            hint = " (rollback failed — the draft may be inconsistent; use Reset to recover)";
        }
        return Err(PkgError::InvalidInput(format!(
            "removing the package would break the repository: {}{hint}",
            err_text(&e)
        ))
        .into());
    }
    let _ = std::fs::remove_dir_all(backup);
    Ok(Json(json!({ "deleted": true })))
}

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
