use std::path::Path;

use serde_json::json;

use super::*;
use crate::pkg::deploy::actions::{Action, Scope};

pub struct OpencodePkg;

impl PkgHarness for OpencodePkg {
    fn id(&self) -> HarnessId {
        HarnessId::Opencode
    }

    fn detect(&self, home: &Path) -> bool {
        home.join(".config/opencode").is_dir() || binary_on_path("opencode")
    }

    fn settings_file(&self, t: &Targets) -> (std::path::PathBuf, Fmt) {
        let file = match t.scope {
            // Sub is unreachable (opencode is not sub_capable; the CLI
            // rejects it) but kept total, mirroring user layout.
            Scope::User | Scope::Sub => t.home.join(".config/opencode/opencode.json"),
            Scope::Project => t.project_root.join("opencode.json"),
        };
        (file, Fmt::Json)
    }

    fn plan_component(
        &self,
        pkg: &PackageManifest,
        comp: &Component,
        _polyfills: &[AvailablePolyfill],
        t: &Targets,
    ) -> Result<Vec<Action>, PlanError> {
        let root = |sub: &str| {
            t.scoped(
                format!(".config/opencode/{sub}"),
                format!(".opencode/{sub}"),
            )
        };
        Ok(match comp {
            Component::Skill(s) => vec![Action::CopyDir {
                src: pkg.root.join(&s.path),
                dst: root("skills").join(&s.name),
            }],
            Component::Agent(a) => vec![Action::CopyFile {
                src: pkg.root.join(&a.path),
                dst: root("agent").join(format!("{}.md", a.name)),
            }],
            Component::Command(c) => vec![Action::CopyFile {
                src: pkg.root.join(&c.path),
                dst: root("command").join(format!("{}.md", c.name)),
            }],
            Component::Mcp(m) => {
                let entry = if let Some(url) = &m.url {
                    json!({"type": "remote", "url": url, "enabled": true})
                } else {
                    let mut cmd = vec![m.command.clone().unwrap_or_default()];
                    cmd.extend(m.args.iter().cloned());
                    let mut e = json!({"type": "local", "command": cmd, "enabled": true});
                    if !m.env.is_empty() {
                        e["environment"] = serde_json::Value::Object(m.env.clone());
                    }
                    e
                };
                let (file, fmt) = self.settings_file(t);
                vec![Action::MergeSettings {
                    file,
                    fmt,
                    fragment: json!({"mcp": {m.name.clone(): entry}}),
                }]
            }
            Component::Hook(_) => {
                return Err(unsupported(
                    "opencode",
                    "shell hooks (its plugins are JS modules)",
                ));
            }
        })
    }
}
