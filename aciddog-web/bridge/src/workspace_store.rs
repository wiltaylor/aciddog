use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use wcl_lang::{Document, Value};

use crate::sessions::HARNESSES;

/// An agent definition declared in `workspace.wcl`:
///
/// ```wcl
/// agent "testbot" {
///   harness = "claude"
///   model = "claude-sonnet-5"
///   prompt = "You are testbot."
///   pinned = true
/// }
/// ```
///
/// Instances are spawned from a definition via
/// `aciddog-run run --detach --agent-name <name> …`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct AgentDef {
    pub name: String,
    pub harness: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// aciddog-subman account instances run under (provider implied by the
    /// harness); None = the globally active account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<String>,
    /// Vault capabilities injected into instances of this definition.
    #[serde(default)]
    pub vaults: Vec<VaultGrant>,
    /// Harness tool ids disabled for instances of this definition (ids from
    /// `aciddog-pkg harness tools`; unknown ids are kept — dropping them
    /// would silently widen permissions).
    #[serde(default)]
    pub disabled_tools: Vec<String>,
    /// Keep one workspace-scoped instance running continuously.
    #[serde(default)]
    pub pinned: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VaultGrant {
    /// `global/<name>` or `workspace/<name>`.
    pub vault: String,
    /// `read` or `write`.
    pub access: String,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VaultDef {
    pub name: String,
}

/// A git repository declared in `workspace.wcl`:
///
/// ```wcl
/// repo "aciddog" {
///   url = "https://github.com/you/aciddog.git"
///   credential = "gh-work"
/// }
/// ```
///
/// The checkout lives at `<workspace root>/<name>`; worktrees under
/// `<workspace root>/<name>/.tree/<wt-name>`. `credential` names an entry in
/// the bridge's git-credential store — never secret material.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RepoDef {
    pub name: String,
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

#[derive(Debug, Clone)]
pub struct StoredWorkspace {
    pub id: String,
    pub name: String,
    pub root: PathBuf,
    pub agents: Vec<AgentDef>,
    pub vaults: Vec<VaultDef>,
    pub repos: Vec<RepoDef>,
}

pub fn discover(base: &Path) -> Result<Vec<StoredWorkspace>> {
    std::fs::create_dir_all(base)
        .with_context(|| format!("create workspace directory {}", base.display()))?;
    let mut out = Vec::new();
    for entry in std::fs::read_dir(base)? {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                tracing::warn!("workspace entry: {e}");
                continue;
            }
        };
        let root = entry.path();
        let kind = match entry.file_type() {
            Ok(kind) => kind,
            Err(_) => continue,
        };
        if !kind.is_dir() || kind.is_symlink() {
            continue;
        }
        let config = root.join("workspace.wcl");
        if !config.is_file() {
            continue;
        }
        match read(&root) {
            Ok(ws) => out.push(ws),
            Err(e) => tracing::warn!(path = %config.display(), "skipping invalid workspace: {e:#}"),
        }
    }
    out.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(out)
}

pub fn read(root: &Path) -> Result<StoredWorkspace> {
    let config = root.join("workspace.wcl");
    let doc = Document::from_file(&config)
        .map_err(|e| anyhow::anyhow!("{e:?}"))
        .with_context(|| format!("parse {}", config.display()))?;
    let block = doc.get("workspace").context("missing workspace block")?;
    let id = block
        .child("id")
        .and_then(|v| v.value().ok())
        .as_ref()
        .and_then(as_string)
        .context("workspace.id must be a string")?;
    let name = block
        .child("name")
        .and_then(|v| v.value().ok())
        .as_ref()
        .and_then(as_string)
        .context("workspace.name must be a string")?;
    let dir = root
        .file_name()
        .and_then(|v| v.to_str())
        .context("invalid workspace directory")?;
    if id != dir || !valid_slug(&id) {
        bail!("workspace.id must match its directory slug")
    }
    Ok(StoredWorkspace {
        id,
        name,
        root: root.to_path_buf(),
        agents: read_agents(&doc, &config),
        vaults: read_vaults(&doc, &config),
        repos: read_repos(&doc, &config),
    })
}

