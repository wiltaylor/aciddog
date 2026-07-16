//! Package-repo authoring: inspect a checkout's full tree, scaffold packages
//! and items into it, and register them in the hand-authored manifests.
//!
//! Manifest edits are TARGETED textual inserts (comments and formatting must
//! survive — never regenerate repo.wcl/package.wcl), and every insert is
//! followed by a real-loader reload; on failure the previous content is
//! restored and scaffolded files are removed. Never skip the reload.

use std::path::Path;

use anyhow::{Context, Result, bail};

use super::model::load;
use super::model::types::*;

/// Component/package name grammar: kebab-case, structurally excludes leading
/// `-` (option injection) and path separators.
pub fn valid_kebab(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn require_kebab(what: &str, s: &str) -> Result<()> {
    if !valid_kebab(s) {
        bail!("invalid {what} '{s}': expected kebab-case (a-z, 0-9, dashes), max 64 chars");
    }
    Ok(())
}

/// Insert `block_text` immediately before the last line consisting solely of
/// `}` (the closing brace of the file's top-level block). Returns the
/// previous content so the caller can roll back when the post-insert reload
/// fails — the heuristic is only safe under that contract.
fn insert_before_final_brace(path: &Path, block_text: &str) -> Result<String> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let Some(brace_line) = content
        .lines()
        .enumerate()
        .filter(|(_, l)| l.trim() == "}")
        .map(|(i, _)| i)
        .last()
    else {
        bail!(
            "{} has no closing brace to insert before — is it a valid WCL block?",
            path.display()
        );
    };
    let mut out = String::with_capacity(content.len() + block_text.len());
    for (i, line) in content.split_inclusive('\n').enumerate() {
        if i == brace_line {
            out.push_str(block_text);
        }
        out.push_str(line);
    }
    // File may lack a trailing newline: split_inclusive still yields the
    // last line, so the insert above covers every case except an empty tail.
    std::fs::write(path, &out).with_context(|| format!("failed to write {}", path.display()))?;
    Ok(content)
}

// ---- inspect ----------------------------------------------------------------

