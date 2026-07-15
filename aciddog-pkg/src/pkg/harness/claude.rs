use std::path::Path;

use serde_json::json;

use super::*;
use crate::pkg::deploy::actions::{Action, Scope};

pub struct ClaudePkg;

/// Normalized hook event -> Claude Code settings.json event name.
fn native_event(event: &str) -> Option<&'static str> {
    match event {
        "stop" => Some("Stop"),
        "user_prompt" => Some("UserPromptSubmit"),
        "pre_tool" => Some("PreToolUse"),
        "post_tool" => Some("PostToolUse"),
        "session_start" => Some("SessionStart"),
        "notification" => Some("Notification"),
        _ => None,
    }
}

impl PkgHarness for ClaudePkg {
    fn id(&self) -> HarnessId {
        HarnessId::Claude
    }

    fn detect(&self, home: &Path) -> bool {
        home.join(".claude").is_dir() || binary_on_path("claude")
    }

    fn settings_file(&self, t: &Targets) -> (std::path::PathBuf, Fmt) {
        (
            t.scoped(".claude/settings.json", ".claude/settings.json"),
            Fmt::Json,
        )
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
                dst: t.scoped(".claude/skills", ".claude/skills").join(&s.name),
            }],
            Component::Agent(a) => vec![Action::CopyFile {
                src: pkg.root.join(&a.path),
                dst: t
                    .scoped(".claude/agents", ".claude/agents")
                    .join(format!("{}.md", a.name)),
            }],
            Component::Command(c) => vec![Action::CopyFile {
                src: pkg.root.join(&c.path),
                dst: t
                    .scoped(".claude/commands", ".claude/commands")
                    .join(format!("{}.md", c.name)),
            }],
            Component::Mcp(m) => {
                // User scope: ~/.claude.json; project scope: .mcp.json. Sub
                // scope mirrors the user layout at the overlay's fake-home
                // root; materialize merges it into the session ~/.claude.json.
                let file = match t.scope {
                    Scope::User | Scope::Sub => t.home.join(".claude.json"),
                    Scope::Project => t.project_root.join(".mcp.json"),
                };
                vec![Action::MergeSettings {
                    file,
                    fmt: Fmt::Json,
                    fragment: json!({"mcpServers": {m.name.clone(): mcp_entry(m)}}),
                }]
            }
            Component::Hook(h) => {
                let Some(event) = native_event(&h.event) else {
                    return Err(unsupported("claude", &format!("hook event '{}'", h.event)));
                };
                let hooks_dir = t.scoped(".claude/aicore-hooks", ".claude/aicore-hooks");
                let (copy, command) = hook_command_action(pkg, h, &hooks_dir);
                let entry = marked_hook_entry(pkg, h, &command);
                let (file, fmt) = self.settings_file(t);
                let mut actions = Vec::new();
                actions.extend(copy);
                actions.push(Action::MergeSettings {
                    file,
                    fmt,
                    fragment: json!({"hooks": {event: [entry]}}),
                });
                actions
            }
        })
    }
}
