use std::path::PathBuf;

/// What to do when a component's target harness can't support it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OnUnsupported {
    #[default]
    Skip,
    Error,
}

impl OnUnsupported {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "skip" => Some(OnUnsupported::Skip),
            "error" => Some(OnUnsupported::Error),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct PackageManifest {
    /// Directory containing package.wcl.
    pub root: PathBuf,
    pub name: String,
    pub version: String,
    pub description: String,
    pub license: Option<String>,
    pub skills: Vec<SkillDecl>,
    pub agents: Vec<AgentDecl>,
    pub commands: Vec<CommandDecl>,
    pub mcps: Vec<McpDecl>,
    pub hooks: Vec<HookDecl>,
    pub settings: Vec<SettingsDecl>,
    pub polyfills: Vec<PolyfillDecl>,
    pub depends: Vec<DependsDecl>,
}

#[derive(Debug, Clone)]
pub struct SkillDecl {
    pub name: String,
    pub path: String,
    pub description: Option<String>,
    pub harnesses: Option<Vec<String>>,
    pub on_unsupported: OnUnsupported,
}

#[derive(Debug, Clone)]
pub struct AgentDecl {
    pub name: String,
    pub path: String,
    pub description: Option<String>,
    pub harnesses: Option<Vec<String>>,
    pub on_unsupported: OnUnsupported,
}

#[derive(Debug, Clone)]
pub struct CommandDecl {
    pub name: String,
    pub path: String,
    pub description: Option<String>,
    pub harnesses: Option<Vec<String>>,
    pub on_unsupported: OnUnsupported,
}

#[derive(Debug, Clone)]
pub struct McpDecl {
    pub name: String,
    pub command: Option<String>,
    pub args: Vec<String>,
    pub transport: String,
    pub url: Option<String>,
    pub env: serde_json::Map<String, serde_json::Value>,
    pub harnesses: Option<Vec<String>>,
    pub on_unsupported: OnUnsupported,
}

#[derive(Debug, Clone)]
pub struct HookDecl {
    pub name: String,
    /// Normalized event: stop | user_prompt | pre_tool | post_tool |
    /// session_start | notification
    pub event: String,
    pub command: String,
    pub matcher: Option<String>,
    pub timeout: Option<u64>,
    pub harnesses: Option<Vec<String>>,
    pub on_unsupported: OnUnsupported,
}

#[derive(Debug, Clone)]
pub struct SettingsDecl {
    pub harness: String,
    /// "user" | "project" | "any"
    pub scope: String,
    /// Free-form fragment in the harness's native shape.
    pub values: serde_json::Value,
}

#[derive(Debug, Clone)]
pub struct PolyfillDecl {
    pub name: String,
    pub harness: String,
    /// Capability names: "subagents" | "mcp" | "hooks"
    pub provides: Vec<String>,
    pub extension: String,
    pub component_dirs: Vec<ComponentDirDecl>,
}

#[derive(Debug, Clone)]
pub struct ComponentDirDecl {
    /// "agent" | "mcp" | "hook"
    pub kind: String,
    pub target: String,
}

#[derive(Debug, Clone)]
pub struct DependsDecl {
    pub pkg: String,
    pub version: Option<String>,
}

/// repo.wcl at the root of a package repository.
#[derive(Debug, Clone)]
pub struct RepoManifest {
    pub name: String,
    pub description: Option<String>,
    pub packages: Vec<RepoPackageDecl>,
    pub externals: Vec<RepoExternalDecl>,
}

#[derive(Debug, Clone)]
pub struct RepoPackageDecl {
    pub name: String,
    pub path: String,
}

#[derive(Debug, Clone)]
pub struct RepoExternalDecl {
    pub name: String,
    pub git: String,
    pub tag: Option<String>,
    pub rev: Option<String>,
    pub branch: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Profile {
    pub name: String,
    pub description: Option<String>,
    pub scope: String,
    pub harnesses: Option<Vec<String>>,
    pub uses: Vec<ProfileUse>,
}

#[derive(Debug, Clone)]
pub struct ProfileUse {
    pub pkg: String,
    pub harnesses: Option<Vec<String>>,
}

#[derive(Debug, Clone, Default)]
pub struct LockFile {
    pub packages: Vec<LockEntry>,
}

#[derive(Debug, Clone)]
pub struct LockEntry {
    pub name: String,
    pub repo: String,
    pub rev: String,
    pub version: String,
}

/// Configured repositories (repos.wcl).
#[derive(Debug, Clone, Default)]
pub struct RepoRefs {
    pub repos: Vec<RepoRef>,
}

#[derive(Debug, Clone)]
pub struct RepoRef {
    pub name: String,
    pub url: String,
    /// Read-only: cannot be removed or repointed, and promote/authoring
    /// refuse to push to it (the container's built-in repo).
    pub readonly: bool,
}