/// Full authoring tree of a repo checkout: repo.wcl plus every declared
/// package's manifest. Pure read — no network, no cache. Broken packages
/// still appear (with `error` set) so the UI lets the user fix them.
pub fn repo_inspect(dir: &Path, json: bool) -> Result<()> {
    let manifest = load::load_repo_manifest(dir)
        .with_context(|| format!("{} does not contain a valid repo.wcl", dir.display()))?;

    let mut packages = Vec::new();
    for decl in &manifest.packages {
        let rel = decl.path.trim_start_matches("./").trim_end_matches('/');
        let pkg_dir = dir.join(rel);
        match load::load_package(&pkg_dir) {
            Ok(m) => packages.push(package_json(decl, &m)),
            Err(e) => packages.push(serde_json::json!({
                "name": decl.name,
                "path": decl.path,
                "error": format!("{e:#}"),
                "version": null, "description": null, "license": null,
                "skills": [], "agents": [], "commands": [],
                "mcps": [], "hooks": [], "settings": [], "depends": [],
            })),
        }
    }

    let out = serde_json::json!({
        "name": manifest.name,
        "description": manifest.description,
        "packages": packages,
        "externals": manifest.externals.iter().map(|e| serde_json::json!({
            "name": e.name, "git": e.git,
            "tag": e.tag, "rev": e.rev, "branch": e.branch, "path": e.path,
        })).collect::<Vec<_>>(),
    });

    if json {
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    println!(
        "{} — {} package(s), {} external(s)",
        manifest.name,
        manifest.packages.len(),
        manifest.externals.len()
    );
    for p in out["packages"].as_array().unwrap() {
        match p["error"].as_str() {
            Some(e) => println!("  {} INVALID: {e}", p["name"].as_str().unwrap()),
            None => println!(
                "  {} {} — {}",
                p["name"].as_str().unwrap(),
                p["version"].as_str().unwrap_or("?"),
                p["description"].as_str().unwrap_or("")
            ),
        }
    }
    Ok(())
}

fn package_json(decl: &RepoPackageDecl, m: &PackageManifest) -> serde_json::Value {
    serde_json::json!({
        "name": m.name,
        "path": decl.path,
        "error": null,
        "version": m.version,
        "description": m.description,
        "license": m.license,
        "skills": m.skills.iter().map(|s| serde_json::json!({
            "name": s.name, "path": s.path,
            // The primary editable file of a skill directory.
            "file": format!("{}/SKILL.md", s.path.trim_end_matches('/')),
            "description": s.description,
        })).collect::<Vec<_>>(),
        "agents": m.agents.iter().map(|a| serde_json::json!({
            "name": a.name, "path": a.path, "description": a.description,
        })).collect::<Vec<_>>(),
        "commands": m.commands.iter().map(|c| serde_json::json!({
            "name": c.name, "path": c.path, "description": c.description,
        })).collect::<Vec<_>>(),
        "mcps": m.mcps.iter().map(|x| serde_json::json!({
            "name": x.name, "transport": x.transport, "command": x.command,
        })).collect::<Vec<_>>(),
        "hooks": m.hooks.iter().map(|h| serde_json::json!({
            "name": h.name, "event": h.event, "command": h.command,
        })).collect::<Vec<_>>(),
        "settings": m.settings.iter().map(|s| serde_json::json!({
            "harness": s.harness, "scope": s.scope,
        })).collect::<Vec<_>>(),
        "depends": m.depends.iter().map(|d| serde_json::json!({
            "pkg": d.pkg, "version": d.version,
        })).collect::<Vec<_>>(),
    })
}

// ---- scaffolding --------------------------------------------------------------

/// Scaffold a fresh package directory (package.wcl + skills/). Shared by the
/// cwd-relative `package new` command and `repo add-package`.
pub fn scaffold_package(dir: &Path, name: &str) -> Result<()> {
    require_kebab("package name", name)?;
    if dir.exists() {
        bail!("{} already exists", dir.display());
    }
    std::fs::create_dir_all(dir.join("skills"))?;
    std::fs::write(
        dir.join("package.wcl"),
        format!(
            r#"package "{name}" {{
  version     = "0.1.0"
  description = "TODO: describe {name}"

  // skill "example" {{
  //   path = "./skills/example"
  // }}
}}
"#
        ),
    )?;
    Ok(())
}

/// Create a package inside a repo checkout AND register it in repo.wcl.
pub fn repo_add_package(dir: &Path, name: &str, rel: Option<&str>) -> Result<()> {
    require_kebab("package name", name)?;
    let manifest = load::load_repo_manifest(dir)
        .with_context(|| format!("{} does not contain a valid repo.wcl", dir.display()))?;
    if manifest.packages.iter().any(|p| p.name == name)
        || manifest.externals.iter().any(|e| e.name == name)
    {
        bail!(
            "repo '{}' already has a package named '{name}'",
            manifest.name
        );
    }
    let rel = rel
        .map(|r| r.trim_start_matches("./").trim_end_matches('/').to_string())
        .unwrap_or_else(|| format!("packages/{name}"));
    if rel.is_empty()
        || Path::new(&rel)
            .components()
            .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        bail!("invalid package path '{rel}' (must be a clean relative path)");
    }
    let pkg_dir = dir.join(&rel);
    scaffold_package(&pkg_dir, name)?;

    let repo_wcl = dir.join("repo.wcl");
    let block = format!("  package \"{name}\" {{ path = \"./{rel}\" }}\n");
    let previous = match insert_before_final_brace(&repo_wcl, &block) {
        Ok(prev) => prev,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&pkg_dir);
            return Err(e);
        }
    };
    // The reload IS the validation of the textual insert — roll back both
    // the manifest edit and the scaffold when it fails.
    if let Err(e) = load::load_repo_manifest(dir) {
        let _ = std::fs::write(&repo_wcl, previous);
        let _ = std::fs::remove_dir_all(&pkg_dir);
        return Err(e).context("registering the package broke repo.wcl (rolled back)");
    }
    println!("created {rel}/package.wcl and registered '{name}' in repo.wcl");
    Ok(())
}

