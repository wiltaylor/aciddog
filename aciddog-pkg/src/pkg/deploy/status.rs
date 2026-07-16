//! Drift detection: compare deployed files against the hashes recorded in
//! deploy state, and map each drifted file back to its source path inside
//! the package.
//!
//! The dest→src mapping is recovered by RE-RUNNING the pure planner against
//! the locked store manifest (same inputs ⇒ same plan) instead of persisting
//! source paths in the state file — no schema change, and it works for
//! deployments made before this feature existed. Settings/MCP fragments and
//! polyfill-generated files have no reverse mapping (merged/generated
//! content can't round-trip) and report `src: None` — visible drift, not
//! promotable.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Serialize;

use super::actions::Action;
use super::apply::walk_files;
use super::planner::{PlanRequest, plan};
use super::state::{DeployState, sha256_hex};
use crate::pkg::capability::HarnessId;
use crate::pkg::model::load;
use crate::pkg::ops::{Ctx, gather_polyfills};
use crate::pkg::resolve;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Modified,
    Added,
    Deleted,
}

#[derive(Debug, Clone, Serialize)]
pub struct FileChange {
    /// Absolute deployed path.
    pub dest: String,
    /// Path relative to the package root; None = not promotable (generated
    /// content, stale deploy, or an unmappable file).
    pub src: Option<String>,
    pub kind: ChangeKind,
    /// The deploy targets that recorded this dest.
    pub harnesses: Vec<String>,
}

