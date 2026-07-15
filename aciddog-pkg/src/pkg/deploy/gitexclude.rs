//! Hide project-scope deployed artifacts from `git status` when the deploy
//! root is inside a git work tree (a repo checkout or one of its worktrees).
//!
//! Patterns go into the repo's common-dir `info/exclude` — shared by every
//! worktree, never a tracked `.gitignore` — under a marker comment. Exclusion
//! has no effect on already-tracked files, so committing a deployed path on
//! purpose still works. Undeploy leaves the lines in place (harmless, and
//! removing them risks clobbering hand edits).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub const MARKER: &str = "# aciddog-pkg deployed packages";

fn git_out(root: &Path, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Append missing exclude patterns covering the given deploy destinations.
/// Destinations are reduced to their first path component under the project
/// root (e.g. `/.claude/`, `/.mcp.json`) so the exclude list stays stable
/// across package changes. No-op outside a git work tree. Returns the number
/// of patterns added.
pub fn ensure_excluded(project_root: &Path, dests: &[PathBuf]) -> Result<usize> {
    let Some(toplevel) = git_out(project_root, &["rev-parse", "--show-toplevel"]) else {
        return Ok(0); // not a git work tree (e.g. a plain workspace root)
    };
    let Some(common) = git_out(project_root, &["rev-parse", "--git-common-dir"]) else {
        return Ok(0);
    };
    let toplevel = PathBuf::from(&toplevel)
        .canonicalize()
        .unwrap_or_else(|_| PathBuf::from(&toplevel));
    let common = {
        let c = PathBuf::from(common);
        if c.is_absolute() {
            c
        } else {
            project_root.join(c)
        }
    };

    let mut patterns: BTreeSet<String> = BTreeSet::new();
    for dst in dests {
        let Ok(rel_root) = dst.strip_prefix(project_root) else {
            continue; // e.g. an omp global-config write — not the repo's concern
        };
        let Some(first) = rel_root.components().next() else {
            continue;
        };
        let entry = project_root.join(first.as_os_str());
        let canonical = entry.canonicalize().unwrap_or_else(|_| entry.clone());
        let Ok(rel_top) = canonical.strip_prefix(&toplevel) else {
            continue;
        };
        let mut pat = format!("/{}", rel_top.display());
        if entry.is_dir() {
            pat.push('/');
        }
        patterns.insert(pat);
    }
    if patterns.is_empty() {
        return Ok(0);
    }

    let exclude = common.join("info/exclude");
    let current = std::fs::read_to_string(&exclude).unwrap_or_default();
    let existing: BTreeSet<String> = current.lines().map(|l| l.trim().to_string()).collect();
    let missing: Vec<String> = patterns
        .into_iter()
        .filter(|p| !existing.contains(p.as_str()))
        .collect();
    if missing.is_empty() {
        return Ok(0);
    }

    let mut content = current;
    if !content.is_empty() && !content.ends_with('\n') {
        content.push('\n');
    }
    if !existing.contains(MARKER) {
        content.push_str(MARKER);
        content.push('\n');
    }
    for p in &missing {
        content.push_str(p);
        content.push('\n');
    }
    if let Some(parent) = exclude.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&exclude, &content)
        .with_context(|| format!("failed to write {}", exclude.display()))?;
    Ok(missing.len())
}
