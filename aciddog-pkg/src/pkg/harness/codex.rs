use std::path::Path;

use serde_json::json;

use super::*;
use crate::pkg::deploy::actions::{Action, Scope};

/// Codex CLI keeps everything under ~/.codex (TOML config, separate JSON
/// hooks file). It has no project-scope extension surface, so project
/// deploys are unsupported rather than silently global.
pub struct CodexPkg;

fn native_event(event: &str) -> Option<&'static str> {
    match event {
        "stop" => Some("Stop"),
        "user_prompt" => Some("UserPromptSubmit"),
        "pre_tool" => Some("PreToolUse"),
        "session_start" => Some("SessionStart"),
        _ => None, // post_tool / notification have no codex equivalent
    }
}

impl PkgHarness for CodexPkg {
    fn id(&self) -> HarnessId {
        HarnessId::Codex
    }

    fn detect(&self, home: &Path) -> bool {
        home.join(".codex").is_dir() || binary_on_path("codex")
    }

    fn settings_file(&self, t: &Targets) -> (std::path::PathBuf, Fmt) {
        (t.home.join(".codex/config.toml"), Fmt::Toml)
    }

    fn plan_component(
        &self,
        pkg: &PackageManifest,
        comp: &Component,
        _polyfills: &[AvailablePolyfill],
        t: &Targets,
    ) -> Result<Vec<Action>, PlanError> {
        if t.scope == Scope::Project {
            return Err(unsupported(
                "codex",
                "project-scope components (user scope only)",
            ));
        }
        Ok(match comp {
            Component::Skill(s) => vec![Action::CopyDir {
                src: pkg.root.join(&s.path),
                dst: t.home.join(".codex/skills").join(&s.name),
            }],
            Component::Agent(a) => vec![Action::CopyFile {
                src: pkg.root.join(&a.path),
                dst: t.home.join(".codex/agents").join(format!("{}.md", a.name)),
            }],
            Component::Command(c) => vec![Action::CopyFile {
                src: pkg.root.join(&c.path),
                dst: t.home.join(".codex/prompts").join(format!("{}.md", c.name)),
            }],
            Component::Mcp(m) => vec![Action::MergeSettings {
                file: t.home.join(".codex/config.toml"),
                fmt: Fmt::Toml,
                fragment: json!({"mcp_servers": {m.name.clone(): mcp_entry(m)}}),
            }],
            Component::Hook(h) => {
                let Some(event) = native_event(&h.event) else {
                    return Err(unsupported("codex", &format!("hook event '{}'", h.event)));
                };
                let hooks_dir = t.home.join(".codex/aicore-hooks");
                let (copy, command) = hook_command_action(pkg, h, &hooks_dir);
                let entry = marked_hook_entry(pkg, h, &command);
                let mut actions = Vec::new();
                actions.extend(copy);
                actions.push(Action::MergeSettings {
                    file: t.home.join(".codex/hooks.json"),
                    fmt: Fmt::Json,
                    fragment: json!({"hooks": {event: [entry]}}),
                });
                actions
            }
        })
    }
}
