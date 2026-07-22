//! Promote local package edits upstream: copy a deployed package's modified
//! files back onto its source in the package repo, bump the version, commit,
//! tag, push, and re-point the lockfile at the new revision so the local
//! drift status returns to clean without touching the just-promoted files.
//!
//! Only file-backed components round-trip (skills, agents, commands, hook
//! scripts). Settings/MCP fragments merge into shared files and polyfill
//! output is generated — both are excluded by construction (they carry no
//! dest→src mapping).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::deploy::status::{ChangeKind, DriftState, package_status};
use super::model::load;
use super::ops::{Ctx, deploy_one};
use super::resolve::{self, PackageSource};
use super::{gitio, store};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bump {
    Patch,
    Minor,
    Major,
    None,
}

impl Bump {
    pub fn parse(s: &str) -> Option<Bump> {
        match s {
            "patch" => Some(Bump::Patch),
            "minor" => Some(Bump::Minor),
            "major" => Some(Bump::Major),
            "none" => Some(Bump::None),
            _ => None,
        }
    }

    pub(crate) fn apply(&self, v: &semver::Version) -> semver::Version {
        match self {
            Bump::Patch => semver::Version::new(v.major, v.minor, v.patch + 1),
            Bump::Minor => semver::Version::new(v.major, v.minor + 1, 0),
            Bump::Major => semver::Version::new(v.major + 1, 0, 0),
            Bump::None => v.clone(),
        }
    }
}

pub struct PromoteOpts {
    pub bump: Bump,
    pub message: Option<String>,
    pub dry_run: bool,
    /// Skip the "upstream moved since install" guard.
    pub stale_ok: bool,
}

/// Always-cleanup guard for the temporary promote worktree.
struct WorktreeGuard {
    repo: PathBuf,
    dir: PathBuf,
}

impl Drop for WorktreeGuard {
    fn drop(&mut self) {
        gitio::worktree_remove(&self.repo, &self.dir);
    }
}

