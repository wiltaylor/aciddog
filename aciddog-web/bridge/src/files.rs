//! Filesystem + git helpers for the Files browser tab and the Settings
//! editors. Reads everywhere; writing exists solely for the Settings config
//! editors. Every requested path is canonicalised and must stay under the
//! configured root (`HERDR_WEB_FS_ROOT`, default `$HOME`) — a valid token is
//! not a license to touch the whole container filesystem.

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

#[derive(Deserialize)]
pub struct WriteBody {
    path: String,
    content: String,
}

pub async fn write_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<WriteBody>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        write_file(&state.cfg.fs_root, &body.path, body.content).await?,
    ))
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

pub async fn branch_status_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<DirQ>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(git_branch_status(&state.cfg.fs_root, &q.dir).await?))
}

pub async fn branch_diff_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<DirPathQ>,
) -> Result<Json<Value>, ApiError> {
    Ok(Json(
        git_branch_diff(&state.cfg.fs_root, &q.dir, &q.path).await?,
    ))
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

fn expand_home(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~") {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        format!("{home}{rest}")
    } else {
        path.to_string()
    }
}

/// Expand `~`, canonicalise (resolving symlinks), and require the result to
/// stay under `root`. Shared confinement primitive (plugins.rs reuses it for
/// project dirs).
pub(crate) fn resolve(root: &Path, path: &str) -> Result<PathBuf, FsError> {
    let p = PathBuf::from(expand_home(path));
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

/// Write a text file (Settings editors). Existing files are canonicalised the
/// usual way; a new file's deepest *existing* ancestor is canonicalised and
/// confined instead (the file itself can't be), with `.`/`..` components
/// rejected outright, then missing directories are created.
pub async fn write_file(root: &Path, path: &str, content: String) -> Result<Value, FsError> {
    let (root, path) = (root.to_path_buf(), path.to_string());
    tokio::task::spawn_blocking(move || write_file_sync(&root, &path, &content))
        .await
        .map_err(|e| FsError::Io(e.to_string()))?
}

fn write_file_sync(root: &Path, path: &str, content: &str) -> Result<Value, FsError> {
    if content.len() > MAX_READ_BYTES {
        return Err(FsError::Io(format!(
            "content exceeds the {} byte limit",
            MAX_READ_BYTES
        )));
    }
    let p = PathBuf::from(expand_home(path));
    let target = match std::fs::canonicalize(&p) {
        Ok(canon) => {
            if !canon.starts_with(root) {
                return Err(FsError::Forbidden(p.display().to_string()));
            }
            if canon.is_dir() {
                return Err(FsError::Io("path is a directory".into()));
            }
            canon
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => new_file_target(root, &p)?,
        Err(e) => return Err(FsError::io(e)),
    };
    std::fs::write(&target, content).map_err(FsError::io)?;
    Ok(json!({ "path": target.display().to_string() }))
}

/// Whether `path` lies under `root`, for paths that may not exist yet — the
/// question `write_file` answers implicitly. Used by the API-grant policy
/// layer to decide which workspace an fs/git request belongs to, so it must
/// accept a new file inside the root while still refusing `..` escapes.
/// Read-only: unlike [`new_file_target`] it creates nothing.
pub(crate) fn contains(root: &Path, path: &str) -> bool {
    use std::path::Component;
    let p = PathBuf::from(expand_home(path));
    if let Ok(canon) = std::fs::canonicalize(&p) {
        return canon.starts_with(root);
    }
    // Not there yet: the deepest existing ancestor decides, and only for a
    // lexically clean absolute path (canonicalising an ancestor cannot undo
    // a `..` further down).
    if !p.is_absolute()
        || p.components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
    {
        return false;
    }
    let mut existing = p.as_path();
    while !existing.exists() {
        match existing.parent() {
            Some(parent) => existing = parent,
            None => return false,
        }
    }
    std::fs::canonicalize(existing).is_ok_and(|canon| canon.starts_with(root))
}

/// Confine a not-yet-existing file path: no relative/`.`/`..` forms, deepest
/// existing ancestor must canonicalise under `root` (symlink-safe); missing
/// intermediate directories are then created.
fn new_file_target(root: &Path, p: &Path) -> Result<PathBuf, FsError> {
    use std::path::Component;
    let lexically_clean = p.is_absolute()
        && !p
            .components()
            .any(|c| matches!(c, Component::ParentDir | Component::CurDir));
    if !lexically_clean {
        return Err(FsError::Forbidden(p.display().to_string()));
    }
    let mut existing = p
        .parent()
        .ok_or_else(|| FsError::Forbidden(p.display().to_string()))?;
    while !existing.exists() {
        existing = existing
            .parent()
            .ok_or_else(|| FsError::Forbidden(p.display().to_string()))?;
    }
    let canon_anc = std::fs::canonicalize(existing).map_err(FsError::io)?;
    if !canon_anc.starts_with(root) {
        return Err(FsError::Forbidden(p.display().to_string()));
    }
    let rest = p
        .strip_prefix(existing)
        .map_err(|_| FsError::Forbidden(p.display().to_string()))?;
    let target = canon_anc.join(rest);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(FsError::io)?;
    }
    Ok(target)
}

/* -------------------------------- git ----------------------------------- */

const GIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

async fn git(dir: &Path, args: &[&str]) -> Result<std::process::Output, FsError> {
    let mut cmd = tokio::process::Command::new("git");
    cmd.arg("-C").arg(dir).args(args).kill_on_drop(true);
    // A malformed `GIT_CONFIG_*` set inherited by the bridge would make every
    // one of these refuse to run, so the file browser's git status and branch
    // diffs would report "not a repo" for a repo that is fine
    // (t-51e53d5a3f64).
    crate::gitcred::guard_command_env(
        &mut cmd,
        &format!("files git {}", args.first().copied().unwrap_or("")),
        &[],
    );
    let run = cmd.output();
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

/// The branch's merge base with the default branch: prefers the remote-
/// tracking ref (`origin/<default>`) so a stale local default doesn't skew
/// the diff. Returns `(base_branch, merge_base_sha)`.
async fn merge_base_with_default(dir: &Path) -> Result<(String, String), FsError> {
    let default = crate::gitrepo::default_branch(dir)
        .await
        .map_err(|e| FsError::Io(format!("{e:?}")))?;
    let remote = format!("refs/remotes/origin/{default}");
    let base_branch = if git(dir, &["rev-parse", "--verify", "--quiet", &remote])
        .await?
        .status
        .success()
    {
        format!("origin/{default}")
    } else {
        default
    };
    let out = git(dir, &["merge-base", "HEAD", &base_branch]).await?;
    if !out.status.success() {
        return Err(FsError::Io(format!(
            "no merge base between HEAD and {base_branch}"
        )));
    }
    let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
    Ok((base_branch, sha))
}

/// Branch-vs-default status: everything that would land if this checkout's
/// branch merged right now — committed changes since the merge base AND the
/// working tree (`git diff --name-status <merge-base>` diffs the working
/// tree, not HEAD), plus untracked files.
pub async fn git_branch_status(root: &Path, dir: &str) -> Result<Value, FsError> {
    let dir = resolve(root, dir)?;
    let probe = git(&dir, &["rev-parse", "--show-toplevel"]).await?;
    if !probe.status.success() {
        return Ok(json!({ "is_repo": false, "base_branch": Value::Null, "files": [] }));
    }
    let (base_branch, base) = merge_base_with_default(&dir).await?;

    let out = git(&dir, &["diff", "--name-status", "-M", &base]).await?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut files = parse_name_status(&text);
    let out = git(&dir, &["status", "--porcelain=v1", "--untracked-files=all"]).await?;
    let text = String::from_utf8_lossy(&out.stdout);
    for line in text.lines() {
        if let Some(path) = line.strip_prefix("?? ") {
            files.push(json!({ "path": path, "status": "untracked" }));
        }
    }

    let (mut ahead, mut behind) = (0u64, 0u64);
    let range = format!("{base_branch}...HEAD");
    let out = git(&dir, &["rev-list", "--left-right", "--count", &range]).await?;
    if out.status.success() {
        let counts = String::from_utf8_lossy(&out.stdout);
        let mut parts = counts.split_whitespace();
        behind = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
        ahead = parts.next().and_then(|v| v.parse().ok()).unwrap_or(0);
    }

    Ok(json!({
        "is_repo": true,
        "base_branch": base_branch,
        "merge_base": base,
        "ahead": ahead,
        "behind": behind,
        "files": files,
    }))
}

/// Parse `git diff --name-status` lines (`M\tpath`, `R100\told\tnew`, …),
/// keeping the new path for renames/copies.
fn parse_name_status(text: &str) -> Vec<Value> {
    let mut files = Vec::new();
    for line in text.lines() {
        let mut cols = line.split('\t');
        let Some(code) = cols.next().filter(|c| !c.is_empty()) else {
            continue;
        };
        let Some(path) = cols.next_back() else {
            continue;
        };
        let status = match &code[0..1] {
            "A" => "added",
            "D" => "deleted",
            "R" => "renamed",
            "C" => "copied",
            "U" => "conflict",
            _ => "modified",
        };
        files.push(json!({ "path": path, "status": status }));
    }
    files
}

/// Unified diff for one file against the merge base with the default branch.
/// Untracked files diff against /dev/null (same as git_diff).
pub async fn git_branch_diff(root: &Path, dir: &str, path: &str) -> Result<Value, FsError> {
    let dir = resolve(root, dir)?;
    check_rel_path(path)?;
    let tracked = git(&dir, &["ls-files", "--error-unmatch", "--", path]).await?;
    let out = if tracked.status.success() {
        let (_, base) = merge_base_with_default(&dir).await?;
        git(&dir, &["diff", &base, "--", path]).await?
    } else {
        git(&dir, &["diff", "--no-index", "--", "/dev/null", path]).await?
    };
    Ok(json!({ "diff": String::from_utf8_lossy(&out.stdout) }))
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
        let root = std::env::temp_dir().join(format!("aciddog-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::fs::canonicalize(&root).unwrap()
    }

    #[test]
    fn contains_accepts_new_paths_under_the_root_and_refuses_escapes() {
        let root = test_root("contains");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/f.txt"), "x").unwrap();

        // Existing file and directory.
        assert!(contains(&root, root.join("sub/f.txt").to_str().unwrap()));
        assert!(contains(&root, root.to_str().unwrap()));
        // A file that doesn't exist yet — `fs/write` creates these, so the
        // policy layer must still place it in the right workspace.
        assert!(contains(&root, root.join("sub/new.txt").to_str().unwrap()));
        assert!(contains(
            &root,
            root.join("brand/new/deep.txt").to_str().unwrap()
        ));

        // Outside the root, existing or not.
        assert!(!contains(&root, "/etc/passwd"));
        assert!(!contains(&root, "/etc/definitely-not-here.txt"));
        // `..` cannot be laundered through a non-existent leaf.
        assert!(!contains(
            &root,
            root.join("sub/../../escape.txt").to_str().unwrap()
        ));
        // Relative paths are refused outright.
        assert!(!contains(&root, "sub/new.txt"));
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
    fn write_updates_an_existing_file() {
        let root = test_root("write-existing");
        std::fs::write(root.join("f.txt"), "old").unwrap();
        write_file_sync(&root, root.join("f.txt").to_str().unwrap(), "new").unwrap();
        assert_eq!(std::fs::read_to_string(root.join("f.txt")).unwrap(), "new");
    }

    #[test]
    fn write_creates_a_new_file_with_missing_dirs() {
        let root = test_root("write-new");
        let path = root.join("a/b/c.json");
        write_file_sync(&root, path.to_str().unwrap(), "{}").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{}");
    }

    #[test]
    fn write_rejects_paths_outside_the_root() {
        let root = test_root("write-outside");
        assert!(matches!(
            write_file_sync(&root, "/etc/evil", "x"),
            Err(FsError::Forbidden(_))
        ));
    }

    #[test]
    fn write_rejects_dotdot_in_new_paths() {
        let root = test_root("write-dotdot");
        let sneaky = format!("{}/missing/../../evil.txt", root.display());
        assert!(matches!(
            write_file_sync(&root, &sneaky, "x"),
            Err(FsError::Forbidden(_))
        ));
    }

    #[test]
    fn write_rejects_symlink_ancestor_escapes() {
        let root = test_root("write-symlink");
        std::os::unix::fs::symlink("/tmp", root.join("link")).unwrap();
        // /tmp exists but is outside root — the canonicalised ancestor check
        // must catch it for both existing and to-be-created files.
        let out = write_file_sync(&root, root.join("link/deep/x.txt").to_str().unwrap(), "x");
        assert!(matches!(out, Err(FsError::Forbidden(_))));
    }

    #[test]
    fn write_rejects_directories_and_oversize() {
        let root = test_root("write-misc");
        std::fs::create_dir(root.join("d")).unwrap();
        assert!(matches!(
            write_file_sync(&root, root.join("d").to_str().unwrap(), "x"),
            Err(FsError::Io(_))
        ));
        let big = "x".repeat(MAX_READ_BYTES + 1);
        assert!(matches!(
            write_file_sync(&root, root.join("f").to_str().unwrap(), &big),
            Err(FsError::Io(_))
        ));
    }

    #[test]
    fn parse_name_status_maps_codes_and_rename_paths() {
        let text = "M\tsrc/a.rs\nA\tnew.rs\nD\tgone.rs\nR100\told.rs\tnew-name.rs\nT\tmode.rs\n";
        let files = parse_name_status(text);
        assert_eq!(files.len(), 5);
        assert_eq!(files[0]["status"], "modified");
        assert_eq!(files[1]["status"], "added");
        assert_eq!(files[2]["status"], "deleted");
        assert_eq!(files[3]["status"], "renamed");
        assert_eq!(files[3]["path"], "new-name.rs");
        assert_eq!(files[4]["status"], "modified");
    }

    /// Fixture git, through the same guard production git goes through. Not
    /// belt and braces: these helpers are why a truncated `GIT_CONFIG_*` set
    /// in the *test runner's own* environment reddened 18 suites and read as a
    /// code regression, which is half of what sent t-51e53d5a3f64's triage the
    /// wrong way. A test that fails because of the shell it was started from
    /// is a test that lies.
    async fn sh_git(dir: &Path, args: &[&str]) {
        let mut cmd = tokio::process::Command::new("git");
        cmd.arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t");
        crate::gitcred::guard_command_env(&mut cmd, "fixture git", &[]);
        let out = cmd.output().await.unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[tokio::test]
    async fn branch_status_includes_commits_working_tree_and_untracked() {
        let root = test_root("branch-status");
        let repo = root.join("r");
        std::fs::create_dir_all(&repo).unwrap();
        sh_git(&repo, &["init", "-b", "main"]).await;
        std::fs::write(repo.join("base.txt"), "base\n").unwrap();
        sh_git(&repo, &["add", "."]).await;
        sh_git(&repo, &["commit", "-m", "init"]).await;

        // Feature branch: one committed file, one uncommitted edit, one untracked.
        sh_git(&repo, &["checkout", "-b", "feat"]).await;
        std::fs::write(repo.join("committed.txt"), "c\n").unwrap();
        sh_git(&repo, &["add", "committed.txt"]).await;
        sh_git(&repo, &["commit", "-m", "feat"]).await;
        std::fs::write(repo.join("base.txt"), "edited\n").unwrap();
        std::fs::write(repo.join("untracked.txt"), "u\n").unwrap();

        let dir = repo.display().to_string();
        let status = git_branch_status(&root, &dir).await.unwrap();
        assert_eq!(status["is_repo"], true);
        assert_eq!(status["base_branch"], "main");
        assert_eq!(status["ahead"], 1);
        let files: Vec<(String, String)> = status["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| {
                (
                    f["path"].as_str().unwrap().to_string(),
                    f["status"].as_str().unwrap().to_string(),
                )
            })
            .collect();
        assert!(files.contains(&("committed.txt".into(), "added".into())));
        assert!(files.contains(&("base.txt".into(), "modified".into())));
        assert!(files.contains(&("untracked.txt".into(), "untracked".into())));

        // Branch diff shows the committed file's content (vs HEAD would not).
        let diff = git_branch_diff(&root, &dir, "committed.txt").await.unwrap();
        assert!(diff["diff"].as_str().unwrap().contains("+c"));
        let diff = git_branch_diff(&root, &dir, "untracked.txt").await.unwrap();
        assert!(diff["diff"].as_str().unwrap().contains("+u"));

        // On the default branch itself: merge base == HEAD → uncommitted only.
        sh_git(&repo, &["stash", "--include-untracked"]).await;
        sh_git(&repo, &["checkout", "main"]).await;
        let status = git_branch_status(&root, &dir).await.unwrap();
        assert_eq!(status["ahead"], 0);
        assert_eq!(status["files"].as_array().unwrap().len(), 0);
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
