//! Load and validate aicore's WCL files into plain structs. Documents are
//! opened with the embedded vocab appended as a system import; WCL schema
//! validation runs on open and any violations abort the load.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use wcl_lang::{Block, Document, Environment, Value};

use super::types::*;
use crate::config::{value_as_bool, value_as_string, value_as_u64};
use crate::pkg::vocab;

fn open_validated(path: &Path, import: &str) -> Result<Document> {
    let source = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let augmented = vocab::with_import(&source, import);
    let env = Environment::new();
    let name = path.display().to_string();
    let base = path.parent().map(|p| p.to_path_buf());
    let doc = Document::open_at_with_loader(&augmented, &name, base, &env, vocab::loader())
        .map_err(|e| anyhow!("{}: {e:?}", path.display()))?;

    let errors = doc.schema_errors();
    if !errors.is_empty() {
        let mut msg = format!("{}: schema violations:", path.display());
        for e in errors {
            msg.push_str(&format!("\n  - {e}"));
        }
        bail!(msg);
    }
    Ok(doc)
}

// ---- field helpers -------------------------------------------------------

fn label0(b: &Block, what: &str) -> Result<String> {
    b.labels()
        .ok()
        .and_then(|ls| ls.into_iter().next())
        .and_then(|v| value_as_string(&v))
        .ok_or_else(|| anyhow!("{what} block is missing its name label"))
}

fn str_field(b: &Block, name: &str) -> Option<String> {
    b.field(name)?.value().ok().and_then(value_as_string)
}

fn req_str(b: &Block, name: &str, what: &str) -> Result<String> {
    str_field(b, name).ok_or_else(|| anyhow!("{what}: missing required field '{name}'"))
}

fn u64_field(b: &Block, name: &str) -> Option<u64> {
    b.field(name)?.value().ok().and_then(value_as_u64)
}

fn bool_field(b: &Block, name: &str) -> Option<bool> {
    b.field(name)?.value().ok().and_then(value_as_bool)
}

fn str_list(b: &Block, name: &str) -> Option<Vec<String>> {
    let v = b.field(name)?.value().ok()?;
    match v {
        Value::List(items) => Some(items.iter().filter_map(value_as_string).collect()),
        _ => None,
    }
}

fn on_unsupported(b: &Block, what: &str) -> Result<OnUnsupported> {
    match str_field(b, "on_unsupported") {
        None => Ok(OnUnsupported::default()),
        Some(s) => OnUnsupported::parse(&s)
            .ok_or_else(|| anyhow!("{what}: on_unsupported must be \"skip\" or \"error\"")),
    }
}

/// Convert a (schemaless) block into JSON by walking its literal fields and
/// nested blocks. (WCL's `to_record_value` projects through the schema, and
/// a `@schemaless` type declares no fields — it would come back empty.)
fn block_json(b: &Block) -> Result<serde_json::Value> {
    let mut map = serde_json::Map::new();
    for f in b.fields() {
        let v = f
            .value()
            .map_err(|e| anyhow!("failed to evaluate field '{}': {e}", f.name()))?;
        map.insert(
            f.name().to_string(),
            serde_json::to_value(v).context("failed to convert WCL value to JSON")?,
        );
    }
    for c in b.blocks() {
        map.insert(c.kind().to_string(), block_json(&c)?);
    }
    Ok(serde_json::Value::Object(map))
}

fn child_blocks<'a>(b: &'a Block<'a>, kind: &'a str) -> impl Iterator<Item = Block<'a>> + 'a {
    b.blocks().filter(move |c| c.kind() == kind)
}

// ---- package.wcl ---------------------------------------------------------