pub fn promote(ctx: &Ctx, name: &str, opts: &PromoteOpts) -> Result<()> {
    // 1. What changed, and is it promotable?
    let statuses = package_status(ctx, &[name.to_string()])?;
    let status = statuses.first().context("no status for package")?;
    match status.state {
        DriftState::Clean => {
            println!("{name} is clean — nothing to promote");
            return Ok(());
        }
        DriftState::NotDeployed => bail!("{name} is not deployed at this scope"),
        DriftState::StaleDeploy => bail!(
            "{name} is deployed at version {} but the lockfile records {} — \
             redeploy first (`aciddog-pkg deploy {name}`), then promote",
            statuses[0].version,
            status.version,
        ),
        DriftState::Modified => {}
    }
    if !status.conflicts.is_empty() {
        bail!(
            "cannot promote {name}: deployed copies of {} diverged from each other — \
             make them identical first",
            status.conflicts.join(", ")
        );
    }
    let promotable: Vec<_> = status.changes.iter().filter(|c| c.promotable()).collect();
    let skipped = status.changes.len() - promotable.len();
    if promotable.is_empty() {
        bail!(
            "{name} has local changes, but only to generated or merged content \
             (settings fragments, polyfill output) — nothing that can round-trip \
             back into the package source"
        );
    }
    // Dedupe by src: shared dests (pi/omp) produce one change per copy; the
    // conflict check above guarantees identical content, so any copy works.
    let mut by_src: std::collections::BTreeMap<&str, &super::deploy::status::FileChange> =
        Default::default();
    for c in &promotable {
        by_src.entry(c.src.as_deref().unwrap()).or_insert(c);
    }

    // 2. Where does this package live upstream?
    let repos = resolve::load_known_repos(ctx.dirs, true)?;
    let lock = resolve::read_lock(&ctx.lock_path())?;
    let entry = resolve::require_locked(&lock, name)?.clone();
    let refs = load::load_repo_refs(&resolve::repos_file(ctx.dirs))?;
    if refs
        .repos
        .iter()
        .any(|r| r.name == entry.repo && r.readonly)
    {
        bail!(
            "package '{name}' comes from read-only repo '{}' (built into this installation) — \
             its contents cannot be modified",
            entry.repo
        );
    }
    let (_, source) = resolve::find_package(&repos, &format!("{}/{name}", entry.repo))?;
    let (cache, subdir, branch) = match &source {
        PackageSource::InRepo { repo, path } => {
            let sub = path.trim_start_matches("./").trim_end_matches('/');
            let sub = Some(sub.to_string()).filter(|s| !s.is_empty() && s != ".");
            (repo.cache.clone(), sub, gitio::default_branch(&repo.cache)?)
        }
        PackageSource::External { decl, .. } => {
            if decl.tag.is_some() || decl.rev.is_some() {
                bail!(
                    "external '{name}' is pinned to a fixed {} in {}'s repo.wcl — promote \
                     the change there (update the pin) instead",
                    if decl.tag.is_some() { "tag" } else { "rev" },
                    entry.repo
                );
            }
            let cache = store::ensure_cloned(ctx.dirs, &decl.git)?;
            // Promote commits and pushes; refusing on a failed fetch beats
            // building the promotion on a stale base.
            gitio::fetch(&cache)
                .with_context(|| format!("failed to fetch external '{name}' ({})", decl.git))?;
            let sub = decl
                .path
                .as_deref()
                .map(|p| p.trim_start_matches("./").trim_end_matches('/').to_string())
                .filter(|s| !s.is_empty() && s != ".");
            let branch = match &decl.branch {
                Some(b) => b.clone(),
                None => gitio::default_branch(&cache)?,
            };
            (cache, sub, branch)
        }
    };

    // 3. Staleness guard: someone (a sibling workspace?) published a newer
    // resolvable revision since this install.
    let resolved = resolve::resolve(ctx.dirs, &repos, &format!("{}/{name}", entry.repo), None)?;
    if resolved.rev != entry.rev && !opts.stale_ok {
        bail!(
            "upstream {name} moved since this install ({} -> {}); run \
             `aciddog-pkg update {name}` first (your edits are kept as conflicts), \
             then re-promote — or pass --stale-ok to promote anyway",
            &entry.rev[..12],
            &resolved.rev[..12]
        );
    }

    // 4. A detached worktree on the branch head is the writable surface;
    // commits land in the cache's shared object DB.
    let wt_dir = ctx
        .dirs
        .cache
        .join("promote")
        .join(format!("{name}-{}", std::process::id()));
    gitio::worktree_add(&cache, &wt_dir, &format!("origin/{branch}"))?;
    let _guard = WorktreeGuard {
        repo: cache.clone(),
        dir: wt_dir.clone(),
    };
    let pkg_dir = match &subdir {
        Some(s) => wt_dir.join(s),
        None => wt_dir.clone(),
    };
    if !pkg_dir.join("package.wcl").is_file() {
        bail!(
            "package.wcl not found at {} on branch {branch}",
            pkg_dir.display()
        );
    }

    // 5. Apply the deployed edits onto the source tree.
    for (src, change) in &by_src {
        let target = resolve_pkg_rel(&pkg_dir, src)?;
        match change.kind {
            ChangeKind::Deleted => {
                let _ = std::fs::remove_file(&target);
            }
            ChangeKind::Modified | ChangeKind::Added => {
                let bytes = std::fs::read(&change.dest)
                    .with_context(|| format!("failed to read {}", change.dest))?;
                if let Some(parent) = target.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(&target, bytes)
                    .with_context(|| format!("failed to write {}", target.display()))?;
            }
        }
    }

    // 6. Version bump: a targeted edit of the hand-authored package.wcl (the
    // old value must match the locked manifest — never re-emit the file),
    // then a full manifest load as validation/lint of the user's edits too.
    let old_version = semver::Version::parse(&entry.version)
        .with_context(|| format!("{name} has a non-semver version '{}'", entry.version))?;
    let new_version = opts.bump.apply(&old_version);
    if opts.bump != Bump::None {
        bump_manifest_version(&pkg_dir.join("package.wcl"), &entry.version, &new_version)?;
    }
    let new_manifest = load::load_package(&pkg_dir)
        .context("the promoted package no longer lints — fix the edited files first")?;

    // 7. Tag style mirrors the repo's existing tags (resolution prefers the
    // newest semver tag, so an untagged promote would be invisible).
    let newest_tag = gitio::newest_semver_tag(&cache)?;
    let tag_name = match (&newest_tag, opts.bump) {
        (None, Bump::None) => None,
        (Some(t), _) if t.starts_with('v') => Some(format!("v{new_version}")),
        _ => Some(new_version.to_string()),
    };
    if let Some(tag) = &tag_name
        && gitio::tag_exists(&cache, tag)?
    {
        bail!("tag {tag} already exists upstream — pick a different --bump");
    }

    // 8. Stage + report; dry-run stops before any commit.
    gitio::add_all(&wt_dir, subdir.as_deref().unwrap_or("."))?;
    if !gitio::has_staged_changes(&wt_dir)? {
        println!("{name}: deployed edits match upstream byte-for-byte — nothing to promote");
        return Ok(());
    }
    println!("promoting {} file(s) from {name}:", by_src.len());
    for (src, change) in &by_src {
        println!(
            "  {} {src}",
            match change.kind {
                ChangeKind::Modified => "modified",
                ChangeKind::Added => "added",
                ChangeKind::Deleted => "deleted",
            }
        );
    }
    if skipped > 0 {
        println!("  ({skipped} non-promotable change(s) stay local)");
    }
    if opts.dry_run {
        println!(
            "dry run: would commit v{new_version}{} and push to origin/{branch}",
            tag_name
                .as_deref()
                .map(|t| format!(" (tag {t})"))
                .unwrap_or_default()
        );
        return Ok(());
    }

    // 9. Commit, tag, push (branch + tag in one call).
    let message = opts.message.clone().unwrap_or_else(|| {
        format!(
            "promote {name} v{new_version} ({} file(s) from a workspace deploy)",
            by_src.len()
        )
    });
    let sha = gitio::commit(&wt_dir, &message)?;
    let mut refspecs = vec![format!("{sha}:refs/heads/{branch}")];
    if let Some(tag) = &tag_name {
        gitio::tag(&cache, tag, &sha)?;
        refspecs.push(format!("refs/tags/{tag}"));
    }
    let refspec_refs: Vec<&str> = refspecs.iter().map(String::as_str).collect();
    gitio::push(&cache, &refspec_refs)?;

    // 10. Reconcile: the new store content is byte-identical to the deployed
    // edits, so redeploying records the new hashes without clobbering
    // anything and the drift status returns to clean.
    let store_path = store::materialize(ctx.dirs, name, &cache, &sha, subdir.as_deref())?;
    let manifest = load::load_package(&store_path)?;
    debug_assert_eq!(manifest.version, new_manifest.version);
    let mut lock = resolve::read_lock(&ctx.lock_path())?;
    resolve::upsert_lock(
        &mut lock,
        crate::pkg::model::types::LockEntry {
            name: name.to_string(),
            repo: entry.repo.clone(),
            rev: sha.clone(),
            version: new_version.to_string(),
        },
    );
    resolve::write_lock(&ctx.lock_path(), &lock)?;
    deploy_one(
        ctx,
        &manifest,
        &status.deployed,
        false,
        false,
        false,
        "direct",
    )?;
    println!(
        "promoted {name} v{new_version} ({}) to origin/{branch}{} — local deploy is clean",
        &sha[..12],
        tag_name
            .as_deref()
            .map(|t| format!(", tag {t}"))
            .unwrap_or_default()
    );
    Ok(())
}

