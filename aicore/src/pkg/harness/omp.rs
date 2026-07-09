use std::path::Path;

use serde_json::json;

use super::*;
use crate::pkg::deploy::actions::Action;

/// omp (oh-my-pi): native MCP/subagents/commands. Skills and commands go to
/// the shared `.agents` dirs it scans (also read by pi — refcounted by the
/// planner). Settings live in YAML (~/.omp/agent/config.yml).
pub struct OmpPkg;

impl PkgHarness for OmpPkg {
    fn id(&self) -> HarnessId {
        HarnessId::Omp
    }

    fn detect(&self, home: &Path) -> bool {
        home.join(".omp").is_dir() || binary_on_path("omp")
    }

    fn settings_file(&self, t: &Targets) -> (std::path::PathBuf, Fmt) {
        // omp resolves project config too, but the YAML config is global.
        (t.home.join(".omp/agent/config.yml"), Fmt::Yaml)
    }

    fn plan_component(
        &self,
        pkg: &PackageManifest,
        comp: &Component,
        _polyfills: &[AvailablePolyfill],
        t: &Targets,
    ) -> Result<Vec<Action>, PlanError> {
        Ok(match comp {
            Component::Skill(s) => vec![Action::CopyDir {
                src: pkg.root.join(&s.path),
                dst: super::pi::shared_skills_dir(t).join(&s.name),
            }],
            Component::Command(c) => vec![Action::CopyFile {
                src: pkg.root.join(&c.path),
                dst: t
                    .scoped(".agents/commands", ".agents/commands")
                    .join(format!("{}.md", c.name)),
            }],
            Component::Agent(a) => vec![Action::CopyFile {
                src: pkg.root.join(&a.path),
                dst: t
                    .scoped(".agents/agents", ".agents/agents")
                    .join(format!("{}.md", a.name)),
            }],
            Component::Mcp(m) => vec![Action::MergeSettings {
                file: t.home.join(".omp/agent/config.yml"),
                fmt: Fmt::Yaml,
                fragment: json!({"mcpServers": {m.name.clone(): mcp_entry(m)}}),
            }],
            Component::Hook(_) => {
                return Err(unsupported("omp", "shell hooks (v1)"));
            }
        })
    }
}
