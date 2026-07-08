//! Read-only filesystem + git helpers for the Files browser tab. Every
//! requested path is canonicalised and must stay under the configured root
//! (`HERDR_WEB_FS_ROOT`, default `$HOME`) — a valid token is not a license to
//! read the whole container filesystem.

use std::path::{Path, PathBuf};

use axum::extract::{Query, State};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::routes::AppState;

const MAX_ENTRIES: usize = 2000;
const MAX_READ_BYTES: usize = 2 * 1024 * 1024;

/* ---------------------------- HTTP handlers ------------------------------ */

#[derive(Deserialize)]
pub struct PathQ {
    path: String,
}

#[derive(Deserialize)]
pub struct DirQ {
    dir: String,
}

#[derive(Deserialize)]
pub struct DirPathQ {
    dir: String,
    path: String,
}

pub async fn list_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<PathQ>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(list_dir(&state.cfg.fs_root, &q.path).await?))
}

pub async fn read_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<PathQ>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(read_file(&state.cfg.fs_root, &q.path).await?))
}

pub async fn status_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<DirQ>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(git_status(&state.cfg.fs_root, &q.dir).await?))
}

pub async fn diff_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<DirPathQ>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(git_diff(&state.cfg.fs_root, &q.dir, &q.path).await?))
}

#[derive(Debug)]
pub enum FsError {
    NotFound(String),
    Forbidden(String),
    Io(String),
}

impl FsError {
    fn io(e: std::io::Error) -> Self {
        FsError::Io(e.to_string())
    }
}

/// Expand `~`, canonicalise (resolving symlinks), and require the result to
/// stay under `root`.
fn resolve(root: &Path, path: &str) -> Result<PathBuf, FsError> {
    let expanded = if let Some(rest) = path.strip_prefix("~") {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        format!("{home}{rest}")
    } else {
        path.to_string()
    };
    let p = PathBuf::from(expanded);
    let canon = std::fs::canonicalize(&p).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => FsError::NotFound(p.display().to_string()),
        _ => FsError::io(e),
    })?;
    if !canon.starts_with(root) {
        return Err(FsError::Forbidden(p.display().to_string()));
    }
    Ok(canon)
}

/// List a directory: dirs first, then files, each `{name, type, size}`.
/// Blocking fs work runs off the async worker.
pub async fn list_dir(root: &Path, path: &str) -> Result<Value, FsError> {
    let (root, path) = (root.to_path_buf(), path.to_string());
    tokio::task::spawn_blocking(move || list_dir_sync(&root, &path))
        .await
        .map_err(|e| FsError::Io(e.to_string()))?
}

fn list_dir_sync(root: &Path, path: &str) -> Result<Value, FsError> {
    let dir = resolve(root, path)?;
    let read = std::fs::read_dir(&dir).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => FsError::NotFound(dir.display().to_string()),
        _ => FsError::io(e),
    })?;

    let mut entries: Vec<(bool, String, u64)> = Vec::new();
    let mut truncated = false;
    for item in read.flatten() {
        if entries.len() >= MAX_ENTRIES {
            truncated = true;
            break;
        }
        let name = item.file_name().to_string_lossy().into_owned();
        let meta = item.metadata();
        let is_dir = meta.as_ref().map(|m| m.is_dir()).unwrap_or(false);
        let size = meta.as_ref().map(|m| m.len()).unwrap_or(0);
        entries.push((is_dir, name, size));
    }
    // dirs first, then case-insensitive by name
    entries.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });

    let out: Vec<Value> = entries
        .into_iter()
        .map(|(is_dir, name, size)| {
            json!({ "name": name, "type": if is_dir { "dir" } else { "file" }, "size": size })
        })
        .collect();

    Ok(json!({
        "path": dir.display().to_string(),
        "entries": out,
        "truncated": truncated,
    }))
}