pub fn load_package(dir: &Path) -> Result<PackageManifest> {
    let path = dir.join("package.wcl");
    let doc = open_validated(&path, vocab::PACKAGE_IMPORT)?;
    let pkg = doc
        .block("package")
        .ok_or_else(|| anyhow!("{}: no `package` block", path.display()))?;

    let name = label0(&pkg, "package")?;
    let mut manifest = PackageManifest {
        root: dir.to_path_buf(),
        name: name.clone(),
        version: req_str(&pkg, "version", &name)?,
        description: req_str(&pkg, "description", &name)?,
        license: str_field(&pkg, "license"),
        skills: vec![],
        agents: vec![],
        commands: vec![],
        mcps: vec![],
        hooks: vec![],
        settings: vec![],
        polyfills: vec![],
        depends: vec![],
    };

    for b in pkg.blocks() {
        match b.kind() {
            "skill" => {
                let name = label0(&b, "skill")?;
                manifest.skills.push(SkillDecl {
                    path: req_str(&b, "path", &format!("skill {name}"))?,
                    description: str_field(&b, "description"),
                    harnesses: str_list(&b, "harnesses"),
                    on_unsupported: on_unsupported(&b, &format!("skill {name}"))?,
                    name,
                });
            }
            "agent" => {
                let name = label0(&b, "agent")?;
                manifest.agents.push(AgentDecl {
                    path: req_str(&b, "path", &format!("agent {name}"))?,
                    description: str_field(&b, "description"),
                    harnesses: str_list(&b, "harnesses"),
                    on_unsupported: on_unsupported(&b, &format!("agent {name}"))?,
                    name,
                });
            }
            "command" => {
                let name = label0(&b, "command")?;
                manifest.commands.push(CommandDecl {
                    path: req_str(&b, "path", &format!("command {name}"))?,
                    description: str_field(&b, "description"),
                    harnesses: str_list(&b, "harnesses"),
                    on_unsupported: on_unsupported(&b, &format!("command {name}"))?,
                    name,
                });
            }
            "mcp" => {
                let name = label0(&b, "mcp")?;
                let env = match b.block("env") {
                    Some(env) => match block_json(&env)? {
                        serde_json::Value::Object(m) => m,
                        _ => Default::default(),
                    },
                    None => Default::default(),
                };
                let transport = str_field(&b, "transport").unwrap_or_else(|| "stdio".to_string());
                let url = str_field(&b, "url");
                let command = str_field(&b, "command");
                if transport == "stdio" && command.is_none() {
                    bail!("mcp {name}: stdio transport requires 'command'");
                }
                if transport != "stdio" && url.is_none() {
                    bail!("mcp {name}: {transport} transport requires 'url'");
                }
                manifest.mcps.push(McpDecl {
                    command,
                    args: str_list(&b, "args").unwrap_or_default(),
                    transport,
                    url,
                    env,
                    harnesses: str_list(&b, "harnesses"),
                    on_unsupported: on_unsupported(&b, &format!("mcp {name}"))?,
                    name,
                });
            }
            "hook" => {
                let name = label0(&b, "hook")?;
                let event = req_str(&b, "event", &format!("hook {name}"))?;
                const EVENTS: &[&str] = &[
                    "stop",
                    "user_prompt",
                    "pre_tool",
                    "post_tool",
                    "session_start",
                    "notification",
                ];
                if !EVENTS.contains(&event.as_str()) {
                    bail!("hook {name}: unknown event '{event}' (expected one of {EVENTS:?})");
                }
                manifest.hooks.push(HookDecl {
                    event,
                    command: req_str(&b, "command", &format!("hook {name}"))?,
                    matcher: str_field(&b, "matcher"),
                    timeout: u64_field(&b, "timeout"),
                    harnesses: str_list(&b, "harnesses"),
                    on_unsupported: on_unsupported(&b, &format!("hook {name}"))?,
                    name,
                });
            }
            "settings" => {
                let harness = label0(&b, "settings")?;
                let values = b
                    .block("values")
                    .ok_or_else(|| anyhow!("settings {harness}: missing values block"))?;
                manifest.settings.push(SettingsDecl {
                    scope: str_field(&b, "scope").unwrap_or_else(|| "any".to_string()),
                    values: block_json(&values)?,
                    harness,
                });
            }
            "polyfill" => {
                let name = label0(&b, "polyfill")?;
                manifest.polyfills.push(PolyfillDecl {
                    harness: req_str(&b, "harness", &format!("polyfill {name}"))?,
                    provides: str_list(&b, "provides").unwrap_or_default(),
                    extension: req_str(&b, "extension", &format!("polyfill {name}"))?,
                    component_dirs: child_blocks(&b, "component_dir")
                        .map(|c| {
                            Ok(ComponentDirDecl {
                                kind: label0(&c, "component_dir")?,
                                target: req_str(&c, "target", "component_dir")?,
                            })
                        })
                        .collect::<Result<Vec<_>>>()?,
                    name,
                });
            }
            "depends" => {
                manifest.depends.push(DependsDecl {
                    pkg: label0(&b, "depends")?,
                    version: str_field(&b, "version"),
                });
            }
            _ => {}
        }
    }

    // Referenced component paths must exist inside the package.
    for (what, rel) in manifest
        .skills
        .iter()
        .map(|s| (format!("skill {}", s.name), &s.path))
        .chain(
            manifest
                .agents
                .iter()
                .map(|a| (format!("agent {}", a.name), &a.path)),
        )
        .chain(
            manifest
                .commands
                .iter()
                .map(|c| (format!("command {}", c.name), &c.path)),
        )
        .chain(
            manifest
                .polyfills
                .iter()
                .map(|p| (format!("polyfill {}", p.name), &p.extension)),
        )
    {
        let p = dir.join(rel);
        if !p.exists() {
            bail!("{what}: path {rel} does not exist in the package");
        }
    }
    for s in &manifest.skills {
        if !dir.join(&s.path).join("SKILL.md").exists() {
            bail!("skill {}: {}/SKILL.md not found", s.name, s.path);
        }
    }

    Ok(manifest)
}

