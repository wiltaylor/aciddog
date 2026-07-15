//! Git access by shelling out to the `git` CLI — auth (ssh agents,
//! credential helpers) comes for free. Wrapped here so a library backend
//! could replace it later.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

fn git(args: &[&str], cwd: Option<&Path>) -> Result<String> {
    let (ok, out) = git_status(args, cwd)?;
    if !ok {
        bail!("git {} failed: {}", args.join(" "), out.trim());
    }
    Ok(out)
}

/// Like `git()` but reports a non-zero exit instead of failing — some
/// commands answer questions through their exit code (`diff --quiet`,
/// `rev-parse --verify`). Returns (success, stdout-or-stderr).
fn git_status(args: &[&str], cwd: Option<&Path>) -> Result<(bool, String)> {
    let mut cmd = Command::new("git");
    if let Some(dir) = cwd {
        cmd.arg("-C").arg(dir);
    }
    // Never prompt for credentials — fail with git's own message instead.
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.args(args);
    let out = cmd
        .output()
        .context("failed to run git (is it installed?)")?;
    let text = if out.status.success() {
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    } else {
        String::from_utf8_lossy(&out.stderr).trim().to_string()
    };
    Ok((out.status.success(), text))
}

pub fn clone(url: &str, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    git(&["clone", "--quiet", url, &dst.display().to_string()], None)?;
    Ok(())
}

pub fn fetch(repo: &Path) -> Result<()> {
    git(
        &["fetch", "--quiet", "--tags", "--force", "origin"],
        Some(repo),
    )?;
    // The cache clone's worktree is machine-owned and only ever READ
    // (repo.wcl manifests; `git archive` exports are rev-based) — keep it at
    // the remote head, or upstream manifest changes stay invisible forever
    // (fetch alone never moves a checkout). Repos cloned while empty have no
    // origin/HEAD symref yet; re-derive it first. Best-effort: an
    // empty-still repo just stays empty.
    let _ = git(&["remote", "set-head", "origin", "--auto"], Some(repo));
    if let Ok(head) = rev_parse(repo, "origin/HEAD") {
        let _ = git(&["reset", "--hard", "--quiet", &head], Some(repo));
    }
    Ok(())
}

pub fn rev_parse(repo: &Path, rev: &str) -> Result<String> {
    git(&["rev-parse", &format!("{rev}^{{commit}}")], Some(repo))
}

/// Head of the remote default branch (falls back to local HEAD).
pub fn default_head(repo: &Path) -> Result<String> {
    rev_parse(repo, "origin/HEAD").or_else(|_| rev_parse(repo, "HEAD"))
}

pub fn tags(repo: &Path) -> Result<Vec<String>> {
    Ok(git(&["tag", "--list"], Some(repo))?
        .lines()
        .map(str::to_string)
        .filter(|s| !s.is_empty())
        .collect())
}

/// Newest semver tag (vX.Y.Z or X.Y.Z), if any.
pub fn newest_semver_tag(repo: &Path) -> Result<Option<String>> {
    let mut best: Option<(semver::Version, String)> = None;
    for tag in tags(repo)? {
        let candidate = tag.strip_prefix('v').unwrap_or(&tag);
        if let Ok(v) = semver::Version::parse(candidate)
            && best.as_ref().is_none_or(|(b, _)| v > *b)
        {
            best = Some((v, tag.clone()));
        }
    }
    Ok(best.map(|(_, t)| t))
}

/// The remote default branch name ("main"/"master"/…), from origin/HEAD,
/// falling back to whichever conventional name resolves.
pub fn default_branch(repo: &Path) -> Result<String> {
    if let Ok(sym) = git(
        &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        Some(repo),
    ) && let Some(branch) = sym.strip_prefix("origin/")
    {
        return Ok(branch.to_string());
    }
    for candidate in ["main", "master", "trunk"] {
        if rev_parse(repo, &format!("origin/{candidate}")).is_ok() {
            return Ok(candidate.to_string());
        }
    }
    bail!("cannot determine the default branch of {}", repo.display());
}

/// Add a detached worktree at `dst` checked out at `rev` (prunes stale
/// registrations from crashed runs first).
pub fn worktree_add(repo: &Path, dst: &Path, rev: &str) -> Result<()> {
    let _ = git(&["worktree", "prune"], Some(repo));
    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)?;
    }
    git(
        &[
            "worktree",
            "add",
            "--detach",
            &dst.display().to_string(),
            rev,
        ],
        Some(repo),
    )?;
    Ok(())
}

/// Best-effort worktree cleanup — used from drop guards.
pub fn worktree_remove(repo: &Path, dst: &Path) {
    let _ = git(
        &["worktree", "remove", "--force", &dst.display().to_string()],
        Some(repo),
    );
}

