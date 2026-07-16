//! Execute a plan: copy files (guarding user edits by hash), merge settings
//! (three-way guard), and record everything in deploy state. Undeploy walks
//! the recorded state backwards, honouring the shared-file refcount.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result};

use super::actions::Action;
use super::merge::{self, Written};
use super::planner::Plan;
use super::state::{DeployState, FileRecord, SettingsRecord, TargetState, sha256_hex};
use crate::pkg::model::types::PackageManifest;

#[derive(Debug, Default)]
pub struct ApplyReport {
    pub files_written: usize,
    pub settings_merged: usize,
    /// Paths / pointers kept because the user edited them (need --force).
    pub conflicts: Vec<String>,
    /// One-time YAML comment-loss warnings, per file.
    pub warnings: Vec<String>,
}

pub fn apply(
    plan: &Plan,
    manifest: &PackageManifest,
    state: &mut DeployState,
    via: &str,
    force: bool,
) -> Result<ApplyReport> {
    let mut report = ApplyReport::default();

    // Fresh target states for this deploy, replacing earlier records for the
    // same package (per harness).
    let mut new_targets: BTreeMap<String, TargetState> = BTreeMap::new();

    for planned in &plan.actions {
        let harness = planned.harness.name().to_string();
        match &planned.action {
            Action::CopyDir { src, dst } => {
                copy_dir(
                    src,
                    dst,
                    manifest,
                    state,
                    &harness,
                    force,
                    &mut report,
                    &mut new_targets,
                )?;
            }
            Action::CopyFile { src, dst } => {
                let bytes = std::fs::read(src)
                    .with_context(|| format!("failed to read {}", src.display()))?;
                write_guarded(
                    dst,
                    &bytes,
                    manifest,
                    state,
                    &harness,
                    force,
                    &mut report,
                    &mut new_targets,
                )?;
            }
            Action::WriteFile { dst, contents } => {
                write_guarded(
                    dst,
                    contents.as_bytes(),
                    manifest,
                    state,
                    &harness,
                    force,
                    &mut report,
                    &mut new_targets,
                )?;
            }
            Action::MergeSettings {
                file,
                fmt,
                fragment,
            } => {
                let current = match std::fs::read_to_string(file) {
                    Ok(s) => Some(s),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                    Err(e) => return Err(e).context(format!("failed to read {}", file.display())),
                };
                if *fmt == merge::Fmt::Yaml && current.is_some() {
                    report.warnings.push(format!(
                        "{}: YAML merge cannot preserve comments",
                        file.display()
                    ));
                }
                let previous =
                    state.previous_written(&manifest.name, &harness, &file.display().to_string());
                let out =
                    merge::merge_settings(*fmt, current.as_deref(), fragment, &previous, force)?;
                report.conflicts.extend(
                    out.conflicts
                        .iter()
                        .map(|p| format!("{}{}", file.display(), p)),
                );
                if let Some(parent) = file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                std::fs::write(file, &out.content)
                    .with_context(|| format!("failed to write {}", file.display()))?;
                report.settings_merged += 1;
                record_settings(&mut new_targets, &harness, file, out.written);
            }
        }
    }

    let deployment = state.deployments.entry(manifest.name.clone()).or_default();
    deployment.version = manifest.version.clone();
    if !deployment.via.iter().any(|v| v == via) {
        deployment.via.push(via.to_string());
    }
    for (harness, target) in new_targets {
        deployment.targets.insert(harness, target);
    }
    Ok(report)
}

#[allow(clippy::too_many_arguments)]
fn copy_dir(
    src: &Path,
    dst: &Path,
    manifest: &PackageManifest,
    state: &DeployState,
    harness: &str,
    force: bool,
    report: &mut ApplyReport,
    new_targets: &mut BTreeMap<String, TargetState>,
) -> Result<()> {
    for entry in walk_files(src)? {
        let rel = entry.strip_prefix(src).unwrap();
        let bytes =
            std::fs::read(&entry).with_context(|| format!("failed to read {}", entry.display()))?;
        write_guarded(
            &dst.join(rel),
            &bytes,
            manifest,
            state,
            harness,
            force,
            report,
            new_targets,
        )?;
    }
    Ok(())
}