/// Read a text file (capped). Binary/oversize is flagged with no content.
pub async fn read_file(root: &Path, path: &str) -> Result<Value, FsError> {
    let (root, path) = (root.to_path_buf(), path.to_string());
    tokio::task::spawn_blocking(move || read_file_sync(&root, &path))
        .await
        .map_err(|e| FsError::Io(e.to_string()))?
}

fn read_file_sync(root: &Path, path: &str) -> Result<Value, FsError> {
    let file = resolve(root, path)?;
    let meta = std::fs::metadata(&file).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => FsError::NotFound(file.display().to_string()),
        _ => FsError::io(e),
    })?;
    if meta.is_dir() {
        return Err(FsError::Io("path is a directory".into()));
    }

    // Cap what we read, not just what we return — a huge file must never be
    // buffered whole.
    let truncated = meta.len() > MAX_READ_BYTES as u64;
    let mut slice = Vec::with_capacity(meta.len().min(MAX_READ_BYTES as u64) as usize);
    {
        use std::io::Read;
        let f = std::fs::File::open(&file).map_err(FsError::io)?;
        f.take(MAX_READ_BYTES as u64)
            .read_to_end(&mut slice)
            .map_err(FsError::io)?;
    }
    let binary = slice.contains(&0) || std::str::from_utf8(&slice).is_err();

    Ok(json!({
        "path": file.display().to_string(),
        "content": if binary { Value::Null } else { json!(String::from_utf8_lossy(&slice)) },
        "truncated": truncated,
        "binary": binary,
    }))
}

/* -------------------------------- git ----------------------------------- */

const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

async fn git(dir: &Path, args: &[&str]) -> Result<std::process::Output, FsError> {
    let run = tokio::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(GIT_TIMEOUT, run).await {
        Ok(out) => out.map_err(FsError::io),
        Err(_) => Err(FsError::Io(format!("git {} timed out", args.join(" ")))),
    }
}

/// Repo root + changed files (porcelain). `is_repo:false` outside a repo.
pub async fn git_status(root: &Path, dir: &str) -> Result<Value, FsError> {
    let dir = resolve(root, dir)?;
    let out = git(&dir, &["rev-parse", "--show-toplevel"]).await?;
    if !out.status.success() {
        return Ok(json!({ "is_repo": false, "root": Value::Null, "files": [] }));
    }
    let root_path = String::from_utf8_lossy(&out.stdout).trim().to_string();

    let out = git(&dir, &["status", "--porcelain=v1", "--untracked-files=all"]).await?;
    let text = String::from_utf8_lossy(&out.stdout);
    let files = parse_porcelain(&text);

    Ok(json!({ "is_repo": true, "root": root_path, "files": files }))
}

/// Parse `git status --porcelain=v1` output into file entries.
fn parse_porcelain(text: &str) -> Vec<Value> {
    let mut files = Vec::new();
    for line in text.lines() {
        if line.len() < 3 {
            continue;
        }
        let x = &line[0..1]; // staged (index) status
        let y = &line[1..2]; // worktree status
        let mut path = line[3..].to_string();
        // renames appear as "old -> new"; keep the new path
        if let Some((_, new)) = path.split_once(" -> ") {
            path = new.to_string();
        }
        let status = if x == "?" {
            "untracked"
        } else {
            git_code(x, y)
        };
        files.push(json!({
            "path": path,
            "status": status,
            "staged": x != " " && x != "?",
        }));
    }
    files
}

fn git_code(x: &str, y: &str) -> &'static str {
    let c = if x != " " { x } else { y };
    match c {
        "A" => "added",
        "D" => "deleted",
        "R" => "renamed",
        "C" => "copied",
        "U" => "conflict",
        _ => "modified",
    }
}

/// A repo-relative path (as reported by `git status`). Lexical check — the
/// file may be deleted, so it can't be canonicalised — that stops `--no-index`
/// from diffing absolute paths or `..` escapes against /dev/null.
fn check_rel_path(path: &str) -> Result<(), FsError> {
    let p = Path::new(path);
    let escapes = p.is_absolute()
        || p.components()
            .any(|c| matches!(c, std::path::Component::ParentDir));
    if escapes {
        return Err(FsError::Forbidden(path.to_string()));
    }
    Ok(())
}

