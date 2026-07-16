//! Package name resolution across configured repositories, revision
//! selection (newest semver tag, else default head; externals honour their
//! pin), and lockfile bookkeeping.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};

use super::model::load;
use super::model::types::*;
use super::{gitio, store};
use crate::dirs::Dirs;

/// A repo we know about, with its refreshed manifest.
pub struct KnownRepo {
    pub name: String,
    pub cache: PathBuf,
    pub manifest: RepoManifest,
}

pub fn repos_file(dirs: &Dirs) -> PathBuf {
    dirs.config.join("repos.wcl")
}

pub fn load_known_repos(dirs: &Dirs, fetch: bool) -> Result<Vec<KnownRepo>> {
    let refs = load::load_repo_refs(&repos_file(dirs))?;
    let mut out = Vec::new();
    for r in refs.repos {
        let cache = store::ensure_cloned(dirs, &r.url)
            .with_context(|| format!("repo '{}' ({})", r.name, r.url))?;
        if fetch {
            gitio::fetch(&cache).with_context(|| format!("failed to fetch repo '{}'", r.name))?;
        }
        let manifest = load::load_repo_manifest(&cache)
            .with_context(|| format!("repo '{}' has an invalid repo.wcl", r.name))?;
        out.push(KnownRepo {
            name: r.name,
            cache,
            manifest,
        });
    }
    Ok(out)
}

/// Where a resolvable package lives.
pub enum PackageSource<'r> {
    InRepo {
        repo: &'r KnownRepo,
        path: String,
    },
    External {
        repo: &'r KnownRepo,
        decl: &'r RepoExternalDecl,
    },
}

/// Find `name` (optionally "repo/name") across repo manifests.
pub fn find_package<'r>(repos: &'r [KnownRepo], name: &str) -> Result<(String, PackageSource<'r>)> {
    let (repo_filter, pkg_name) = match name.split_once('/') {
        Some((r, p)) => (Some(r), p),
        None => (None, name),
    };

    let mut found: Vec<(String, PackageSource)> = Vec::new();
    for repo in repos {
        if repo_filter.is_some_and(|f| f != repo.name) {
            continue;
        }
        for p in &repo.manifest.packages {
            if p.name == pkg_name {
                found.push((
                    pkg_name.to_string(),
                    PackageSource::InRepo {
                        repo,
                        path: p.path.clone(),
                    },
                ));
            }
        }
        for e in &repo.manifest.externals {
            if e.name == pkg_name {
                found.push((
                    pkg_name.to_string(),
                    PackageSource::External { repo, decl: e },
                ));
            }
        }
    }

    match found.len() {
        0 => bail!(
            "package '{pkg_name}' not found in any configured repo (try `aciddog-pkg repo refresh` \
             or `aciddog-pkg search {pkg_name}`)"
        ),
        1 => Ok(found.into_iter().next().unwrap()),
        _ => bail!("package '{pkg_name}' exists in multiple repos — qualify as <repo>/{pkg_name}"),
    }
}

/// A fully resolved package: exact rev + loaded manifest (whose `root` is
/// the materialized store path).
pub struct Resolved {
    pub name: String,
    pub repo: String,
    pub rev: String,
    pub manifest: PackageManifest,
}

/// Resolve to an exact revision, honouring `want` (tag/rev/branch request
/// from `pkg@<want>`), then the external pin, then newest semver tag, then
/// the default branch head.
pub fn resolve(
    dirs: &Dirs,
    repos: &[KnownRepo],
    name: &str,
    want: Option<&str>,
) -> Result<Resolved> {
    let (pkg_name, source) = find_package(repos, name)?;

    let (repo_name, cache, subdir) = match &source {
        PackageSource::InRepo { repo, path } => {
            let sub = path.trim_start_matches("./").trim_end_matches('/');
            (
                repo.name.clone(),
                repo.cache.clone(),
                Some(sub.to_string()).filter(|s| !s.is_empty() && s != "."),
            )
        }
        PackageSource::External { repo, decl } => {
            let cache = store::ensure_cloned(dirs, &decl.git)
                .with_context(|| format!("external '{}' ({})", decl.name, decl.git))?;
            if let Err(e) = gitio::fetch(&cache) {
                eprintln!(
                    "warning: fetch failed for external '{}' ({}); resolving against the cached clone: {e:#}",
                    decl.name, decl.git
                );
            }
            let sub = decl
                .path
                .as_deref()
                .map(|p| p.trim_start_matches("./").trim_end_matches('/').to_string());
            (
                repo.name.clone(),
                cache,
                sub.filter(|s| !s.is_empty() && s != "."),
            )
        }
    };

    let want_ref: Option<String> = match (&source, want) {
        (_, Some(w)) => Some(w.to_string()),
        (PackageSource::External { decl, .. }, None) => decl
            .tag
            .clone()
            .or(decl.rev.clone())
            .or(decl.branch.as_ref().map(|b| format!("origin/{b}"))),
        (PackageSource::InRepo { .. }, None) => None,
    };

    let rev = match want_ref {
        Some(r) => gitio::rev_parse(&cache, &r)
            .with_context(|| format!("cannot resolve '{r}' in repo '{repo_name}'"))?,
        None => match gitio::newest_semver_tag(&cache)? {
            Some(tag) => gitio::rev_parse(&cache, &tag)?,
            None => gitio::default_head(&cache)?,
        },
    };

    let store_path = store::materialize(dirs, &pkg_name, &cache, &rev, subdir.as_deref())?;
    let manifest = load::load_package(&store_path)
        .with_context(|| format!("package '{pkg_name}' at {rev} has an invalid package.wcl"))?;

    Ok(Resolved {
        name: pkg_name,
        repo: repo_name,
        rev,
        manifest,
    })
}

// ---- lockfile helpers -------------------------------------------------------

pub fn lock_path(dirs: &Dirs, project: Option<&std::path::Path>) -> PathBuf {
    match project {
        Some(root) => root.join(".aciddog-pkg/project.lock.wcl"),
        None => dirs.user_lockfile(),
    }
}

pub fn read_lock(path: &std::path::Path) -> Result<LockFile> {
    load::load_lock(path)
}

pub fn upsert_lock(lock: &mut LockFile, entry: LockEntry) {
    match lock.packages.iter_mut().find(|p| p.name == entry.name) {
        Some(existing) => *existing = entry,
        None => lock.packages.push(entry),
    }
}

pub fn write_lock(path: &std::path::Path, lock: &LockFile) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, super::wclout::emit_lock(lock))
        .with_context(|| format!("failed to write {}", path.display()))
}

/// The store path an installed (locked) package lives at.
pub fn locked_store_path(dirs: &Dirs, entry: &LockEntry) -> PathBuf {
    store::store_dir(dirs, &entry.name, &entry.rev)
}

/// Load manifests of every locked package (for polyfill availability and
/// listing). Missing store entries are skipped with a warning.
pub fn locked_manifests(dirs: &Dirs, lock: &LockFile) -> Vec<PackageManifest> {
    let mut out = Vec::new();
    for entry in &lock.packages {
        let path = locked_store_path(dirs, entry);
        match load::load_package(&path) {
            Ok(m) => out.push(m),
            Err(e) => tracing::warn!("skipping locked package {}: {e}", entry.name),
        }
    }
    out
}

pub fn require_locked<'l>(lock: &'l LockFile, name: &str) -> Result<&'l LockEntry> {
    lock.packages
        .iter()
        .find(|p| p.name == name)
        .ok_or_else(|| anyhow!("package '{name}' is not installed (see `aciddog-pkg list`)"))
}