/// Parse the top-level `agent "<name>" { … }` blocks. An invalid block warns
/// and is skipped — it must never make the whole workspace unreadable (that
/// would hide it from `discover`).
fn read_agents(doc: &Document, config: &Path) -> Vec<AgentDef> {
    let mut agents: Vec<AgentDef> = Vec::new();
    for block in doc.blocks().filter(|b| b.kind() == "agent") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|ls| ls.into_iter().next())
            .as_ref()
            .and_then(as_string)
        else {
            tracing::warn!(path = %config.display(), "skipping agent block without a name label");
            continue;
        };
        if !valid_slug(&name) {
            tracing::warn!(path = %config.display(), agent = %name, "skipping agent: name must be a kebab-case slug");
            continue;
        }
        if agents.iter().any(|a| a.name == name) {
            tracing::warn!(path = %config.display(), agent = %name, "skipping duplicate agent definition");
            continue;
        }
        let field = |key: &str| {
            block
                .field(key)
                .and_then(|f| f.value().ok())
                .and_then(as_string)
        };
        let bool_field = |key: &str| {
            block
                .field(key)
                .and_then(|f| f.value().ok())
                .and_then(|value| match value {
                    Value::Bool(value) => Some(*value),
                    _ => None,
                })
        };
        let Some(harness) = field("harness") else {
            tracing::warn!(path = %config.display(), agent = %name, "skipping agent: missing harness");
            continue;
        };
        if !HARNESSES.contains(&harness.as_str()) {
            tracing::warn!(
                path = %config.display(), agent = %name, harness = %harness,
                "skipping agent: unknown harness (expected one of {})", HARNESSES.join(", ")
            );
            continue;
        }
        agents.push(AgentDef {
            name: name.clone(),
            harness,
            model: field("model").filter(|s| !s.is_empty()),
            // Heredoc values carry a trailing newline; normalize so
            // parse↔write round-trips.
            prompt: field("prompt")
                .map(|p| p.trim_end_matches('\n').to_string())
                .filter(|s| !s.is_empty()),
            subscription: field("subscription").filter(|s| !s.is_empty()),
            vaults: block.blocks().filter(|b| b.kind() == "vault").filter_map(|grant| {
                let selector = grant.labels().ok()?.into_iter().next().as_ref().and_then(as_string)?;
                let access = grant.field("access").and_then(|f| f.value().ok()).and_then(as_string)?;
                if !valid_vault_selector(&selector) || !matches!(access.as_str(), "read" | "write") {
                    tracing::warn!(path = %config.display(), agent = %name, vault = %selector, "skipping invalid vault grant");
                    return None;
                }
                Some(VaultGrant { vault: selector, access })
            }).collect(),
            disabled_tools: {
                let mut tools: Vec<String> = block
                    .field("disabled_tools")
                    .and_then(|f| f.value().ok())
                    .map(|value| match value {
                        Value::List(items) => items
                            .iter()
                            .filter_map(as_string)
                            .filter(|s| !s.is_empty())
                            .collect(),
                        _ => Vec::new(),
                    })
                    .unwrap_or_default();
                let mut seen = std::collections::HashSet::new();
                tools.retain(|t| seen.insert(t.clone()));
                tools
            },
            pinned: bool_field("pinned").unwrap_or(false),
        });
    }
    agents
}

fn read_vaults(doc: &Document, config: &Path) -> Vec<VaultDef> {
    let mut vaults = Vec::new();
    for block in doc.blocks().filter(|b| b.kind() == "vault") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|v| v.into_iter().next())
            .as_ref()
            .and_then(as_string)
        else {
            tracing::warn!(path = %config.display(), "skipping vault without a name");
            continue;
        };
        if !valid_slug(&name) || vaults.iter().any(|v: &VaultDef| v.name == name) {
            tracing::warn!(path = %config.display(), vault = %name, "skipping invalid or duplicate vault");
            continue;
        }
        vaults.push(VaultDef { name });
    }
    vaults
}