/// Unified diff for one file. Untracked files diff against /dev/null.
pub async fn git_diff(root: &Path, dir: &str, path: &str) -> Result<Value, FsError> {
    let dir = resolve(root, dir)?;
    check_rel_path(path)?;
    // untracked? then `git diff HEAD` won't show it — diff against /dev/null.
    let tracked = git(&dir, &["ls-files", "--error-unmatch", "--", path]).await?;
    let out = if tracked.status.success() {
        git(&dir, &["diff", "HEAD", "--", path]).await?
    } else {
        git(&dir, &["diff", "--no-index", "--", "/dev/null", path]).await?
    };
    // `--no-index` returns exit 1 when there is a diff; that's fine.
    Ok(json!({ "diff": String::from_utf8_lossy(&out.stdout) }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Fresh unique dir under the system temp dir (no tempfile dep needed).
    fn test_root(tag: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("web-herdr-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::canonicalize(&root).unwrap()
    }

    #[test]
    fn resolve_allows_paths_under_the_root() {
        let root = test_root("inside");
        std::fs::write(root.join("f.txt"), "x").unwrap();
        let got = resolve(&root, root.join("f.txt").to_str().unwrap()).unwrap();
        assert_eq!(got, root.join("f.txt"));
    }

    #[test]
    fn resolve_rejects_paths_outside_the_root() {
        let root = test_root("outside");
        match resolve(&root, "/etc") {
            Err(FsError::Forbidden(_)) => {}
            _ => panic!("expected Forbidden for /etc"),
        }
    }

    #[test]
    fn resolve_rejects_dotdot_escapes() {
        let root = test_root("dotdot");
        let sneaky = format!("{}/../", root.display());
        match resolve(&root, &sneaky) {
            Err(FsError::Forbidden(_)) => {}
            _ => panic!("expected Forbidden for .. escape"),
        }
    }

    #[test]
    fn resolve_reports_missing_paths_as_not_found() {
        let root = test_root("missing");
        match resolve(&root, root.join("nope").to_str().unwrap()) {
            Err(FsError::NotFound(_)) => {}
            _ => panic!("expected NotFound"),
        }
    }

    #[test]
    fn resolve_rejects_symlinks_pointing_outside() {
        let root = test_root("symlink");
        std::os::unix::fs::symlink("/etc", root.join("link")).unwrap();
        match resolve(&root, root.join("link").to_str().unwrap()) {
            Err(FsError::Forbidden(_)) => {}
            _ => panic!("expected Forbidden for symlink escape"),
        }
    }

    #[test]
    fn check_rel_path_blocks_absolute_and_parent_components() {
        assert!(check_rel_path("src/main.rs").is_ok());
        assert!(check_rel_path("a b/c.txt").is_ok());
        assert!(check_rel_path("/etc/shadow").is_err());
        assert!(check_rel_path("../up").is_err());
        assert!(check_rel_path("a/../../up").is_err());
    }

    #[test]
    fn parse_porcelain_maps_statuses() {
        let text = " M src/a.rs\n?? new.txt\nR  old.rs -> new.rs\nA  added.rs\n D gone.rs\nxx\n";
        let files = parse_porcelain(text);
        assert_eq!(files.len(), 5);

        assert_eq!(files[0]["path"], "src/a.rs");
        assert_eq!(files[0]["status"], "modified");
        assert_eq!(files[0]["staged"], false);

        assert_eq!(files[1]["path"], "new.txt");
        assert_eq!(files[1]["status"], "untracked");
        assert_eq!(files[1]["staged"], false);

        // renames keep the new path
        assert_eq!(files[2]["path"], "new.rs");
        assert_eq!(files[2]["status"], "renamed");
        assert_eq!(files[2]["staged"], true);

        assert_eq!(files[3]["status"], "added");
        assert_eq!(files[3]["staged"], true);

        assert_eq!(files[4]["status"], "deleted");
        assert_eq!(files[4]["staged"], false);
    }
}