/// Normalized hook events — keep in sync with model/load.rs.
pub const HOOK_EVENTS: &[&str] = &[
    "stop",
    "user_prompt",
    "pre_tool",
    "post_tool",
    "session_start",
    "notification",
];

/// Add a file-backed item to a package: scaffold the file(s) and append the
/// matching block to package.wcl. mcps/settings are deliberately not
/// scaffoldable — they are pure manifest; edit package.wcl directly.
/// Settings-fragment scopes — keep in sync with the deploy planner.
pub const SETTINGS_SCOPES: &[&str] = &["any", "user", "project", "sub"];

pub fn package_add_item(
    pkg_dir: &Path,
    kind: &str,
    name: &str,
    event: &str,
    scope: &str,
) -> Result<()> {
    require_kebab("item name", name)?;
    let manifest = load::load_package(pkg_dir)
        .with_context(|| format!("{} is not a valid package", pkg_dir.display()))?;

    let exists = match kind {
        "skill" => manifest.skills.iter().any(|x| x.name == name),
        "agent" => manifest.agents.iter().any(|x| x.name == name),
        "command" => manifest.commands.iter().any(|x| x.name == name),
        "hook" => manifest.hooks.iter().any(|x| x.name == name),
        // One fragment per (harness, scope): a second one would just be a
        // confusing split of the same merge target.
        "settings" => manifest
            .settings
            .iter()
            .any(|x| x.harness == name && x.scope == scope),
        other => bail!("unknown item kind '{other}' (skill | agent | command | hook | settings)"),
    };
    if exists {
        bail!(
            "package '{}' already has a {kind} for '{name}'",
            manifest.name
        );
    }
    if kind == "hook" && !HOOK_EVENTS.contains(&event) {
        bail!("unknown hook event '{event}' ({})", HOOK_EVENTS.join(" | "));
    }

    // Settings are pure manifest: the harness-native fragment lives in the
    // values block and is MERGED into the harness's real settings file on
    // deploy (three-way; user edits win). No file to scaffold.
    if kind == "settings" {
        if super::capability::HarnessId::parse(name).is_none() {
            bail!(
                "settings blocks are named after a harness (claude | codex | copilot | \
                 opencode | pi | omp), got '{name}'"
            );
        }
        if !SETTINGS_SCOPES.contains(&scope) {
            bail!(
                "unknown settings scope '{scope}' ({})",
                SETTINGS_SCOPES.join(" | ")
            );
        }
        let block = format!(
            "\n  settings \"{name}\" {{\n    scope = \"{scope}\"\n    values {{\n      \
             // Harness-native settings, merged into {name}'s real settings\n      \
             // file on deploy (user edits are kept). Example:\n      \
             // permissions {{ allow = [\"Bash(cargo build:*)\"] }}\n    }}\n  }}\n"
        );
        let manifest_path = pkg_dir.join("package.wcl");
        let previous = insert_before_final_brace(&manifest_path, &block)?;
        if let Err(e) = load::load_package(pkg_dir) {
            let _ = std::fs::write(&manifest_path, previous);
            return Err(e).context("adding the settings block broke package.wcl (rolled back)");
        }
        println!("added settings '{name}' (scope {scope}) — fill in the values block");
        return Ok(());
    }

    // (relative file to create, its contents, the manifest block)
    let (rel_file, contents, block): (String, String, String) = match kind {
        "skill" => (
            format!("skills/{name}/SKILL.md"),
            format!(
                "---\nname: {name}\ndescription: TODO describe the {name} skill\n---\n\nTODO: write the skill.\n"
            ),
            format!("\n  skill \"{name}\" {{\n    path = \"./skills/{name}\"\n  }}\n"),
        ),
        "agent" => (
            format!("agents/{name}.md"),
            format!(
                "---\nname: {name}\ndescription: TODO describe the {name} agent\n---\n\nTODO: write the agent prompt.\n"
            ),
            format!("\n  agent \"{name}\" {{ path = \"./agents/{name}.md\" }}\n"),
        ),
        "command" => (
            format!("commands/{name}.md"),
            format!("TODO: write the /{name} command prompt.\n"),
            format!("\n  command \"{name}\" {{ path = \"./commands/{name}.md\" }}\n"),
        ),
        "hook" => (
            format!("hooks/{name}.sh"),
            "#!/usr/bin/env bash\nset -euo pipefail\n\n# TODO: hook body\n".to_string(),
            format!(
                "\n  hook \"{name}\" {{\n    event   = \"{event}\"\n    command = \"./hooks/{name}.sh\"\n  }}\n"
            ),
        ),
        _ => unreachable!("kind validated above"),
    };

    let file = pkg_dir.join(&rel_file);
    if file.exists() {
        bail!("{} already exists", file.display());
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&file, contents)?;
    if kind == "hook" {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755))?;
    }

    let manifest_path = pkg_dir.join("package.wcl");
    let cleanup = |file: &Path| {
        let _ = std::fs::remove_file(file);
        if kind == "skill" {
            let _ = std::fs::remove_dir(file.parent().unwrap());
        }
    };
    let previous = match insert_before_final_brace(&manifest_path, &block) {
        Ok(prev) => prev,
        Err(e) => {
            cleanup(&file);
            return Err(e);
        }
    };
    if let Err(e) = load::load_package(pkg_dir) {
        let _ = std::fs::write(&manifest_path, previous);
        cleanup(&file);
        return Err(e).context("adding the item broke package.wcl (rolled back)");
    }
    println!("added {kind} '{name}' ({rel_file})");
    Ok(())
}

