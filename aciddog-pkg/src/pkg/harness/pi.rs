use std::path::{Path, PathBuf};

use super::*;
use crate::pkg::deploy::actions::{Action, Scope};

/// pi (deliberately minimal): skills and prompts are native; subagents, MCP
/// and hooks deploy only through package-provided polyfill extensions.
/// Extensions in the pi config root auto-load — no settings registration.
pub struct PiPkg;

/// pi's config root for a scope.
fn pi_root(t: &Targets) -> PathBuf {
    match t.scope {
        // Sub is unreachable (pi is not sub_capable; the CLI rejects it)
        // but kept total, mirroring user layout.
        Scope::User | Scope::Sub => t.home.join(".pi/agent"),
        Scope::Project => t.project_root.join(".pi"),
    }
}

/// Skills go to the `.agents` convention shared by pi AND omp — the planner
/// refcounts these shared destinations across harnesses.
pub fn shared_skills_dir(t: &Targets) -> PathBuf {
    t.scoped(".agents/skills", ".agents/skills")
}

impl PkgHarness for PiPkg {
    fn id(&self) -> HarnessId {
        HarnessId::Pi
    }

    fn detect(&self, home: &Path) -> bool {
        home.join(".pi").is_dir() || binary_on_path("pi")
    }

    fn settings_file(&self, t: &Targets) -> (PathBuf, Fmt) {
        (pi_root(t).join("settings.json"), Fmt::Json)
    }

    fn plan_component(
        &self,
        pkg: &PackageManifest,
        comp: &Component,
        polyfills: &[AvailablePolyfill],
        t: &Targets,
    ) -> Result<Vec<Action>, PlanError> {
        match comp {
            Component::Skill(s) => Ok(vec![Action::CopyDir {
                src: pkg.root.join(&s.path),
                dst: shared_skills_dir(t).join(&s.name),
            }]),
            Component::Command(c) => Ok(vec![Action::CopyFile {
                src: pkg.root.join(&c.path),
                dst: pi_root(t).join("prompts").join(format!("{}.md", c.name)),
            }]),
            Component::Agent(a) => plan_polyfilled(
                "agent",
                comp,
                polyfills,
                t,
                Action::CopyFile {
                    src: pkg.root.join(&a.path),
                    dst: PathBuf::new(), // filled from component_dir target
                },
                &format!("{}.md", a.name),
            ),
            Component::Mcp(m) => {
                let rendered = serde_json::to_string_pretty(&mcp_entry(m)).unwrap_or_default();
                plan_polyfilled(
                    "mcp",
                    comp,
                    polyfills,
                    t,
                    Action::WriteFile {
                        dst: PathBuf::new(),
                        contents: rendered,
                    },
                    &format!("{}.json", m.name),
                )
            }
            Component::Hook(h) => {
                let (copy, command) = hook_command_action(pkg, h, &pi_root(t).join("aicore-hooks"));
                let rendered = serde_json::json!({
                    "event": h.event,
                    "command": command,
                    "matcher": h.matcher,
                    "timeout": h.timeout,
                });
                let mut actions = plan_polyfilled(
                    "hook",
                    comp,
                    polyfills,
                    t,
                    Action::WriteFile {
                        dst: PathBuf::new(),
                        contents: serde_json::to_string_pretty(&rendered).unwrap_or_default(),
                    },
                    &format!("{}.json", h.name),
                )?;
                actions.extend(copy);
                Ok(actions)
            }
        }
    }
}

/// Resolve a polyfill providing the needed capability, emit the extension
/// install plus the component file into the polyfill's declared target dir.
fn plan_polyfilled(
    kind: &str,
    comp: &Component,
    polyfills: &[AvailablePolyfill],
    t: &Targets,
    component_action: Action,
    file_name: &str,
) -> Result<Vec<Action>, PlanError> {
    let capability = comp.capability().name();
    let Some(pf) = polyfills
        .iter()
        .find(|p| p.decl.harness == "pi" && p.decl.provides.iter().any(|c| c == capability))
    else {
        return Err(PlanError::Unsupported {
            reason: format!(
                "pi needs a polyfill providing '{capability}' for {} '{}' and none is available",
                comp.kind_str(),
                comp.name()
            ),
        });
    };
    let Some(dir) = pf.decl.component_dirs.iter().find(|d| d.kind == kind) else {
        return Err(PlanError::Unsupported {
            reason: format!(
                "polyfill '{}' provides '{capability}' but declares no component_dir for '{kind}'",
                pf.decl.name
            ),
        });
    };

    let root = pi_root(t);
    let mut actions = vec![Action::CopyDir {
        src: pf.pkg_root.join(&pf.decl.extension),
        dst: root.join("extensions").join(&pf.decl.name),
    }];
    let dst = root.join(&dir.target).join(file_name);
    actions.push(match component_action {
        Action::CopyFile { src, .. } => Action::CopyFile { src, dst },
        Action::WriteFile { contents, .. } => Action::WriteFile { dst, contents },
        other => other,
    });
    Ok(actions)
}
