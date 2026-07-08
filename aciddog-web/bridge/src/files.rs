//! Read-only filesystem + git helpers for the Files browser tab. Single-user
//! trusted container: these read whatever the bridge process can, after
//! canonicalising the requested path.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

const MAX_ENTRIES: usize = 2000;
const MAX_READ_BYTES: usize = 2 * 1024 * 1024;

pub enum FsError {
    NotFound(String),
    Io(String),
}

impl FsError {
    fn io(e: std::io::Error) -> Self {
        FsError::Io(e.to_string())
    }
}

/// Resolve `~` and make the path absolute (best-effort; missing paths error).
fn resolve(path: &str) -> PathBuf {
    let expanded = if let Some(rest) = path.strip_prefix("~") {
        let home = std::env::var("HOME").unwrap_or_else(|_| "/".into());
        format!("{home}{rest}")
    } else {
        path.to_string()
    };
    PathBuf::from(expanded)
}

/// List a directory: dirs first, then files, each `{name, type, size}`.
pub fn list_dir(path: &str) -> Result<Value, FsError> {
    let dir = resolve(path);
    let read = std::fs::read_dir(&dir).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => FsError::NotFound(dir.display().to_string()),
        _ => FsError::io(e),
    })?;

    let mut entries: Vec<(bool, String, u64)> = Vec::new();
    for item in read.take(MAX_ENTRIES).flatten() {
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
        "path": canonical_str(&dir),
        "entries": out,
    }))
}

/// Read a text file (capped). Binary/oversize is flagged with no content.
pub fn read_file(path: &str) -> Result<Value, FsError> {
    let file = resolve(path);
    let meta = std::fs::metadata(&file).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => FsError::NotFound(file.display().to_string()),
        _ => FsError::io(e),
    })?;
    if meta.is_dir() {
        return Err(FsError::Io("path is a directory".into()));
    }

    let bytes = std::fs::read(&file).map_err(FsError::io)?;
    let truncated = bytes.len() > MAX_READ_BYTES;
    let slice = &bytes[..bytes.len().min(MAX_READ_BYTES)];
    let binary = slice.contains(&0) || std::str::from_utf8(slice).is_err();

    Ok(json!({
        "path": canonical_str(&file),
        "content": if binary { Value::Null } else { json!(String::from_utf8_lossy(slice)) },
        "truncated": truncated,
        "binary": binary,
    }))
}

fn canonical_str(p: &Path) -> String {
    std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .display()
        .to_string()
}

/* -------------------------------- git ----------------------------------- */

async fn git(dir: &str, args: &[&str]) -> Result<std::process::Output, FsError> {
    tokio::process::Command::new("git")
        .arg("-C")
        .arg(resolve(dir))
        .args(args)
        .output()
        .await
        .map_err(FsError::io)
}

/// Repo root + changed files (porcelain). `is_repo:false` outside a repo.
pub async fn git_status(dir: &str) -> Result<Value, FsError> {
    let root = git(dir, &["rev-parse", "--show-toplevel"]).await?;
    if !root.status.success() {
        return Ok(json!({ "is_repo": false, "root": Value::Null, "files": [] }));
    }
    let root_path = String::from_utf8_lossy(&root.stdout).trim().to_string();

    let out = git(dir, &["status", "--porcelain=v1", "--untracked-files=all"]).await?;
    let text = String::from_utf8_lossy(&out.stdout);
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
        let status = if x == "?" { "untracked" } else { git_code(x, y) };
        files.push(json!({
            "path": path,
            "status": status,
            "staged": x != " " && x != "?",
        }));
    }

    Ok(json!({ "is_repo": true, "root": root_path, "files": files }))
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

/// Unified diff for one file. Untracked files diff against /dev/null.
pub async fn git_diff(dir: &str, path: &str) -> Result<Value, FsError> {
    // untracked? then `git diff HEAD` won't show it — diff against /dev/null.
    let tracked = git(dir, &["ls-files", "--error-unmatch", "--", path]).await?;
    let out = if tracked.status.success() {
        git(dir, &["diff", "HEAD", "--", path]).await?
    } else {
        git(dir, &["diff", "--no-index", "--", "/dev/null", path]).await?
    };
    // `--no-index` returns exit 1 when there is a diff; that's fine.
    Ok(json!({ "diff": String::from_utf8_lossy(&out.stdout) }))
}