pub(crate) fn walk_files(dir: &Path) -> Result<Vec<std::path::PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for entry in
            std::fs::read_dir(&d).with_context(|| format!("failed to read dir {}", d.display()))?
        {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
            } else {
                out.push(path);
            }
        }
    }
    out.sort();
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn write_guarded(
    dst: &Path,
    bytes: &[u8],
    manifest: &PackageManifest,
    state: &DeployState,
    harness: &str,
    force: bool,
    report: &mut ApplyReport,
    new_targets: &mut BTreeMap<String, TargetState>,
) -> Result<()> {
    let dst_str = dst.display().to_string();
    let new_hash = sha256_hex(bytes);

    if let Ok(existing) = std::fs::read(dst) {
        let cur_hash = sha256_hex(&existing);
        if cur_hash != new_hash {
            let previous = state.previous_file_hash(&manifest.name, harness, &dst_str);
            let ours = previous.as_deref() == Some(cur_hash.as_str());
            if !ours && !force {
                report.conflicts.push(dst_str.clone());
                // Keep the prior ownership record (if any) so undeploy still
                // knows this path is ours — with the OLD hash, so it won't
                // delete the user's edited content without --force.
                if let Some(prev) = previous {
                    new_targets
                        .entry(harness.to_string())
                        .or_default()
                        .files
                        .push(FileRecord {
                            path: dst_str,
                            sha256: prev,
                        });
                }
                return Ok(());
            }
        }
    }

    if let Some(parent) = dst.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("failed to create {}", parent.display()))?;
    }
    std::fs::write(dst, bytes).with_context(|| format!("failed to write {}", dst.display()))?;
    report.files_written += 1;
    new_targets
        .entry(harness.to_string())
        .or_default()
        .files
        .push(FileRecord {
            path: dst_str,
            sha256: new_hash,
        });
    Ok(())
}

fn record_settings(
    new_targets: &mut BTreeMap<String, TargetState>,
    harness: &str,
    file: &Path,
    written: Vec<Written>,
) {
    let target = new_targets.entry(harness.to_string()).or_default();
    let file = file.display().to_string();
    match target.settings.iter_mut().find(|s| s.file == file) {
        Some(rec) => rec.written.extend(written),
        None => target.settings.push(SettingsRecord { file, written }),
    }
}

// ---- undeploy --------------------------------------------------------------

#[derive(Debug, Default)]
pub struct UndeployReport {
    pub files_removed: usize,
    pub settings_cleaned: usize,
    pub conflicts: Vec<String>,
    /// Files that could not be inspected or removed (kept on disk).
    pub warnings: Vec<String>,
}

/// Remove a package's deployment for the given harnesses (None = all).
pub fn undeploy(
    pkg: &str,
    harnesses: Option<&[String]>,
    state: &mut DeployState,
    force: bool,
) -> Result<UndeployReport> {
    let mut report = UndeployReport::default();
    let Some(deployment) = state.deployments.get(pkg).cloned() else {
        return Ok(report);
    };

    let mut remaining = deployment.targets.clone();
    for (harness, target) in &deployment.targets {
        if harnesses.is_some_and(|hs| !hs.iter().any(|h| h == harness)) {
            continue;
        }

        for f in &target.files {
            // Shared-destination refcount: count every record of this path
            // across all deployments, minus the one we're removing.
            let owners = state.file_owners(&f.path);
            if owners > 1 {
                report.files_removed += 1; // released our claim
                continue;
            }
            match std::fs::read(&f.path) {
                // Already gone: nothing to remove, nothing to report.
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => report
                    .warnings
                    .push(format!("could not read {}: {e}", f.path)),
                Ok(bytes) if sha256_hex(&bytes) == f.sha256 || force => {
                    match std::fs::remove_file(&f.path) {
                        Ok(()) => {
                            prune_empty_dirs(Path::new(&f.path));
                            report.files_removed += 1;
                        }
                        Err(e) => report
                            .warnings
                            .push(format!("could not remove {}: {e}", f.path)),
                    }
                }
                Ok(_) => report.conflicts.push(f.path.clone()),
            }
        }

        for s in &target.settings {
            let current = match std::fs::read_to_string(&s.file) {
                Ok(c) => Some(c),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => {
                    report
                        .warnings
                        .push(format!("could not read {}: {e}", s.file));
                    None
                }
            };
            let fmt = fmt_of(&s.file);
            if let Some(out) = merge::remove_settings(fmt, current.as_deref(), &s.written, force)? {
                report
                    .conflicts
                    .extend(out.conflicts.iter().map(|p| format!("{}{}", s.file, p)));
                std::fs::write(&s.file, &out.content)
                    .with_context(|| format!("failed to write {}", s.file))?;
                report.settings_cleaned += 1;
            }
        }

        remaining.remove(harness);
        // Drop this target's records before processing the next harness so
        // the refcount reflects the removal.
        if let Some(d) = state.deployments.get_mut(pkg) {
            d.targets.remove(harness);
        }
    }

    if remaining.is_empty() {
        state.deployments.remove(pkg);
    }
    Ok(report)
}