impl FileChange {
    pub fn promotable(&self) -> bool {
        self.src.is_some()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftState {
    Clean,
    Modified,
    NotDeployed,
    /// Deployed at a different version than the lockfile records (installed
    /// but not redeployed) — drift is reported but the dest→src mapping
    /// would be wrong, so nothing is promotable.
    StaleDeploy,
}

#[derive(Debug, Clone, Serialize)]
pub struct PackageStatus {
    pub name: String,
    pub version: String,
    pub rev: String,
    pub deployed: Vec<String>,
    pub state: DriftState,
    pub changes: Vec<FileChange>,
    /// Source rel-paths whose deployed copies diverged from EACH OTHER
    /// (e.g. pi and omp share `.agents/skills/` — two copies of one source
    /// edited differently). Promote refuses these until reconciled.
    pub conflicts: Vec<String>,
}

/// Drift report for the given packages (empty = every locked package). No
/// network I/O — safe to call on every panel load.
pub fn package_status(ctx: &Ctx, names: &[String]) -> Result<Vec<PackageStatus>> {
    let lock = resolve::read_lock(&ctx.lock_path())?;
    let state = DeployState::load(&ctx.state_path())?;
    let names: Vec<String> = if names.is_empty() {
        lock.packages.iter().map(|p| p.name.clone()).collect()
    } else {
        names.to_vec()
    };
    let dep_manifests = resolve::locked_manifests(ctx.dirs, &lock);

    let mut out = Vec::new();
    for name in names {
        let entry = resolve::require_locked(&lock, &name)?;
        let Some(deployment) = state.deployments.get(&name) else {
            out.push(PackageStatus {
                name,
                version: entry.version.clone(),
                rev: entry.rev.clone(),
                deployed: Vec::new(),
                state: DriftState::NotDeployed,
                changes: Vec::new(),
                conflicts: Vec::new(),
            });
            continue;
        };
        let deployed: Vec<String> = deployment.targets.keys().cloned().collect();
        let stale = deployment.version != entry.version;

        // dest → src mapping via re-plan (skipped for stale deploys: the
        // locked manifest no longer matches what was deployed).
        let source_map = if stale {
            None
        } else {
            Some(build_source_map(ctx, entry, &deployed, &dep_manifests)?)
        };

        // Dedupe recorded files by dest across targets (shared dests appear
        // once per harness); a conflict-kept record carries the OLD hash, so
        // per-dest hashes can legitimately disagree — treat the file as
        // modified when the content matches none of them.
        let mut by_dest: BTreeMap<String, (BTreeSet<String>, Vec<String>)> = BTreeMap::new();
        for (harness, target) in &deployment.targets {
            for f in &target.files {
                let slot = by_dest.entry(f.path.clone()).or_default();
                slot.0.insert(f.sha256.clone());
                slot.1.push(harness.clone());
            }
        }

        let mut changes: Vec<FileChange> = Vec::new();
        for (dest, (hashes, harnesses)) in &by_dest {
            let kind = match std::fs::read(dest) {
                Err(_) => ChangeKind::Deleted,
                Ok(bytes) if !hashes.contains(&sha256_hex(&bytes)) => ChangeKind::Modified,
                Ok(_) => continue,
            };
            changes.push(FileChange {
                dest: dest.clone(),
                src: source_map.as_ref().and_then(|m| m.src_of(dest)),
                kind,
                harnesses: harnesses.clone(),
            });
        }

        // Addition scan: files inside deployed component dirs that no
        // deployment records (the refcount keeps other packages' files out).
        if let Some(map) = &source_map {
            for (dir_dst, dir_src) in &map.dirs {
                let Ok(files) = walk_files(dir_dst) else {
                    continue;
                };
                for f in files {
                    let dest = f.display().to_string();
                    if state.file_owners(&dest) > 0 {
                        continue;
                    }
                    let rel = f.strip_prefix(dir_dst).with_context(|| {
                        format!("{} escaped {}", f.display(), dir_dst.display())
                    })?;
                    changes.push(FileChange {
                        dest,
                        src: Some(join_rel(dir_src, rel)),
                        kind: ChangeKind::Added,
                        harnesses: deployed.clone(),
                    });
                }
            }
        }

        // Two deployed copies of one source that no longer agree with each
        // other cannot be promoted — which copy is the truth?
        let mut conflicts: Vec<String> = Vec::new();
        let mut by_src: BTreeMap<&str, Vec<&FileChange>> = BTreeMap::new();
        for c in changes.iter().filter(|c| c.src.is_some()) {
            by_src.entry(c.src.as_deref().unwrap()).or_default().push(c);
        }
        for (src, copies) in by_src {
            if copies.len() < 2 {
                continue;
            }
            let contents: BTreeSet<Option<String>> = copies
                .iter()
                .map(|c| std::fs::read(&c.dest).ok().map(|b| sha256_hex(&b)))
                .collect();
            if contents.len() > 1 {
                conflicts.push(src.to_string());
            }
        }

        let drift_state = if stale {
            DriftState::StaleDeploy
        } else if changes.is_empty() {
            DriftState::Clean
        } else {
            DriftState::Modified
        };
        out.push(PackageStatus {
            name,
            version: entry.version.clone(),
            rev: entry.rev.clone(),
            deployed,
            state: drift_state,
            changes,
            conflicts,
        });
    }
    Ok(out)
}

/// dest → package-source mapping recovered from a re-plan.
pub(crate) struct SourceMap {
    /// Exact-file copies: dest → src rel.
    files: BTreeMap<String, String>,
    /// Directory copies: (dest dir, src rel dir) — files map by suffix.
    pub(crate) dirs: Vec<(PathBuf, String)>,
    /// Generated dests (polyfill WriteFile) — mapped but not promotable.
    generated: BTreeSet<String>,
}

impl SourceMap {
    pub(crate) fn src_of(&self, dest: &str) -> Option<String> {
        if self.generated.contains(dest) {
            return None;
        }
        if let Some(src) = self.files.get(dest) {
            return Some(src.clone());
        }
        for (dir, src_rel) in &self.dirs {
            if let Ok(rel) = Path::new(dest).strip_prefix(dir) {
                return Some(join_rel(src_rel, rel));
            }
        }
        None
    }
}

fn join_rel(base: &str, rel: &Path) -> String {
    if base.is_empty() {
        rel.display().to_string()
    } else {
        format!("{base}/{}", rel.display())
    }
}

pub(crate) fn build_source_map(
    ctx: &Ctx,
    entry: &crate::pkg::model::types::LockEntry,
    deployed: &[String],
    dep_manifests: &[crate::pkg::model::types::PackageManifest],
) -> Result<SourceMap> {
    let manifest = load::load_package(&resolve::locked_store_path(ctx.dirs, entry))
        .with_context(|| format!("locked store entry for '{}' is unreadable", entry.name))?;
    let ids: Vec<HarnessId> = deployed
        .iter()
        .filter_map(|h| HarnessId::parse(h))
        .collect();
    let polyfills = gather_polyfills(&manifest, dep_manifests);
    let targets = ctx.targets();
    let plan = plan(&PlanRequest {
        manifest: &manifest,
        harnesses: &ids,
        scope: ctx.scope,
        targets: &targets,
        polyfills: &polyfills,
        strict: false,
    })?;

    let mut map = SourceMap {
        files: BTreeMap::new(),
        dirs: Vec::new(),
        generated: BTreeSet::new(),
    };
    for planned in &plan.actions {
        match &planned.action {
            Action::CopyFile { src, dst } => {
                if let Ok(rel) = src.strip_prefix(&manifest.root) {
                    map.files
                        .insert(dst.display().to_string(), rel.display().to_string());
                }
                // else: a dependency polyfill's file — unmappable here.
            }
            Action::CopyDir { src, dst } => {
                if let Ok(rel) = src.strip_prefix(&manifest.root) {
                    map.dirs.push((dst.clone(), rel.display().to_string()));
                }
            }
            Action::WriteFile { dst, .. } => {
                map.generated.insert(dst.display().to_string());
            }
            Action::MergeSettings { .. } => {}
        }
    }
    Ok(map)
}