/// Stage everything under `pathspec` (relative to the worktree root).
pub fn add_all(worktree: &Path, pathspec: &str) -> Result<()> {
    git(&["add", "-A", "--", pathspec], Some(worktree))?;
    Ok(())
}

pub fn has_staged_changes(worktree: &Path) -> Result<bool> {
    let (clean, _) = git_status(&["diff", "--cached", "--quiet"], Some(worktree))?;
    Ok(!clean)
}

/// Commit staged changes; returns the new commit sha. When the repo has no
/// configured identity, fall back to `ACIDDOG_PKG_GIT_NAME`/`_EMAIL` or a
/// tool identity — a promote must not fail on a machine without .gitconfig.
pub fn commit(worktree: &Path, message: &str) -> Result<String> {
    let has_identity = git(&["config", "user.email"], Some(worktree))
        .map(|v| !v.is_empty())
        .unwrap_or(false);
    let name = std::env::var("ACIDDOG_PKG_GIT_NAME").unwrap_or_else(|_| "aciddog-pkg".into());
    let email =
        std::env::var("ACIDDOG_PKG_GIT_EMAIL").unwrap_or_else(|_| "aciddog-pkg@localhost".into());
    let name_cfg = format!("user.name={name}");
    let email_cfg = format!("user.email={email}");
    let mut args: Vec<&str> = Vec::new();
    if !has_identity {
        args.extend(["-c", &name_cfg, "-c", &email_cfg]);
    }
    args.extend(["commit", "--quiet", "-m", message]);
    git(&args, Some(worktree))?;
    rev_parse(worktree, "HEAD")
}

/// Changed paths (staged, unstaged and untracked) relative to the repo
/// root. `-z` output: NUL-separated, unquoted; rename entries carry the new
/// path first and the old path as a following NUL field. Uses an untrimmed
/// read: porcelain status columns may BE spaces (" M path") and `git()`'s
/// trim would eat the first entry's status field.
pub fn status_porcelain(repo: &Path) -> Result<Vec<String>> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo);
    cmd.env("GIT_TERMINAL_PROMPT", "0");
    cmd.args(["status", "--porcelain", "-z"]);
    let out = cmd
        .output()
        .context("failed to run git (is it installed?)")?;
    if !out.status.success() {
        bail!(
            "git status failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let raw = String::from_utf8_lossy(&out.stdout).to_string();
    let mut out = Vec::new();
    let mut fields = raw.split('\0').filter(|s| !s.is_empty());
    while let Some(entry) = fields.next() {
        if entry.len() < 4 {
            continue;
        }
        let (status, path) = entry.split_at(3);
        out.push(path.to_string());
        if status.starts_with('R') || status.starts_with('C') {
            fields.next(); // the rename/copy source path — not a change site
        }
    }
    Ok(out)
}

pub fn tag_exists(repo: &Path, name: &str) -> Result<bool> {
    let (ok, _) = git_status(
        &[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/tags/{name}"),
        ],
        Some(repo),
    )?;
    Ok(ok)
}

pub fn tag(repo: &Path, name: &str, rev: &str) -> Result<()> {
    git(&["tag", name, rev], Some(repo))?;
    Ok(())
}

/// Push refspecs to origin in one call (branch + tag land atomically enough
/// for our purposes; a rejected push leaves the remote untouched).
pub fn push(repo: &Path, refspecs: &[&str]) -> Result<()> {
    let mut args = vec!["push", "--quiet", "origin"];
    args.extend(refspecs);
    git(&args, Some(repo))?;
    Ok(())
}

/// Materialize `subdir` (or the whole tree) at `rev` into `dst` using
/// git archive | tar.
pub fn export(repo: &Path, rev: &str, subdir: Option<&str>, dst: &Path) -> Result<()> {
    std::fs::create_dir_all(dst)?;
    let mut archive = Command::new("git");
    archive
        .arg("-C")
        .arg(repo)
        .args(["archive", "--format=tar", rev]);
    if let Some(sub) = subdir {
        archive.arg(sub);
    }
    let archive = archive.output().context("git archive failed to run")?;
    if !archive.status.success() {
        bail!(
            "git archive {rev} failed: {}",
            String::from_utf8_lossy(&archive.stderr).trim()
        );
    }

    let mut tar = Command::new("tar");
    tar.arg("-x");
    if let Some(sub) = subdir {
        // Strip the subdir prefix so the package lands at dst root.
        let depth = Path::new(sub).components().count();
        tar.arg(format!("--strip-components={depth}"));
    }
    tar.arg("-C").arg(dst);
    tar.stdin(std::process::Stdio::piped());
    let mut child = tar.spawn().context("tar failed to run")?;
    use std::io::Write;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&archive.stdout)
        .context("failed to pipe archive to tar")?;
    let status = child.wait()?;
    if !status.success() {
        bail!("tar extract failed");
    }
    Ok(())
}