fn fmt_of(file: &str) -> merge::Fmt {
    if file.ends_with(".toml") {
        merge::Fmt::Toml
    } else if file.ends_with(".yml") || file.ends_with(".yaml") {
        merge::Fmt::Yaml
    } else {
        merge::Fmt::Json
    }
}

/// Best-effort removal of now-empty parent directories.
fn prune_empty_dirs(path: &Path) {
    let mut dir = path.parent();
    while let Some(d) = dir {
        if std::fs::remove_dir(d).is_err() {
            break; // not empty or not ours to remove
        }
        dir = d.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pkg::capability::HarnessId;
    use crate::pkg::deploy::actions::Scope;
    use crate::pkg::deploy::planner::{PlanRequest, plan};
    use crate::pkg::harness::{AvailablePolyfill, Targets};
    use crate::pkg::model::load::load_package;

    fn sample() -> crate::pkg::model::types::PackageManifest {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("testdata/sample-pkg");
        load_package(&dir).unwrap()
    }

    fn plan_for(manifest: &PackageManifest, harnesses: &[HarnessId], home: &Path) -> Plan {
        let targets = Targets {
            home,
            scope: Scope::User,
            project_root: home,
        };
        let polyfills: Vec<AvailablePolyfill> = manifest
            .polyfills
            .iter()
            .map(|decl| AvailablePolyfill {
                pkg_root: &manifest.root,
                decl,
            })
            .collect();
        plan(&PlanRequest {
            manifest,
            harnesses,
            scope: Scope::User,
            targets: &targets,
            polyfills: &polyfills,
            strict: false,
        })
        .unwrap()
    }

    use crate::pkg::deploy::planner::Plan;
    use crate::pkg::model::types::PackageManifest;

    #[test]
    fn full_deploy_undeploy_cycle() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        // Pre-existing codex config with a comment.
        std::fs::create_dir_all(home.join(".codex")).unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "# precious\nmodel = \"gpt-5\"\n",
        )
        .unwrap();

        let manifest = sample();
        let plan = plan_for(
            &manifest,
            &[HarnessId::Claude, HarnessId::Codex, HarnessId::Pi],
            home,
        );

        // Every component either lands natively, is harness-restricted away,
        // or rides the pi polyfill — nothing should skip here.
        assert!(plan.skips.is_empty(), "skips: {:?}", plan.skips);

        let mut state = DeployState::default();
        let report = apply(&plan, &manifest, &mut state, "direct", false).unwrap();
        assert!(
            report.conflicts.is_empty(),
            "conflicts: {:?}",
            report.conflicts
        );

        // Files landed.
        assert!(home.join(".claude/skills/cargo-expert/SKILL.md").exists());
        assert!(
            home.join(".claude/skills/cargo-expert/reference.md")
                .exists()
        );
        assert!(home.join(".claude/agents/code-reviewer.md").exists());
        assert!(home.join(".claude/commands/review.md").exists());
        assert!(home.join(".codex/skills/cargo-expert/SKILL.md").exists());
        // Shared skills dir used by pi.
        assert!(home.join(".agents/skills/cargo-expert/SKILL.md").exists());
        // pi polyfill extension + agent file in its component_dir.
        assert!(
            home.join(".pi/agent/extensions/pi-subagents/index.ts")
                .exists()
        );
        assert!(home.join(".pi/agent/agents/code-reviewer.md").exists());

        // Settings merged.
        let claude_settings: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            claude_settings["permissions"]["allow"][0],
            "Bash(cargo build:*)"
        );
        assert!(
            claude_settings["hooks"]["Stop"][0]["_aicore"]
                .as_str()
                .unwrap()
                .contains("fmt-on-stop")
        );
        let claude_json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".claude.json")).unwrap())
                .unwrap();
        assert_eq!(
            claude_json["mcpServers"]["rust-analyzer"]["command"],
            "rust-analyzer-mcp"
        );
        let codex_toml = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
        assert!(codex_toml.contains("# precious"), "{codex_toml}");
        assert!(codex_toml.contains("sandbox_mode = \"workspace-write\""));
        assert!(codex_toml.contains("rust-analyzer"));

        // Idempotence: reapply -> byte-identical tree, no conflicts.
        let before = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
        let plan2 = plan_for(
            &manifest,
            &[HarnessId::Claude, HarnessId::Codex, HarnessId::Pi],
            home,
        );
        let report2 = apply(&plan2, &manifest, &mut state, "direct", false).unwrap();
        assert!(
            report2.conflicts.is_empty(),
            "conflicts: {:?}",
            report2.conflicts
        );
        assert_eq!(
            before,
            std::fs::read_to_string(home.join(".claude/settings.json")).unwrap()
        );

        // User edits a deployed skill file: redeploy without force keeps it.
        std::fs::write(
            home.join(".claude/skills/cargo-expert/SKILL.md"),
            "user edit",
        )
        .unwrap();
        let plan3 = plan_for(&manifest, &[HarnessId::Claude], home);
        let report3 = apply(&plan3, &manifest, &mut state, "direct", false).unwrap();
        assert!(report3.conflicts.iter().any(|c| c.contains("SKILL.md")));
        assert_eq!(
            std::fs::read_to_string(home.join(".claude/skills/cargo-expert/SKILL.md")).unwrap(),
            "user edit"
        );

        // Undeploy everything (force to clear the user-edited skill).
        let report = undeploy(&manifest.name, None, &mut state, true).unwrap();
        assert!(
            report.conflicts.is_empty(),
            "conflicts: {:?}",
            report.conflicts
        );
        assert!(!home.join(".claude/skills/cargo-expert").exists());
        assert!(!home.join(".agents/skills/cargo-expert").exists());
        assert!(!home.join(".pi/agent/extensions/pi-subagents").exists());
        let codex_toml = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
        assert!(codex_toml.contains("# precious"));
        assert!(!codex_toml.contains("sandbox_mode"));
        let claude_settings: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(home.join(".claude/settings.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(claude_settings, serde_json::json!({}));
        assert!(state.deployments.is_empty());
    }

    #[test]
    fn shared_skills_dir_is_refcounted() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let manifest = sample();

        // Deploy skills to BOTH pi and omp (both use .agents/skills).
        let plan = plan_for(&manifest, &[HarnessId::Pi, HarnessId::Omp], home);
        let mut state = DeployState::default();
        apply(&plan, &manifest, &mut state, "direct", false).unwrap();
        assert!(home.join(".agents/skills/cargo-expert/SKILL.md").exists());

        // Undeploy pi only: file must stay (omp still owns it).
        undeploy(&manifest.name, Some(&["pi".to_string()]), &mut state, false).unwrap();
        assert!(
            home.join(".agents/skills/cargo-expert/SKILL.md").exists(),
            "shared skill removed while omp still owns it"
        );

        // Undeploy omp too: now it goes.
        undeploy(
            &manifest.name,
            Some(&["omp".to_string()]),
            &mut state,
            false,
        )
        .unwrap();
        assert!(!home.join(".agents/skills/cargo-expert").exists());
        assert!(state.deployments.is_empty());
    }

    #[test]
    fn unsupported_component_skips_with_note() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg_dir = tmp.path().join("pkg");
        std::fs::create_dir_all(pkg_dir.join("s")).unwrap();
        std::fs::write(pkg_dir.join("s/SKILL.md"), "x").unwrap();
        std::fs::write(
            pkg_dir.join("package.wcl"),
            r#"package "skills-only" {
  version = "1.0.0"
  description = "d"
  skill "s" { path = "./s" }
}
"#,
        )
        .unwrap();
        let manifest = load_package(&pkg_dir).unwrap();
        let home = tmp.path().join("home");
        // Copilot has no skill surface: default on_unsupported = skip.
        let p = plan_for(&manifest, &[HarnessId::Copilot], &home);
        assert!(p.actions.is_empty());
        assert_eq!(p.skips.len(), 1);
        assert!(p.skips[0].reason.contains("copilot"), "{:?}", p.skips);
    }

    #[test]
    fn strict_promotes_skips_to_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let manifest = sample();
        let targets = Targets {
            home,
            scope: Scope::User,
            project_root: home,
        };
        let err = plan(&PlanRequest {
            manifest: &manifest,
            harnesses: &[HarnessId::Copilot],
            scope: Scope::User,
            targets: &targets,
            polyfills: &[],
            strict: true,
        });
        assert!(err.is_err(), "copilot + strict must fail");
    }

    #[test]
    fn mcp_error_component_aborts_on_unsupported_target() {
        // sample's mcp has on_unsupported = "error"; copilot can't take it.
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path();
        let manifest = sample();
        let targets = Targets {
            home,
            scope: Scope::User,
            project_root: home,
        };
        let err = plan(&PlanRequest {
            manifest: &manifest,
            harnesses: &[HarnessId::Copilot],
            scope: Scope::User,
            targets: &targets,
            polyfills: &[],
            strict: false,
        });
        let msg = err.unwrap_err().to_string();
        assert!(msg.contains("rust-analyzer"), "got: {msg}");
    }
}