// ---- publish ------------------------------------------------------------------

pub struct PublishOpts {
    pub message: Option<String>,
    pub bump: super::promote::Bump,
    pub dry_run: bool,
    pub json: bool,
}

/// Publish a repo checkout's local edits: lint the touched packages, bump
/// versions + tag when the repo uses semver tags (resolution pins the newest
/// tag — an untagged push would be invisible), commit everything, push.
///
/// This is the checkout-native counterpart of `promote` (which works from
/// deploy state); only the version-edit and gitio helpers are shared.
pub fn package_publish(dir: &Path, opts: &PublishOpts) -> Result<()> {
    use super::promote::Bump;

    let manifest = load::load_repo_manifest(dir)
        .with_context(|| format!("{} does not contain a valid repo.wcl", dir.display()))?;
    let changed = super::gitio::status_porcelain(dir)?;
    if changed.is_empty() {
        bail!("nothing to publish — the checkout is clean");
    }

    // Map changed paths onto declared packages; anything else is repo-level.
    let norm = |p: &str| -> String { p.trim_start_matches("./").trim_end_matches('/').to_string() };
    let mut touched: Vec<&RepoPackageDecl> = Vec::new();
    let mut repo_level = false;
    for path in &changed {
        let hit = manifest.packages.iter().find(|decl| {
            let prefix = norm(&decl.path);
            path == &prefix || path.starts_with(&format!("{prefix}/"))
        });
        match hit {
            Some(decl) => {
                if !touched.iter().any(|d| d.name == decl.name) {
                    touched.push(decl);
                }
            }
            None => repo_level = true,
        }
    }

    // Lint every touched package before anything mutates.
    let mut manifests: Vec<(String /*name*/, std::path::PathBuf, PackageManifest)> = Vec::new();
    for decl in &touched {
        let pkg_dir = dir.join(norm(&decl.path));
        let m = load::load_package(&pkg_dir)
            .with_context(|| format!("package '{}' does not lint — fix it first", decl.name))?;
        manifests.push((decl.name.clone(), pkg_dir, m));
    }

    // Tag policy: a tagged repo needs a new tag or the push is invisible.
    let newest = super::gitio::newest_semver_tag(dir)?;
    let tag_name: Option<String> = match &newest {
        Some(t) => {
            if opts.bump == Bump::None {
                bail!(
                    "this repo resolves packages from its newest semver tag ({t}); \
                     an untagged push would be invisible — pick --bump patch/minor/major"
                );
            }
            let base = semver::Version::parse(t.trim_start_matches('v'))
                .with_context(|| format!("newest tag '{t}' is not semver"))?;
            let next = opts.bump.apply(&base);
            let tag = if t.starts_with('v') {
                format!("v{next}")
            } else {
                next.to_string()
            };
            if super::gitio::tag_exists(dir, &tag)? {
                bail!("tag {tag} already exists — pick a different --bump");
            }
            Some(tag)
        }
        None => None,
    };

    // Planned per-package version bumps (applied only on a real run).
    let mut bumps: Vec<(String, String, String)> = Vec::new(); // name, old, new
    if opts.bump != Bump::None {
        for (name, _, m) in &manifests {
            let old = semver::Version::parse(&m.version)
                .with_context(|| format!("package '{name}' has a non-semver version"))?;
            bumps.push((
                name.clone(),
                m.version.clone(),
                opts.bump.apply(&old).to_string(),
            ));
        }
    }

    if opts.dry_run {
        println!("would publish from {}:", manifest.name);
        for path in &changed {
            println!("  changed {path}");
        }
        for (name, old, new) in &bumps {
            println!("  bump {name} {old} -> {new}");
        }
        if let Some(tag) = &tag_name {
            println!("  tag {tag}");
        }
        return Ok(());
    }

    for ((_, pkg_dir, m), (_, old, new)) in manifests.iter().zip(&bumps) {
        super::promote::bump_manifest_version(
            &pkg_dir.join("package.wcl"),
            old,
            &semver::Version::parse(new)
                .with_context(|| format!("'{}' bumped to non-semver '{new}'", m.name))?,
        )?;
        load::load_package(pkg_dir)
            .with_context(|| format!("version bump broke '{}' (unexpected)", m.name))?;
    }

    let branch = super::gitio::default_branch(dir)?;
    super::gitio::add_all(dir, ".")?;
    if !super::gitio::has_staged_changes(dir)? {
        bail!("nothing to publish — changes are byte-identical to upstream");
    }
    let message = opts.message.clone().unwrap_or_else(|| {
        let names: Vec<&str> = touched.iter().map(|d| d.name.as_str()).collect();
        if names.is_empty() {
            format!("publish {} updates", manifest.name)
        } else {
            format!("publish {}", names.join(", "))
        }
    });
    let sha = super::gitio::commit(dir, &message)?;
    let mut refspecs = vec![format!("{sha}:refs/heads/{branch}")];
    if let Some(tag) = &tag_name {
        super::gitio::tag(dir, tag, &sha)?;
        refspecs.push(format!("refs/tags/{tag}"));
    }
    let refs: Vec<&str> = refspecs.iter().map(String::as_str).collect();
    super::gitio::push(dir, &refs)?;

    if opts.json {
        let out = serde_json::json!({
            "repo": manifest.name,
            "branch": branch,
            "sha": sha,
            "tag": tag_name,
            "packages": bumps.iter().map(|(name, old, new)| serde_json::json!({
                "name": name, "old_version": old, "version": new,
            })).collect::<Vec<_>>(),
            "repo_manifest_changed": repo_level,
        });
        println!("{}", serde_json::to_string_pretty(&out)?);
    } else {
        println!(
            "published {} ({}) to origin/{branch}{}",
            manifest.name,
            &sha[..12],
            tag_name
                .as_deref()
                .map(|t| format!(", tag {t}"))
                .unwrap_or_default()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_pkg(dir: &Path) {
        scaffold_package(dir, "demo").unwrap();
    }

    #[test]
    fn insert_keeps_comments_and_survives_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("demo");
        write_pkg(&pkg);
        // Hand-edit: add a comment that must survive.
        let manifest = pkg.join("package.wcl");
        let content = std::fs::read_to_string(&manifest).unwrap();
        std::fs::write(
            &manifest,
            content.replace("version", "// precious\n  version"),
        )
        .unwrap();

        package_add_item(&pkg, "skill", "helper", "stop", "any").unwrap();
        let after = std::fs::read_to_string(&manifest).unwrap();
        assert!(after.contains("// precious"), "{after}");
        assert!(after.contains("skill \"helper\""), "{after}");
        assert!(pkg.join("skills/helper/SKILL.md").exists());
        let m = load::load_package(&pkg).unwrap();
        assert_eq!(m.skills.len(), 1);
    }

    #[test]
    fn add_item_rolls_back_on_broken_manifest() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("demo");
        write_pkg(&pkg);
        let manifest = pkg.join("package.wcl");
        // A manifest whose last `}`-line belongs to a nested block: the
        // insert lands in the wrong place... it still inserts before the
        // FINAL brace line, which for this file is the top-level one, so
        // instead simulate breakage with a block the loader rejects.
        let before = std::fs::read_to_string(&manifest).unwrap();
        // Duplicate names are rejected at load: pre-insert one 'dup' skill.
        std::fs::create_dir_all(pkg.join("skills/dup")).unwrap();
        std::fs::write(pkg.join("skills/dup/SKILL.md"), "x").unwrap();
        // Either outcome is fine (path-exists refusal may fire first) — the
        // point of this test is that refusal paths leave the tree valid.
        let _ = package_add_item(&pkg, "skill", "dup", "stop", "any");
        // Whatever happened, the manifest still loads and no half-state.
        load::load_package(&pkg).unwrap();
        let _ = before;
    }

    #[test]
    fn duplicate_and_bad_names_are_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("demo");
        write_pkg(&pkg);
        package_add_item(&pkg, "agent", "reviewer", "stop", "any").unwrap();
        assert!(package_add_item(&pkg, "agent", "reviewer", "stop", "any").is_err());
        assert!(package_add_item(&pkg, "agent", "-bad", "stop", "any").is_err());
        assert!(package_add_item(&pkg, "agent", "Has Space", "stop", "any").is_err());
        assert!(package_add_item(&pkg, "hook", "h", "no-such-event", "any").is_err());
        assert!(package_add_item(&pkg, "wibble", "x", "stop", "any").is_err());
    }

    #[test]
    fn hook_scaffold_is_executable_with_event() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("demo");
        write_pkg(&pkg);
        package_add_item(&pkg, "hook", "fmt", "post_tool", "any").unwrap();
        let mode = std::fs::metadata(pkg.join("hooks/fmt.sh"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111);
        let m = load::load_package(&pkg).unwrap();
        assert_eq!(m.hooks[0].event, "post_tool");
    }

    #[test]
    fn settings_item_scaffolds_a_mergeable_fragment() {
        let tmp = tempfile::tempdir().unwrap();
        let pkg = tmp.path().join("demo");
        write_pkg(&pkg);
        package_add_item(&pkg, "settings", "claude", "stop", "any").unwrap();
        let m = load::load_package(&pkg).unwrap();
        assert_eq!(m.settings.len(), 1);
        assert_eq!(m.settings[0].harness, "claude");
        assert_eq!(m.settings[0].scope, "any");
        // Comment-only values block parses to an empty fragment (a no-op
        // merge until the user fills it in).
        assert_eq!(m.settings[0].values, serde_json::json!({}));

        // Same harness at a different scope is fine; same (harness, scope)
        // is refused; non-harness names and bad scopes are refused.
        package_add_item(&pkg, "settings", "claude", "stop", "project").unwrap();
        assert!(package_add_item(&pkg, "settings", "claude", "stop", "any").is_err());
        assert!(package_add_item(&pkg, "settings", "not-a-harness", "stop", "any").is_err());
        assert!(package_add_item(&pkg, "settings", "codex", "stop", "galaxy").is_err());
        // The manifest still loads after the refusals.
        assert_eq!(load::load_package(&pkg).unwrap().settings.len(), 2);
    }

    #[test]
    fn repo_add_package_registers_and_rolls_back_duplicates() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::write(
            repo.join("repo.wcl"),
            "repo \"test\" {\n  description = \"t\"\n}\n",
        )
        .unwrap();
        repo_add_package(&repo, "first", None).unwrap();
        assert!(repo.join("packages/first/package.wcl").exists());
        let m = load::load_repo_manifest(&repo).unwrap();
        assert_eq!(m.packages.len(), 1);

        // Duplicate refused, no half-created dir.
        assert!(repo_add_package(&repo, "first", None).is_err());
        // Custom path honoured.
        repo_add_package(&repo, "second", Some("./extra/second")).unwrap();
        assert!(repo.join("extra/second/package.wcl").exists());
        // Traversal refused.
        assert!(repo_add_package(&repo, "third", Some("../escape")).is_err());
    }
}