/// Parse the top-level `repo "<name>" { … }` blocks. Same leniency contract
/// as `read_agents`: an invalid block warns and is skipped.
fn read_repos(doc: &Document, config: &Path) -> Vec<RepoDef> {
    let mut repos: Vec<RepoDef> = Vec::new();
    for block in doc.blocks().filter(|b| b.kind() == "repo") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|ls| ls.into_iter().next())
            .as_ref()
            .and_then(as_string)
        else {
            tracing::warn!(path = %config.display(), "skipping repo block without a name label");
            continue;
        };
        if !valid_slug(&name) {
            tracing::warn!(path = %config.display(), repo = %name, "skipping repo: name must be a kebab-case slug");
            continue;
        }
        if repos.iter().any(|r| r.name == name) {
            tracing::warn!(path = %config.display(), repo = %name, "skipping duplicate repo definition");
            continue;
        }
        let field = |key: &str| {
            block
                .field(key)
                .and_then(|f| f.value().ok())
                .and_then(as_string)
        };
        let Some(url) = field("url").filter(|s| !s.is_empty()) else {
            tracing::warn!(path = %config.display(), repo = %name, "skipping repo: missing url");
            continue;
        };
        repos.push(RepoDef {
            name,
            url,
            credential: field("credential").filter(|s| !s.is_empty()),
        });
    }
    repos
}

pub fn create(base: &Path, requested_name: &str) -> Result<StoredWorkspace> {
    std::fs::create_dir_all(base)?;
    let display = if requested_name.trim().is_empty() {
        "Workspace"
    } else {
        requested_name.trim()
    };
    let stem = slugify(display);
    let mut id = stem.clone();
    let mut suffix = 2;
    while base.join(&id).exists() {
        id = format!("{stem}-{suffix}");
        suffix += 1;
    }
    let root = base.join(&id);
    std::fs::create_dir(&root)?;
    let ws = StoredWorkspace {
        id,
        name: display.to_string(),
        root,
        agents: Vec::new(),
        vaults: Vec::new(),
        repos: Vec::new(),
    };
    if let Err(e) = write(&ws) {
        let _ = std::fs::remove_dir(&ws.root);
        return Err(e);
    }
    Ok(ws)
}