// ---- repo.wcl ------------------------------------------------------------

pub fn load_repo_manifest(dir: &Path) -> Result<RepoManifest> {
    let path = dir.join("repo.wcl");
    let doc = open_validated(&path, vocab::REPO_IMPORT)?;
    let repo = doc
        .block("repo")
        .ok_or_else(|| anyhow!("{}: no `repo` block", path.display()))?;

    let mut manifest = RepoManifest {
        name: label0(&repo, "repo")?,
        description: str_field(&repo, "description"),
        packages: vec![],
        externals: vec![],
    };
    for b in repo.blocks() {
        match b.kind() {
            "package" => manifest.packages.push(RepoPackageDecl {
                name: label0(&b, "package")?,
                path: req_str(&b, "path", "repo package")?,
            }),
            "external" => {
                let name = label0(&b, "external")?;
                let ext = RepoExternalDecl {
                    git: req_str(&b, "git", &format!("external {name}"))?,
                    tag: str_field(&b, "tag"),
                    rev: str_field(&b, "rev"),
                    branch: str_field(&b, "branch"),
                    path: str_field(&b, "path"),
                    name,
                };
                if [&ext.tag, &ext.rev, &ext.branch]
                    .iter()
                    .filter(|o| o.is_some())
                    .count()
                    > 1
                {
                    bail!(
                        "external {}: tag, rev and branch are mutually exclusive",
                        ext.name
                    );
                }
                manifest.externals.push(ext);
            }
            _ => {}
        }
    }
    Ok(manifest)
}

// ---- profiles ------------------------------------------------------------

pub fn load_profile(path: &Path) -> Result<Profile> {
    let doc = open_validated(path, vocab::PROFILE_IMPORT)?;
    let p = doc
        .block("profile")
        .ok_or_else(|| anyhow!("{}: no `profile` block", path.display()))?;
    Ok(Profile {
        name: label0(&p, "profile")?,
        description: str_field(&p, "description"),
        scope: str_field(&p, "scope").unwrap_or_else(|| "user".to_string()),
        harnesses: str_list(&p, "harnesses"),
        uses: child_blocks(&p, "use")
            .map(|u| {
                Ok(ProfileUse {
                    pkg: label0(&u, "use")?,
                    harnesses: str_list(&u, "harnesses"),
                })
            })
            .collect::<Result<Vec<_>>>()?,
    })
}

// ---- lockfile -------------------------------------------------------------

pub fn load_lock(path: &Path) -> Result<LockFile> {
    if !path.exists() {
        return Ok(LockFile::default());
    }
    let doc = open_validated(path, vocab::LOCK_IMPORT)?;
    let lock = doc
        .block("lock")
        .ok_or_else(|| anyhow!("{}: no `lock` block", path.display()))?;
    Ok(LockFile {
        packages: child_blocks(&lock, "package")
            .map(|b| {
                let name = label0(&b, "lock package")?;
                Ok(LockEntry {
                    repo: req_str(&b, "repo", &name)?,
                    rev: req_str(&b, "rev", &name)?,
                    version: req_str(&b, "version", &name)?,
                    name,
                })
            })
            .collect::<Result<Vec<_>>>()?,
    })
}

// ---- configured repos ------------------------------------------------------

