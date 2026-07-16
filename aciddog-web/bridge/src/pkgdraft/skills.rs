//! Skill directory editing: symlink-free traversal and the skill
//! tree/file/folder/delete handlers.

use std::path::{Path, PathBuf};

use axum::extract::{Query, State};
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::pkg::{self, PkgError};
use crate::routes::AppState;

use super::draft_dir;
use super::items::{inspect_tree, item_row, package_dir_from_tree, package_row, resolve_draft_rel};

pub(super) fn abs_skill_dir(package_dir: &Path, row: &Value) -> Result<PathBuf, PkgError> {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