/// Join a planner-derived source rel-path under the package dir, refusing
/// anything that would escape it (the planner never produces `..`, but the
/// bytes travel through state files — check anyway).
fn resolve_pkg_rel(pkg_dir: &Path, rel: &str) -> Result<PathBuf> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute()
        || rel_path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        bail!("refusing source path '{rel}' (escapes the package directory)");
    }
    Ok(pkg_dir.join(rel_path))
}

/// Replace the first `version = "<old>"` in package.wcl with the new value.
/// Line-based on purpose: the file is hand-authored and must keep its
/// comments and formatting.
/// Also used by authoring::package_publish for its per-package bumps.
pub(crate) fn bump_manifest_version(
    manifest_path: &Path,
    old: &str,
    new: &semver::Version,
) -> Result<()> {
    let content = std::fs::read_to_string(manifest_path)
        .with_context(|| format!("failed to read {}", manifest_path.display()))?;
    let mut replaced = false;
    let mut out = String::with_capacity(content.len());
    for line in content.split_inclusive('\n') {
        if !replaced {
            let trimmed = line.trim_start();
            if let Some(rest) = trimmed.strip_prefix("version") {
                let rest = rest.trim_start();
                if let Some(value) = rest.strip_prefix('=') {
                    let value = value.trim();
                    let quoted_old = format!("\"{old}\"");
                    if value.starts_with(&quoted_old) {
                        out.push_str(&line.replace(&quoted_old, &format!("\"{new}\"")));
                        replaced = true;
                        continue;
                    }
                    bail!(
                        "package.wcl declares version {value} but the lockfile installed \
                         {old} — upstream changed the version without a tag; update first"
                    );
                }
            }
        }
        out.push_str(line);
    }
    if !replaced {
        bail!(
            "could not find `version = \"{old}\"` in {}",
            manifest_path.display()
        );
    }
    std::fs::write(manifest_path, out)
        .with_context(|| format!("failed to write {}", manifest_path.display()))?;
    Ok(())
}
