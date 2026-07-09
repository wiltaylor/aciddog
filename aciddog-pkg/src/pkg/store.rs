//! Local cache (git clones) and immutable package store.

use std::path::{Path, PathBuf};

use anyhow::Result;

use super::gitio;
use crate::dirs::Dirs;

/// Cache directory for a git URL: content-addressed so renames don't matter.
pub fn cache_dir(dirs: &Dirs, url: &str) -> PathBuf {
    let hash = super::deploy::state::sha256_hex(url.as_bytes());
    dirs.git_cache().join(&hash[..16])
}

/// Clone if absent, else leave as-is (use `gitio::fetch` to refresh).
pub fn ensure_cloned(dirs: &Dirs, url: &str) -> Result<PathBuf> {
    let dir = cache_dir(dirs, url);
    if !dir.join(".git").exists() {
        gitio::clone(url, &dir)?;
    }
    Ok(dir)
}

/// Immutable store path for a package at a revision.
pub fn store_dir(dirs: &Dirs, pkg: &str, rev: &str) -> PathBuf {
    let short = &rev[..rev.len().min(12)];
    dirs.store().join(format!("{pkg}@{short}"))
}

/// Materialize a package (a subdir of a repo at a rev) into the store.
/// Idempotent: an existing store entry is trusted (immutable).
pub fn materialize(
    dirs: &Dirs,
    pkg: &str,
    repo_cache: &Path,
    rev: &str,
    subdir: Option<&str>,
) -> Result<PathBuf> {
    let dst = store_dir(dirs, pkg, rev);
    if dst.join("package.wcl").exists() {
        return Ok(dst);
    }
    gitio::export(repo_cache, rev, subdir, &dst)?;
    Ok(dst)
}

pub fn remove_store_entries(dirs: &Dirs, pkg: &str) -> Result<()> {
    let store = dirs.store();
    let Ok(entries) = std::fs::read_dir(&store) else {
        return Ok(());
    };
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if name.starts_with(&format!("{pkg}@")) {
            std::fs::remove_dir_all(e.path())?;
        }
    }
    Ok(())
}