/// Regenerate `workspace.wcl` canonically: the workspace block plus one
/// `agent`/`repo` block per definition. The file is bridge-owned;
/// hand-written comments do not survive a rewrite.
pub fn write(ws: &StoredWorkspace) -> Result<()> {
    let mut content = format!(
        "workspace {{\n  version = 1\n  id = \"{}\"\n  name = {}\n}}\n",
        ws.id,
        quote(&ws.name)
    );
    for repo in &ws.repos {
        content.push_str(&format!(
            "\nrepo \"{}\" {{\n  url = {}\n",
            repo.name,
            quote(&repo.url)
        ));
        if let Some(credential) = &repo.credential {
            content.push_str(&format!("  credential = {}\n", quote(credential)));
        }
        content.push_str("}\n");
    }
    for vault in &ws.vaults {
        content.push_str(&format!("\nvault \"{}\" {{}}\n", vault.name));
    }
    for agent in &ws.agents {
        content.push_str(&format!(
            "\nagent \"{}\" {{\n  harness = \"{}\"\n",
            agent.name, agent.harness
        ));
        if let Some(model) = &agent.model {
            content.push_str(&format!("  model = {}\n", quote(model)));
        }
        if let Some(subscription) = &agent.subscription {
            content.push_str(&format!("  subscription = {}\n", quote(subscription)));
        }
        if let Some(prompt) = &agent.prompt {
            content.push_str(&format!("  prompt = {}\n", prompt_literal(prompt)));
        }
        if !agent.disabled_tools.is_empty() {
            content.push_str(&format!(
                "  disabled_tools = [{}]\n",
                agent
                    .disabled_tools
                    .iter()
                    .map(|t| quote(t))
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
        if agent.pinned {
            content.push_str("  pinned = true\n");
        }
        for grant in &agent.vaults {
            content.push_str(&format!(
                "  vault {} {{ access = {} }}\n",
                quote(&grant.vault),
                quote(&grant.access)
            ));
        }
        content.push_str("}\n");
    }
    let path = ws.root.join("workspace.wcl");
    let tmp = ws.root.join(".workspace.wcl.tmp");
    std::fs::write(&tmp, content)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// Rewrite only the identity, preserving the agent and repo definitions on
/// disk (the in-memory `Workspace` doesn't carry the agents).
pub fn write_identity(root: &Path, id: &str, name: &str) -> Result<()> {
    let (agents, vaults, repos) = read(root)
        .map(|ws| (ws.agents, ws.vaults, ws.repos))
        .unwrap_or_default();
    write(&StoredWorkspace {
        id: id.to_string(),
        name: name.to_string(),
        root: root.to_path_buf(),
        agents,
        vaults,
        repos,
    })
}

pub fn add_vault(root: &Path, name: &str) -> Result<()> {
    if !valid_slug(name) {
        bail!("vault name must be a kebab-case slug");
    }
    let mut ws = read(root)?;
    if ws.vaults.iter().any(|v| v.name == name) {
        bail!("vault already exists");
    }
    ws.vaults.push(VaultDef {
        name: name.to_string(),
    });
    write(&ws)
}

pub fn delete_vault(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    let before = ws.vaults.len();
    ws.vaults.retain(|v| v.name != name);
    if before == ws.vaults.len() {
        bail!("vault not found");
    }
    let selector = format!("workspace/{name}");
    for agent in &mut ws.agents {
        agent.vaults.retain(|g| g.vault != selector);
    }
    write(&ws)
}

pub fn remove_vault_grants(root: &Path, selector: &str) -> Result<()> {
    let mut ws = read(root)?;
    for agent in &mut ws.agents {
        agent.vaults.retain(|grant| grant.vault != selector);
    }
    write(&ws)
}

fn valid_vault_selector(value: &str) -> bool {
    value
        .split_once('/')
        .is_some_and(|(scope, name)| matches!(scope, "global" | "workspace") && valid_slug(name))
}

/// Insert or replace an agent definition. `prev_name` is the definition being
/// replaced (rename support); defaults to `def.name`.
pub fn upsert_agent(root: &Path, def: AgentDef, prev_name: Option<&str>) -> Result<()> {
    let mut ws = read(root)?;
    let prev = prev_name.unwrap_or(&def.name);
    if def.name != prev && ws.agents.iter().any(|a| a.name == def.name) {
        bail!("an agent named \"{}\" already exists", def.name);
    }
    match ws.agents.iter_mut().find(|a| a.name == prev) {
        Some(slot) => *slot = def,
        None if prev_name.is_some() => bail!("no agent named \"{prev}\""),
        None => ws.agents.push(def),
    }
    write(&ws)
}

pub fn delete_agent(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    let before = ws.agents.len();
    ws.agents.retain(|a| a.name != name);
    if ws.agents.len() == before {
        bail!("no agent named \"{name}\"");
    }
    write(&ws)
}

/// Insert or replace a repo definition (keyed by name).
pub fn upsert_repo(root: &Path, def: RepoDef) -> Result<()> {
    let mut ws = read(root)?;
    match ws.repos.iter_mut().find(|r| r.name == def.name) {
        Some(slot) => *slot = def,
        None => ws.repos.push(def),
    }
    write(&ws)
}

pub fn delete_repo(root: &Path, name: &str) -> Result<()> {
    let mut ws = read(root)?;
    let before = ws.repos.len();
    ws.repos.retain(|r| r.name != name);
    if ws.repos.len() == before {
        bail!("no repo named \"{name}\"");
    }
    write(&ws)
}

/// A WCL double-quoted string literal (escapes: `\\ \" \n \t \r`).
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// Multi-line prompts prefer a raw heredoc (readable, no escaping); fall back
/// to a quoted literal when the heredoc lexer would alter the body (common
/// indent is stripped, whitespace-only lines are blanked).
fn prompt_literal(prompt: &str) -> String {
    if !prompt.contains('\n') {
        return quote(prompt);
    }
    let heredoc_safe = !prompt.contains('\r')
        && prompt
            .lines()
            .any(|l| !l.is_empty() && !l.starts_with([' ', '\t']))
        && !prompt
            .lines()
            .any(|l| !l.is_empty() && l.chars().all(char::is_whitespace));
    if !heredoc_safe {
        return quote(prompt);
    }
    let mut tag = "PROMPT".to_string();
    let mut n = 1;
    while prompt.lines().any(|l| l.trim() == tag) {
        n += 1;
        tag = format!("PROMPT{n}");
    }
    format!("<<'{tag}'\n{prompt}\n{tag}")
}

pub fn delete(base: &Path, root: &Path) -> Result<()> {
    let base = std::fs::canonicalize(base)?;
    let root = std::fs::canonicalize(root)?;
    if root.parent() != Some(base.as_path()) {
        bail!("workspace is not an immediate child of the workspace directory")
    }
    if std::fs::symlink_metadata(&root)?.file_type().is_symlink() {
        bail!("refusing to delete a symlink workspace")
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

fn as_string(value: &Value) -> Option<String> {
    match value {
        Value::Utf8(s) | Value::Ascii(s) | Value::Identifier(s) | Value::Symbol(s) => {
            Some(s.clone())
        }
        _ => None,
    }
}

pub(crate) fn valid_slug(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('-')
        && !s.ends_with('-')
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

pub(crate) fn slugify(name: &str) -> String {
    let slug = name
        .to_ascii_lowercase()
        .chars()
        .fold(String::new(), |mut out, c| {
            if c.is_ascii_alphanumeric() {
                out.push(c);
            } else if !out.ends_with('-') {
                out.push('-');
            }
            out
        });
    let slug = slug.trim_matches('-');
    if slug.is_empty() {
        "workspace".into()
    } else {
        slug.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn creates_discovers_and_renames_workspaces() {
        let temp = tempfile::tempdir().unwrap();
        let first = create(temp.path(), "My Project").unwrap();
        let second = create(temp.path(), "My Project").unwrap();
        assert_eq!(first.id, "my-project");
        assert_eq!(second.id, "my-project-2");
        let mut loaded = discover(temp.path()).unwrap();
        assert_eq!(loaded.len(), 2);
        loaded[0].name = "Renamed".into();
        write(&loaded[0]).unwrap();
        assert_eq!(read(&loaded[0].root).unwrap().name, "Renamed");
    }

    #[test]
    fn ignores_directories_without_metadata_and_rejects_non_child_delete() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::create_dir(temp.path().join("plain-project")).unwrap();
        assert!(discover(temp.path()).unwrap().is_empty());
        let outside = tempfile::tempdir().unwrap();
        assert!(delete(temp.path(), outside.path()).is_err());
    }

    #[test]
    fn agent_definitions_round_trip_including_multiline_prompts() {
        let temp = tempfile::tempdir().unwrap();
        let mut ws = create(temp.path(), "Agents").unwrap();
        ws.agents = vec![
            AgentDef {
                name: "testbot".into(),
                harness: "claude".into(),
                model: Some("claude-sonnet-5".into()),
                prompt: Some("You are testbot.\nReply \"briefly\" — with ${care}.".into()),
                subscription: Some("work-account".into()),
                vaults: vec![VaultGrant {
                    vault: "global/shared".into(),
                    access: "read".into(),
                }],
                disabled_tools: vec!["WebSearch".into(), "Bash".into()],
                pinned: true,
            },
            AgentDef {
                name: "plain".into(),
                harness: "codex".into(),
                model: None,
                prompt: Some("one line with \\backslash".into()),
                subscription: None,
                vaults: Vec::new(),
                disabled_tools: Vec::new(),
                pinned: false,
            },
        ];
        ws.vaults = vec![VaultDef {
            name: "project-memory".into(),
        }];
        write(&ws).unwrap();
        let source = std::fs::read_to_string(ws.root.join("workspace.wcl")).unwrap();
        assert!(source.contains("pinned = true"));
        assert_eq!(source.matches("pinned =").count(), 1);
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.agents, ws.agents);
        assert_eq!(loaded.vaults, ws.vaults);

        // An indented multi-line prompt survives via the quoted fallback
        // (a heredoc would strip the common indent).
        ws.agents[0].prompt = Some("  indented\n  lines".into());
        write(&ws).unwrap();
        assert_eq!(
            read(&ws.root).unwrap().agents[0].prompt,
            ws.agents[0].prompt
        );
    }

    #[test]
    fn upsert_delete_and_identity_rewrite_preserve_agents() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Agents").unwrap();
        let def = AgentDef {
            name: "testbot".into(),
            harness: "claude".into(),
            model: None,
            prompt: None,
            subscription: None,
            vaults: Vec::new(),
            disabled_tools: Vec::new(),
            pinned: false,
        };
        upsert_agent(&ws.root, def.clone(), None).unwrap();
        // Update in place.
        let updated = AgentDef {
            model: Some("claude-sonnet-5".into()),
            ..def.clone()
        };
        upsert_agent(&ws.root, updated.clone(), None).unwrap();
        assert_eq!(read(&ws.root).unwrap().agents, vec![updated.clone()]);
        // Rename.
        let renamed = AgentDef {
            name: "helper".into(),
            ..updated
        };
        upsert_agent(&ws.root, renamed.clone(), Some("testbot")).unwrap();
        assert_eq!(read(&ws.root).unwrap().agents, vec![renamed.clone()]);
        // Renaming onto an existing name fails.
        upsert_agent(&ws.root, def.clone(), None).unwrap();
        let clash = AgentDef {
            name: "helper".into(),
            ..def
        };
        assert!(upsert_agent(&ws.root, clash, Some("testbot")).is_err());
        // Workspace rename keeps the definitions.
        write_identity(&ws.root, &ws.id, "Renamed").unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.name, "Renamed");
        assert_eq!(loaded.agents.len(), 2);
        // Delete.
        delete_agent(&ws.root, "helper").unwrap();
        assert_eq!(read(&ws.root).unwrap().agents.len(), 1);
        assert!(delete_agent(&ws.root, "helper").is_err());
    }

    #[test]
    fn repo_definitions_round_trip_and_survive_identity_rewrite() {
        let temp = tempfile::tempdir().unwrap();
        let mut ws = create(temp.path(), "Repos").unwrap();
        ws.repos = vec![
            RepoDef {
                name: "aciddog".into(),
                url: "https://github.com/you/aciddog.git".into(),
                credential: Some("gh-work".into()),
            },
            RepoDef {
                name: "notes".into(),
                url: "git@github.com:you/notes.git".into(),
                credential: None,
            },
        ];
        write(&ws).unwrap();
        assert_eq!(read(&ws.root).unwrap().repos, ws.repos);

        // Identity rewrite keeps repos (and agents).
        write_identity(&ws.root, &ws.id, "Renamed").unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.name, "Renamed");
        assert_eq!(loaded.repos, ws.repos);
    }

    #[test]
    fn upsert_and_delete_repo() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Repos").unwrap();
        let def = RepoDef {
            name: "aciddog".into(),
            url: "https://example.com/a.git".into(),
            credential: None,
        };
        upsert_repo(&ws.root, def.clone()).unwrap();
        // Replace in place.
        let updated = RepoDef {
            credential: Some("gh-work".into()),
            ..def
        };
        upsert_repo(&ws.root, updated.clone()).unwrap();
        assert_eq!(read(&ws.root).unwrap().repos, vec![updated]);
        delete_repo(&ws.root, "aciddog").unwrap();
        assert!(read(&ws.root).unwrap().repos.is_empty());
        assert!(delete_repo(&ws.root, "aciddog").is_err());
    }

    #[test]
    fn invalid_repo_blocks_are_skipped_not_fatal() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Repos").unwrap();
        let content = format!(
            "workspace {{\n  version = 1\n  id = \"{}\"\n  name = \"Repos\"\n}}\n\n\
             repo \"ok\" {{\n  url = \"https://example.com/a.git\"\n}}\n\n\
             repo \"no-url\" {{\n  credential = \"x\"\n}}\n\n\
             repo \"Bad Name\" {{\n  url = \"https://example.com/b.git\"\n}}\n\n\
             repo \"ok\" {{\n  url = \"https://example.com/dup.git\"\n}}\n",
            ws.id
        );
        std::fs::write(ws.root.join("workspace.wcl"), content).unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.repos.len(), 1);
        assert_eq!(loaded.repos[0].url, "https://example.com/a.git");
    }

    #[test]
    fn invalid_agent_blocks_are_skipped_not_fatal() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Agents").unwrap();
        let content = format!(
            "workspace {{\n  version = 1\n  id = \"{}\"\n  name = \"Agents\"\n}}\n\n\
             agent \"ok\" {{\n  harness = \"claude\"\n}}\n\n\
             agent \"bad-harness\" {{\n  harness = \"nonsense\"\n}}\n\n\
             agent \"ok\" {{\n  harness = \"codex\"\n}}\n",
            ws.id
        );
        std::fs::write(ws.root.join("workspace.wcl"), content).unwrap();
        let loaded = read(&ws.root).unwrap();
        assert_eq!(loaded.agents.len(), 1);
        assert_eq!(loaded.agents[0].harness, "claude");
    }

    #[test]
    fn delete_removes_the_complete_workspace_tree() {
        let temp = tempfile::tempdir().unwrap();
        let ws = create(temp.path(), "Disposable").unwrap();
        std::fs::create_dir(ws.root.join("src")).unwrap();
        std::fs::write(ws.root.join("src/main.rs"), "fn main() {}\n").unwrap();
        delete(temp.path(), &ws.root).unwrap();
        assert!(!ws.root.exists());
    }
}