pub fn load_repo_refs(path: &Path) -> Result<RepoRefs> {
    if !path.exists() {
        return Ok(RepoRefs::default());
    }
    let doc = open_validated(path, vocab::REPOS_IMPORT)?;
    let repos = doc
        .block("repos")
        .ok_or_else(|| anyhow!("{}: no `repos` block", path.display()))?;
    Ok(RepoRefs {
        repos: child_blocks(&repos, "repo")
            .map(|b| {
                Ok(RepoRef {
                    name: label0(&b, "repo")?,
                    url: req_str(&b, "url", "repo")?,
                    readonly: bool_field(&b, "readonly").unwrap_or(false),
                })
            })
            .collect::<Result<Vec<_>>>()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn testdata(rel: &str) -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("testdata")
            .join(rel)
    }

    #[test]
    fn sample_package_loads() {
        let m = load_package(&testdata("sample-pkg")).unwrap();
        assert_eq!(m.name, "rust-dev");
        assert_eq!(m.version, "1.2.0");
        assert_eq!(m.skills.len(), 1);
        assert_eq!(m.skills[0].name, "cargo-expert");
        assert_eq!(m.agents.len(), 1);
        assert_eq!(
            m.commands[0].harnesses.as_deref(),
            Some(&["claude".to_string(), "codex".to_string()][..])
        );
        assert_eq!(m.mcps[0].on_unsupported, OnUnsupported::Error);
        assert_eq!(m.mcps[0].env["RUST_LOG"], "warn");
        assert_eq!(m.hooks[0].event, "stop");
        assert_eq!(m.settings.len(), 2);
        let claude = m.settings.iter().find(|s| s.harness == "claude").unwrap();
        assert_eq!(
            claude.values["permissions"]["allow"][0],
            "Bash(cargo build:*)"
        );
        assert_eq!(m.polyfills[0].provides, vec!["subagents"]);
        assert_eq!(m.polyfills[0].component_dirs[0].kind, "agent");
        assert_eq!(m.depends[0].pkg, "base-skills");
    }

    #[test]
    fn missing_required_field_fails() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.wcl"),
            "package \"broken\" {\n  version = \"1.0.0\"\n}\n",
        )
        .unwrap();
        let err = load_package(dir.path()).unwrap_err().to_string();
        assert!(err.contains("description"), "got: {err}");
    }

    #[test]
    fn bad_on_unsupported_fails() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("s")).unwrap();
        std::fs::write(dir.path().join("s/SKILL.md"), "x").unwrap();
        std::fs::write(
            dir.path().join("package.wcl"),
            r#"package "p" {
  version = "1.0.0"
  description = "d"
  skill "s" { path = "./s"  on_unsupported = "explode" }
}
"#,
        )
        .unwrap();
        let err = load_package(dir.path()).unwrap_err().to_string();
        assert!(err.contains("on_unsupported"), "got: {err}");
    }

    #[test]
    fn missing_component_path_fails() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.wcl"),
            r#"package "p" {
  version = "1.0.0"
  description = "d"
  skill "s" { path = "./nope" }
}
"#,
        )
        .unwrap();
        let err = load_package(dir.path()).unwrap_err().to_string();
        assert!(err.contains("does not exist"), "got: {err}");
    }

    #[test]
    fn repo_manifest_loads() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("repo.wcl"),
            r#"repo "wil-core" {
  description = "core packages"
  package "rust-dev" { path = "./packages/rust-dev" }
  external "community" {
    git = "https://example.com/repo.git"
    tag = "v2.1.0"
  }
}
"#,
        )
        .unwrap();
        let m = load_repo_manifest(dir.path()).unwrap();
        assert_eq!(m.name, "wil-core");
        assert_eq!(m.packages[0].path, "./packages/rust-dev");
        assert_eq!(m.externals[0].tag.as_deref(), Some("v2.1.0"));
    }

    #[test]
    fn repo_external_conflicting_pins_fail() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("repo.wcl"),
            r#"repo "r" {
  external "x" {
    git = "https://example.com/x.git"
    tag = "v1"
    branch = "main"
  }
}
"#,
        )
        .unwrap();
        let err = load_repo_manifest(dir.path()).unwrap_err().to_string();
        assert!(err.contains("mutually exclusive"), "got: {err}");
    }

    #[test]
    fn profile_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("rust.wcl");
        std::fs::write(
            &path,
            r#"profile "rust" {
  description = "rust work"
  scope = "project"
  harnesses = ["claude", "pi"]
  use "rust-dev" { }
  use "base-skills" { harnesses = ["claude"] }
}
"#,
        )
        .unwrap();
        let p = load_profile(&path).unwrap();
        assert_eq!(p.name, "rust");
        assert_eq!(p.scope, "project");
        assert_eq!(p.uses.len(), 2);
        assert_eq!(
            p.uses[1].harnesses.as_deref(),
            Some(&["claude".to_string()][..])
        );
    }

    #[test]
    fn schema_rejects_unknown_fields() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("package.wcl"),
            r#"package "p" {
  version = "1.0.0"
  description = "d"
  bogus_field = true
}
"#,
        )
        .unwrap();
        let err = load_package(dir.path());
        assert!(err.is_err(), "unknown field should fail schema validation");
    }
}
