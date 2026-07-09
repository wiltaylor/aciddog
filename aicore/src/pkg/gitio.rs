//! Git access by shelling out to the `git` CLI — auth (ssh agents,
//! credential helpers) comes for free. Wrapped here so a library backend
//! could replace it later.

use std::path::Path;
use std::process::Command;

use anyhow::{Context, Result, bail};

fn git(args: &[&str], cwd: Option<&Path>) -> Result<String> {
    let mut cmd = Command::new("git");
    if let Some(dir) = cwd {
        cmd.arg("-C").arg(dir);
    }
    cmd.args(args);
    let out = cmd
        .output()
        .context("failed to run git (is it installed?)")?;
    if !out.status.success() {
        bail!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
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
