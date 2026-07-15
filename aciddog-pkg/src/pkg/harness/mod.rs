//! Per-harness deploy adapters: map normalized components onto each
//! harness's native on-disk layout.

pub mod claude;
pub mod codex;
pub mod copilot;
pub mod omp;
pub mod opencode;
pub mod pi;

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::capability::{Capability, HarnessId};
use super::deploy::actions::{Action, Scope};
use super::deploy::merge::Fmt;
use super::model::types::*;

/// Where deploys resolve paths from.
pub struct Targets<'a> {
    /// $HOME (or a test override).
    pub home: &'a Path,
    pub scope: Scope,
    /// Project root; only meaningful for Scope::Project.
    pub project_root: &'a Path,
}

impl Targets<'_> {
    pub fn scoped(&self, user: impl AsRef<Path>, project: impl AsRef<Path>) -> PathBuf {
        match self.scope {
            // Sub scope: `home` is the pair's overlay dir (a fake $HOME), so
            // adapters lay files out exactly as they would for user scope.
            Scope::User | Scope::Sub => self.home.join(user.as_ref()),
            Scope::Project => self.project_root.join(project.as_ref()),
        }
    }
}

/// A normalized component with its capability requirement.
#[derive(Debug, Clone, Copy)]
pub enum Component<'p> {
    Skill(&'p SkillDecl),
    Agent(&'p AgentDecl),
    Command(&'p CommandDecl),
    Mcp(&'p McpDecl),
    Hook(&'p HookDecl),
}

impl<'p> Component<'p> {
    pub fn all_of(m: &'p PackageManifest) -> Vec<Component<'p>> {
        let mut out: Vec<Component> = Vec::new();
        out.extend(m.skills.iter().map(Component::Skill));
        out.extend(m.agents.iter().map(Component::Agent));
        out.extend(m.commands.iter().map(Component::Command));
        out.extend(m.mcps.iter().map(Component::Mcp));
        out.extend(m.hooks.iter().map(Component::Hook));
        out
    }

    pub fn capability(&self) -> Capability {
        match self {
            Component::Skill(_) => Capability::Skills,
            Component::Agent(_) => Capability::Subagents,
            Component::Command(_) => Capability::Commands,
            Component::Mcp(_) => Capability::Mcp,
            Component::Hook(_) => Capability::Hooks,
        }
    }

    pub fn kind_str(&self) -> &'static str {
        match self {
            Component::Skill(_) => "skill",
            Component::Agent(_) => "agent",
            Component::Command(_) => "command",
            Component::Mcp(_) => "mcp",
            Component::Hook(_) => "hook",
        }
    }

    pub fn name(&self) -> &'p str {
        match self {
            Component::Skill(c) => &c.name,
            Component::Agent(c) => &c.name,
            Component::Command(c) => &c.name,
            Component::Mcp(c) => &c.name,
            Component::Hook(c) => &c.name,
        }
    }

    pub fn harnesses(&self) -> Option<&'p [String]> {
        match self {
            Component::Skill(c) => c.harnesses.as_deref(),
            Component::Agent(c) => c.harnesses.as_deref(),
            Component::Command(c) => c.harnesses.as_deref(),
            Component::Mcp(c) => c.harnesses.as_deref(),
            Component::Hook(c) => c.harnesses.as_deref(),
        }
    }

    pub fn on_unsupported(&self) -> OnUnsupported {
        match self {
            Component::Skill(c) => c.on_unsupported,
            Component::Agent(c) => c.on_unsupported,
            Component::Command(c) => c.on_unsupported,
            Component::Mcp(c) => c.on_unsupported,
            Component::Hook(c) => c.on_unsupported,
        }
    }
}

/// A polyfill available during planning (from the package itself or one of
/// its installed dependencies).
pub struct AvailablePolyfill<'p> {
    pub pkg_root: &'p Path,
    pub decl: &'p PolyfillDecl,
}

#[derive(Debug)]
pub enum PlanError {
    /// Capability genuinely unavailable on this harness (drives
    /// on_unsupported handling in the planner).
    Unsupported {
        reason: String,
    },
    Other(anyhow::Error),
}

impl From<anyhow::Error> for PlanError {
    fn from(e: anyhow::Error) -> Self {
        PlanError::Other(e)
    }
}

pub trait PkgHarness: Sync {
    #[allow(dead_code)]
    fn id(&self) -> HarnessId;

    /// Is this harness present on the machine (config dir or binary)?
    fn detect(&self, home: &Path) -> bool;

    /// The harness's settings file for a scope, and its format.
    fn settings_file(&self, t: &Targets) -> (PathBuf, Fmt);

    fn plan_component(
        &self,
        pkg: &PackageManifest,
        comp: &Component,
        polyfills: &[AvailablePolyfill],
        t: &Targets,
    ) -> Result<Vec<Action>, PlanError>;
}

pub fn harness_impl(id: HarnessId) -> &'static dyn PkgHarness {
    match id {
        HarnessId::Claude => &claude::ClaudePkg,
        HarnessId::Codex => &codex::CodexPkg,
        HarnessId::Copilot => &copilot::CopilotPkg,
        HarnessId::Opencode => &opencode::OpencodePkg,
        HarnessId::Pi => &pi::PiPkg,
        HarnessId::Omp => &omp::OmpPkg,
    }
}

pub fn detect_all(home: &Path) -> Vec<HarnessId> {
    HarnessId::ALL
        .into_iter()
        .filter(|id| harness_impl(*id).detect(home))
        .collect()
}

// ---- shared helpers --------------------------------------------------------

pub(crate) fn binary_on_path(name: &str) -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| dir.join(name).is_file())
}

pub(crate) fn unsupported(harness: &str, what: &str) -> PlanError {
    PlanError::Unsupported {
        reason: format!("{harness} does not support {what}"),
    }
}

/// The `mcpServers`-style JSON entry shared by claude and omp; codex and
/// opencode transform it further.
pub(crate) fn mcp_entry(mcp: &McpDecl) -> Value {
    if let Some(url) = &mcp.url {
        json!({"type": mcp.transport, "url": url})
    } else {
        let mut entry = json!({"command": mcp.command});
        if !mcp.args.is_empty() {
            entry["args"] = json!(mcp.args);
        }
        if !mcp.env.is_empty() {
            entry["env"] = Value::Object(mcp.env.clone());
        }
        entry
    }
}

/// Deploy a hook's script file (when its command references one inside the
/// package) and return the rewritten command line.
pub(crate) fn hook_command_action(
    pkg: &PackageManifest,
    hook: &HookDecl,
    hooks_dir: &Path,
) -> (Option<Action>, String) {
    if let Some(rel) = hook.command.strip_prefix("./") {
        let dst = hooks_dir.join(pkg.name.as_str()).join(rel);
        (
            Some(Action::CopyFile {
                src: pkg.root.join(rel),
                dst: dst.clone(),
            }),
            dst.display().to_string(),
        )
    } else {
        (None, hook.command.clone())
    }
}

/// Marked hook entry for claude-style hooks.<Event> arrays.
pub(crate) fn marked_hook_entry(pkg: &PackageManifest, hook: &HookDecl, command: &str) -> Value {
    let mut inner = json!({"type": "command", "command": command});
    if let Some(t) = hook.timeout {
        inner["timeout"] = json!(t);
    }
    let mut entry = json!({
        crate::pkg::deploy::merge::MARKER_KEY: format!("{}/{}", pkg.name, hook.name),
        "hooks": [inner],
    });
    if let Some(m) = &hook.matcher {
        entry["matcher"] = json!(m);
    }
    entry
}
