//! Package command implementations (the `aicore repo/install/deploy/...`
//! surface).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::capability::{Capability, HarnessId, Support, sub_capable, support};
use super::deploy::actions::{Action, Scope};
use super::deploy::apply::{apply, undeploy as undeploy_state};
use super::deploy::planner::{PlanRequest, plan};
use super::deploy::state::DeployState;
use super::harness::{AvailablePolyfill, Targets, detect_all};
use super::model::load;
use super::model::types::*;
use super::{gitio, resolve, store, wclout};
use crate::dirs::Dirs;

/// A per-subscription deploy target: the pair *is* one harness plus one
/// subman account name (the provider is implied by the harness).
pub struct SubTarget {
    pub harness: HarnessId,
    pub account: String,
}

/// Scope-dependent paths for one invocation.
///
/// Sub-scope overlay layout contract (mirrored in aciddog-subman's
/// isolate.rs — keep in sync): the overlay dir `data/subs/<harness>/<account>`
/// is a fake $HOME. materialize unions `<overlay>/<config_rel>/**` (e.g.
/// `.claude/`, `.codex/`) over the real config dir and, for claude, merges
/// `<overlay>/.claude.json` into the session's state-file copy.
pub struct Ctx<'a> {
    pub dirs: &'a Dirs,
    pub scope: Scope,
    pub project_root: PathBuf,
    /// Some iff scope == Scope::Sub.
    pub sub: Option<SubTarget>,
    /// Cached overlay root for the sub target (acts as `home` in Targets).
    overlay_root: Option<PathBuf>,
    /// Project scope only: hide deployed paths from `git status` via the
    /// repo's info/exclude when the root is inside a git work tree.
    pub git_exclude: bool,
}

impl<'a> Ctx<'a> {
    pub fn new(dirs: &'a Dirs, scope: Scope) -> Result<Self> {
        if scope == Scope::Sub {
            bail!("sub scope requires a harness+account pair (use Ctx::new_sub)");
        }
        let project_root = std::env::current_dir().context("cannot determine cwd")?;
        Ok(Ctx {
            dirs,
            scope,
            project_root,
            sub: None,
            overlay_root: None,
            git_exclude: true,
        })
    }

    pub fn with_git_exclude(mut self, on: bool) -> Self {
        self.git_exclude = on;
        self
    }

    pub fn new_sub(dirs: &'a Dirs, harness: HarnessId, account: &str) -> Result<Self> {
        if !sub_capable(harness) {
            bail!(
                "harness '{}' cannot host per-subscription packages (no isolated \
                 config dir); only claude and codex can",
                harness.name()
            );
        }
        validate_account(account)?;
        let project_root = std::env::current_dir().context("cannot determine cwd")?;
        let overlay_root = dirs.sub_overlay_dir(harness.name(), account);
        Ok(Ctx {
            dirs,
            scope: Scope::Sub,
            project_root,
            sub: Some(SubTarget {
                harness,
                account: account.to_string(),
            }),
            overlay_root: Some(overlay_root),
            git_exclude: true,
        })
    }

    // Construction invariant: `new_sub` is the only way to get Scope::Sub and
    // it always sets `sub`. Deliberately a panic, not a Result — the callers
    // return PathBuf, and a silent fallback path would mask the broken Ctx.
    fn sub_names(&self) -> (&str, &str) {
        let sub = self.sub.as_ref().expect("sub scope without SubTarget");
        (sub.harness.name(), sub.account.as_str())
    }

    pub(crate) fn lock_path(&self) -> PathBuf {
        match self.scope {
            Scope::User => resolve::lock_path(self.dirs, None),
            Scope::Project => resolve::lock_path(self.dirs, Some(&self.project_root)),
            Scope::Sub => {
                let (h, a) = self.sub_names();
                self.dirs.sub_lockfile(h, a)
            }
        }
    }

    pub(crate) fn state_path(&self) -> PathBuf {
        match self.scope {
            Scope::User => self.dirs.user_deploy_state(),
            Scope::Project => self.project_root.join(".aciddog-pkg/state.json"),
            Scope::Sub => {
                let (h, a) = self.sub_names();
                self.dirs.sub_deploy_state(h, a)
            }
        }
    }

    pub(crate) fn targets(&self) -> Targets<'_> {
        Targets {
            home: self.overlay_root.as_deref().unwrap_or(&self.dirs.home),
            scope: self.scope,
            project_root: &self.project_root,
        }
    }

    pub(crate) fn harness_ids(&self, requested: &[String]) -> Result<Vec<HarnessId>> {
        if let Some(sub) = &self.sub {
            // The pair *is* the harness; detection of the real home is
            // irrelevant to an overlay. An explicit --harness must match.
            for h in requested {
                if HarnessId::parse(h) != Some(sub.harness) {
                    bail!(
                        "sub scope targets only '{}' (got --harness {h})",
                        sub.harness.name()
                    );
                }
            }
            return Ok(vec![sub.harness]);
        }
        if requested.is_empty() {
            let detected = detect_all(&self.dirs.home);
            if detected.is_empty() {
                bail!("no harnesses detected — pass --harness explicitly");
            }
            return Ok(detected);
        }
        requested
            .iter()
            .map(|h| HarnessId::parse(h).ok_or_else(|| anyhow::anyhow!("unknown harness '{h}'")))
            .collect()
    }
}

/// Account names become path segments under the overlay/lock/state trees, so
/// the grammar structurally rules out traversal and option injection: no
/// separators, no leading '-' or '.'.
pub fn validate_account(account: &str) -> Result<()> {
    let ok = account.len() <= 64
        && account
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
        && account
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if !ok {
        bail!("invalid account name '{account}' (alphanumeric start, then [A-Za-z0-9._-], max 64)");
    }
    Ok(())
}

// ---- repos -----------------------------------------------------------------

pub fn repo_add(dirs: &Dirs, url: &str, name: Option<&str>, readonly: bool) -> Result<()> {
    let cache = store::ensure_cloned(dirs, url)?;
    let fetched = gitio::fetch(&cache);
    // An empty repository clones fine but has nothing to read — say so
    // instead of blaming a missing repo.wcl.
    if gitio::rev_parse(&cache, "HEAD").is_err() && gitio::rev_parse(&cache, "origin/HEAD").is_err()
    {
        bail!(
            "{url} is an empty repository — push an initial commit containing a repo.wcl, \
             then retry{}",
            match &fetched {
                Ok(()) => String::new(),
                Err(e) => format!(" (refreshing it also failed: {e:#})"),
            }
        );
    }
    let manifest = load::load_repo_manifest(&cache).with_context(|| match &fetched {
        Ok(()) => format!("{url} does not contain a valid repo.wcl"),
        // A swallowed fetch failure (bad/missing credentials) leaves a stale
        // worktree; the real cause must reach the user.
        Err(e) => format!("{url} does not contain a valid repo.wcl (refreshing it failed: {e:#})"),
    })?;
    let name = name.unwrap_or(&manifest.name).to_string();

    let path = resolve::repos_file(dirs);
    let mut refs = load::load_repo_refs(&path)?;
    if let Some(existing) = refs.repos.iter_mut().find(|r| r.name == name) {
        // A read-only entry (the built-in repo) may only be re-asserted
        // verbatim (the container does that on every boot) — never repointed
        // or downgraded to writable.
        if existing.readonly && (existing.url != url || !readonly) {
            bail!(
                "repo '{name}' is read-only (built into this installation) and cannot be \
                 repointed or made writable"
            );
        }
        existing.url = url.to_string();
        existing.readonly = readonly;
    } else {
        refs.repos.push(RepoRef {
            name: name.clone(),
            url: url.to_string(),
            readonly,
        });
    }
    std::fs::create_dir_all(path.parent().unwrap())?;
    std::fs::write(&path, wclout::emit_repo_refs(&refs))?;
    println!(
        "added repo '{name}' ({} packages, {} externals)",
        manifest.packages.len(),
        manifest.externals.len()
    );
    Ok(())
}

pub fn repo_remove(dirs: &Dirs, name: &str) -> Result<()> {
    let path = resolve::repos_file(dirs);
    let mut refs = load::load_repo_refs(&path)?;
    if refs.repos.iter().any(|r| r.name == name && r.readonly) {
        bail!("repo '{name}' is read-only (built into this installation) and cannot be removed");
    }
    let before = refs.repos.len();
    refs.repos.retain(|r| r.name != name);
    if refs.repos.len() == before {
        bail!("no repo named '{name}'");
    }
    std::fs::write(&path, wclout::emit_repo_refs(&refs))?;
    println!("removed repo '{name}'");
    Ok(())
}

pub fn repo_list(dirs: &Dirs, json: bool) -> Result<()> {
    let refs = load::load_repo_refs(&resolve::repos_file(dirs))?;
    if json {
        let repos: Vec<_> = refs
            .repos
            .iter()
            .map(|r| serde_json::json!({ "name": r.name, "url": r.url, "readonly": r.readonly }))
            .collect();
        print_json(&serde_json::json!({ "repos": repos }))?;
        return Ok(());
    }
    if refs.repos.is_empty() {
        println!("no repos configured (aciddog-pkg repo add <git-url>)");
        return Ok(());
    }
    for r in refs.repos {
        println!("{:<20} {}", r.name, r.url);
    }
    Ok(())
}

fn print_json(value: &serde_json::Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

pub fn repo_refresh(dirs: &Dirs) -> Result<()> {
    let repos = resolve::load_known_repos(dirs, true)?;
    for r in &repos {
        println!(
            "{:<20} {} packages, {} externals",
            r.name,
            r.manifest.packages.len(),
            r.manifest.externals.len()
        );
    }
    Ok(())
}

// ---- search / info / list ---------------------------------------------------

pub fn search(dirs: &Dirs, term: &str, json: bool) -> Result<()> {
    let repos = resolve::load_known_repos(dirs, false)?;
    let term = term.to_lowercase();
    let mut results = Vec::new();
    for repo in &repos {
        for p in &repo.manifest.packages {
            if p.name.to_lowercase().contains(&term) {
                results.push(serde_json::json!({
                    "repo": repo.name, "name": p.name, "external": false,
                }));
            }
        }
        for e in &repo.manifest.externals {
            if e.name.to_lowercase().contains(&term) {
                results.push(serde_json::json!({
                    "repo": repo.name, "name": e.name, "external": true, "git": e.git,
                }));
            }
        }
    }
    if json {
        return print_json(&serde_json::json!({ "results": results }));
    }
    if results.is_empty() {
        println!("no packages matching '{term}'");
        return Ok(());
    }
    for r in &results {
        let (repo, name) = (r["repo"].as_str().unwrap(), r["name"].as_str().unwrap());
        match r.get("git").and_then(|g| g.as_str()) {
            Some(git) => println!("{repo}/{name} (external: {git})"),
            None => println!("{repo}/{name}"),
        }
    }
    Ok(())
}

pub fn info(dirs: &Dirs, name: &str, json: bool) -> Result<()> {
    let repos = resolve::load_known_repos(dirs, false)?;
    let resolved = resolve::resolve(dirs, &repos, name, None)?;
    let m = &resolved.manifest;
    if json {
        let names = |v: Vec<&str>| v.into_iter().map(String::from).collect::<Vec<_>>();
        return print_json(&serde_json::json!({
            "name": m.name,
            "version": m.version,
            "description": m.description,
            "repo": resolved.repo,
            "rev": resolved.rev,
            "skills": names(m.skills.iter().map(|s| s.name.as_str()).collect()),
            "agents": names(m.agents.iter().map(|s| s.name.as_str()).collect()),
            "commands": names(m.commands.iter().map(|s| s.name.as_str()).collect()),
            "mcps": names(m.mcps.iter().map(|s| s.name.as_str()).collect()),
            "hooks": names(m.hooks.iter().map(|s| s.name.as_str()).collect()),
            "settings": names(m.settings.iter().map(|s| s.harness.as_str()).collect()),
            "polyfills": names(m.polyfills.iter().map(|s| s.name.as_str()).collect()),
            "depends": m.depends.iter().map(|d| serde_json::json!({
                "pkg": d.pkg, "version": d.version,
            })).collect::<Vec<_>>(),
        }));
    }
    println!("{} {} — {}", m.name, m.version, m.description);
    println!("repo: {}  rev: {}", resolved.repo, &resolved.rev[..12]);
    let line = |kind: &str, names: Vec<&str>| {
        if !names.is_empty() {
            println!("  {kind}: {}", names.join(", "));
        }
    };
    line("skills", m.skills.iter().map(|s| s.name.as_str()).collect());
    line("agents", m.agents.iter().map(|s| s.name.as_str()).collect());
    line(
        "commands",
        m.commands.iter().map(|s| s.name.as_str()).collect(),
    );
    line("mcp", m.mcps.iter().map(|s| s.name.as_str()).collect());
    line("hooks", m.hooks.iter().map(|s| s.name.as_str()).collect());
    line(
        "settings",
        m.settings.iter().map(|s| s.harness.as_str()).collect(),
    );
    line(
        "polyfills",
        m.polyfills.iter().map(|s| s.name.as_str()).collect(),
    );
    Ok(())
}

pub fn list(ctx: &Ctx, available: bool, json: bool) -> Result<()> {
    if available {
        let repos = resolve::load_known_repos(ctx.dirs, false)?;
        if json {
            let packages: Vec<_> = repos
                .iter()
                .flat_map(|repo| {
                    let by_repo = |name: &str, external: bool| {
                        serde_json::json!({ "repo": repo.name, "name": name, "external": external })
                    };
                    repo.manifest
                        .packages
                        .iter()
                        .map(move |p| by_repo(&p.name, false))
                        .chain(
                            repo.manifest
                                .externals
                                .iter()
                                .map(move |e| by_repo(&e.name, true)),
                        )
                })
                .collect();
            return print_json(&serde_json::json!({ "packages": packages }));
        }
        for repo in &repos {
            for p in &repo.manifest.packages {
                println!("{}/{}", repo.name, p.name);
            }
            for e in &repo.manifest.externals {
                println!("{}/{}", repo.name, e.name);
            }
        }
        return Ok(());
    }
    let lock = resolve::read_lock(&ctx.lock_path())?;
    let state = DeployState::load(&ctx.state_path())?;
    if json {
        let packages: Vec<_> = lock
            .packages
            .iter()
            .map(|p| {
                let deployed: Vec<String> = state
                    .deployments
                    .get(&p.name)
                    .map(|d| d.targets.keys().cloned().collect())
                    .unwrap_or_default();
                serde_json::json!({
                    "name": p.name, "repo": p.repo, "version": p.version,
                    "rev": p.rev, "deployed": deployed,
                })
            })
            .collect();
        let mut out = serde_json::json!({
            "scope": format!("{:?}", ctx.scope).to_lowercase(),
            "packages": packages,
        });
        if let Some(sub) = &ctx.sub {
            out["harness"] = serde_json::json!(sub.harness.name());
            out["account"] = serde_json::json!(sub.account);
        }
        return print_json(&out);
    }
    if lock.packages.is_empty() {
        println!("no packages installed at {:?} scope", ctx.scope);
        return Ok(());
    }
    for p in &lock.packages {
        let targets = state
            .deployments
            .get(&p.name)
            .map(|d| d.targets.keys().cloned().collect::<Vec<_>>().join(","))
            .unwrap_or_else(|| "not deployed".to_string());
        println!(
            "{:<24} {:<10} {:<14} {}",
            p.name,
            p.version,
            &p.rev[..12],
            targets
        );
    }
    Ok(())
}

// ---- install / remove -------------------------------------------------------

pub fn install(
    ctx: &Ctx,
    spec: &str,
    harnesses: &[String],
    no_deploy: bool,
    via: &str,
) -> Result<()> {
    let (name, want) = match spec.split_once('@') {
        Some((n, w)) => (n, Some(w)),
        None => (spec, None),
    };
    let repos = resolve::load_known_repos(ctx.dirs, true)?;
    let resolved = resolve::resolve(ctx.dirs, &repos, name, want)?;

    // Shallow dependency resolution: install deps first (no version SAT —
    // conflicting requirements error out).
    let lock_path = ctx.lock_path();
    let mut lock = resolve::read_lock(&lock_path)?;
    for dep in &resolved.manifest.depends {
        if lock.packages.iter().any(|p| p.name == dep.pkg) {
            check_dep_version(&lock, dep)?;
            continue;
        }
        println!("installing dependency {}", dep.pkg);
        install(ctx, &dep.pkg, harnesses, no_deploy, via)?;
        lock = resolve::read_lock(&lock_path)?;
    }

    resolve::upsert_lock(
        &mut lock,
        LockEntry {
            name: resolved.name.clone(),
            repo: resolved.repo.clone(),
            rev: resolved.rev.clone(),
            version: resolved.manifest.version.clone(),
        },
    );
    resolve::write_lock(&lock_path, &lock)?;
    println!(
        "installed {} {} ({})",
        resolved.name,
        resolved.manifest.version,
        &resolved.rev[..12]
    );

    if !no_deploy {
        deploy_one(ctx, &resolved.manifest, harnesses, false, false, false, via)?;
    }
    Ok(())
}

fn check_dep_version(lock: &LockFile, dep: &DependsDecl) -> Result<()> {
    let Some(req) = &dep.version else {
        return Ok(());
    };
    let entry = resolve::require_locked(lock, &dep.pkg)?;
    let req = semver::VersionReq::parse(req)
        .with_context(|| format!("bad version requirement '{req}' for {}", dep.pkg))?;
    let installed = semver::Version::parse(&entry.version)
        .with_context(|| format!("installed {} has non-semver version", dep.pkg))?;
    if !req.matches(&installed) {
        bail!(
            "dependency conflict: {} {} is installed but '{req}' is required",
            dep.pkg,
            entry.version
        );
    }
    Ok(())
}

pub fn remove(ctx: &Ctx, name: &str, keep_files: bool) -> Result<()> {
    let lock_path = ctx.lock_path();
    let mut lock = resolve::read_lock(&lock_path)?;
    resolve::require_locked(&lock, name)?;

    if !keep_files {
        undeploy_cmd(ctx, &[name.to_string()], &[], false)?;
    }
    lock.packages.retain(|p| p.name != name);
    resolve::write_lock(&lock_path, &lock)?;
    store::remove_store_entries(ctx.dirs, name)?;
    println!("removed {name}");
    Ok(())
}

// ---- deploy / undeploy --------------------------------------------------------

pub fn deploy_cmd(
    ctx: &Ctx,
    packages: &[String],
    harnesses: &[String],
    dry_run: bool,
    strict: bool,
    force: bool,
) -> Result<()> {
    let lock = resolve::read_lock(&ctx.lock_path())?;
    let names: Vec<String> = if packages.is_empty() {
        lock.packages.iter().map(|p| p.name.clone()).collect()
    } else {
        packages.to_vec()
    };
    if names.is_empty() {
        bail!("nothing to deploy — install a package first");
    }
    for name in names {
        let entry = resolve::require_locked(&lock, &name)?;
        let manifest = load::load_package(&resolve::locked_store_path(ctx.dirs, entry))?;
        deploy_one(ctx, &manifest, harnesses, dry_run, strict, force, "direct")?;
    }
    Ok(())
}

/// Polyfills available to a plan: the package's own plus every installed
/// package's. Shared by deploy and drift status (whose dest→src mapping
/// re-runs the same pure plan).
pub(crate) fn gather_polyfills<'a>(
    manifest: &'a PackageManifest,
    dep_manifests: &'a [PackageManifest],
) -> Vec<AvailablePolyfill<'a>> {
    let mut polyfills: Vec<AvailablePolyfill> = manifest
        .polyfills
        .iter()
        .map(|decl| AvailablePolyfill {
            pkg_root: &manifest.root,
            decl,
        })
        .collect();
    for m in dep_manifests {
        if m.name != manifest.name {
            polyfills.extend(m.polyfills.iter().map(|decl| AvailablePolyfill {
                pkg_root: &m.root,
                decl,
            }));
        }
    }
    polyfills
}

pub fn deploy_one(
    ctx: &Ctx,
    manifest: &PackageManifest,
    harnesses: &[String],
    dry_run: bool,
    strict: bool,
    force: bool,
    via: &str,
) -> Result<()> {
    let ids = ctx.harness_ids(harnesses)?;
    let targets = ctx.targets();

    // Polyfills come from the package itself plus everything installed.
    let lock = resolve::read_lock(&ctx.lock_path())?;
    let dep_manifests = resolve::locked_manifests(ctx.dirs, &lock);
    let polyfills = gather_polyfills(manifest, &dep_manifests);

    let plan = plan(&PlanRequest {
        manifest,
        harnesses: &ids,
        scope: ctx.scope,
        targets: &targets,
        polyfills: &polyfills,
        strict,
    })?;

    for skip in &plan.skips {
        eprintln!(
            "warning: skipped {} on {}: {}",
            skip.what,
            skip.harness.name(),
            skip.reason
        );
    }

    if dry_run {
        println!(
            "plan for {} ({} actions):",
            manifest.name,
            plan.actions.len()
        );
        for a in &plan.actions {
            match &a.action {
                Action::CopyDir { src, dst } => {
                    println!(
                        "  [{}] {} copy-dir {} -> {}",
                        a.harness.name(),
                        a.what,
                        src.display(),
                        dst.display()
                    )
                }
                Action::CopyFile { src, dst } => {
                    println!(
                        "  [{}] {} copy {} -> {}",
                        a.harness.name(),
                        a.what,
                        src.display(),
                        dst.display()
                    )
                }
                Action::WriteFile { dst, .. } => {
                    println!(
                        "  [{}] {} write {}",
                        a.harness.name(),
                        a.what,
                        dst.display()
                    )
                }
                Action::MergeSettings { file, .. } => {
                    println!(
                        "  [{}] {} merge into {}",
                        a.harness.name(),
                        a.what,
                        file.display()
                    )
                }
            }
        }
        return Ok(());
    }

    let state_path = ctx.state_path();
    let mut state = DeployState::load(&state_path)?;
    let report = apply(&plan, manifest, &mut state, via, force)?;
    state.save(&state_path)?;

    // Inside a git checkout/worktree, hide what we just wrote (plus our own
    // bookkeeping dir) from `git status` — packages are managed artifacts,
    // promoted upstream via the package repo, not committed to the project.
    if ctx.scope == Scope::Project && ctx.git_exclude {
        let mut dests: Vec<PathBuf> = plan
            .actions
            .iter()
            .map(|a| match &a.action {
                Action::CopyDir { dst, .. }
                | Action::CopyFile { dst, .. }
                | Action::WriteFile { dst, .. } => dst.clone(),
                Action::MergeSettings { file, .. } => file.clone(),
            })
            .collect();
        dests.push(ctx.project_root.join(".aciddog-pkg"));
        match super::deploy::gitexclude::ensure_excluded(&ctx.project_root, &dests) {
            Ok(0) => {}
            Ok(n) => println!("git-exclude: {n} pattern(s) added to info/exclude"),
            Err(e) => eprintln!("warning: git exclude failed: {e}"),
        }
    }

    for w in &report.warnings {
        eprintln!("warning: {w}");
    }
    for c in &report.conflicts {
        eprintln!("warning: kept user-modified {c} (use --force to overwrite)");
    }
    println!(
        "deployed {}: {} files, {} settings merges{}",
        manifest.name,
        report.files_written,
        report.settings_merged,
        if report.conflicts.is_empty() {
            String::new()
        } else {
            format!(", {} conflicts kept", report.conflicts.len())
        }
    );
    Ok(())
}

pub fn undeploy_cmd(
    ctx: &Ctx,
    packages: &[String],
    harnesses: &[String],
    force: bool,
) -> Result<()> {
    let state_path = ctx.state_path();
    let mut state = DeployState::load(&state_path)?;
    let names: Vec<String> = if packages.is_empty() {
        state.deployments.keys().cloned().collect()
    } else {
        packages.to_vec()
    };
    let harness_filter: Option<Vec<String>> = if harnesses.is_empty() {
        None
    } else {
        Some(harnesses.to_vec())
    };

    for name in names {
        let report = undeploy_state(&name, harness_filter.as_deref(), &mut state, force)?;
        for c in &report.conflicts {
            eprintln!("warning: kept user-modified {c} (use --force to remove)");
        }
        for w in &report.warnings {
            eprintln!("warning: {w}");
        }
        println!(
            "undeployed {name}: {} files removed, {} settings cleaned",
            report.files_removed, report.settings_cleaned
        );
    }
    state.save(&state_path)?;
    Ok(())
}

// ---- status -------------------------------------------------------------------

/// Drift report: which deployed packages have local modifications (edited /
/// added / deleted files vs the recorded deploy hashes).
pub fn status(ctx: &Ctx, packages: &[String], json: bool) -> Result<()> {
    let statuses = super::deploy::status::package_status(ctx, packages)?;
    if json {
        let mut out = serde_json::json!({
            "scope": format!("{:?}", ctx.scope).to_lowercase(),
            "packages": statuses,
        });
        if let Some(sub) = &ctx.sub {
            out["harness"] = serde_json::json!(sub.harness.name());
            out["account"] = serde_json::json!(sub.account);
        }
        return print_json(&out);
    }
    if statuses.is_empty() {
        println!("no packages installed at {:?} scope", ctx.scope);
        return Ok(());
    }
    use super::deploy::status::{ChangeKind, DriftState};
    for s in &statuses {
        let state = match s.state {
            DriftState::Clean => "clean",
            DriftState::Modified => "modified",
            DriftState::NotDeployed => "not deployed",
            DriftState::StaleDeploy => "stale deploy (redeploy first)",
        };
        println!("{:<24} {:<10} {state}", s.name, s.version);
        for c in &s.changes {
            let kind = match c.kind {
                ChangeKind::Modified => "modified",
                ChangeKind::Added => "added",
                ChangeKind::Deleted => "deleted",
            };
            match &c.src {
                Some(src) => println!("  {kind:<9} {} <- {src}", c.dest),
                None => println!("  {kind:<9} {} (not promotable)", c.dest),
            }
        }
        for src in &s.conflicts {
            println!("  conflict  {src}: deployed copies diverged from each other");
        }
    }
    Ok(())
}

// ---- sync ---------------------------------------------------------------------

/// Make the scope's installed+deployed set exactly match `specs`
/// (idempotent desired-state apply — the primitive behind declarative
/// workspace packages). Locked packages outside the specs' dependency
/// closure are removed; missing or out-of-date specs are installed.
pub fn sync(
    ctx: &Ctx,
    specs: &[String],
    harnesses: &[String],
    dry_run: bool,
    empty_ok: bool,
) -> Result<()> {
    if specs.is_empty() && !empty_ok {
        bail!(
            "sync with no packages removes everything at this scope — pass --empty-ok to confirm"
        );
    }
    let repos = resolve::load_known_repos(ctx.dirs, true)?;

    // Resolve every spec up front: validates names and pins target revs.
    struct Desired {
        spec: String,
        resolved: resolve::Resolved,
    }
    let mut desired: Vec<Desired> = Vec::new();
    for spec in specs {
        let (name, want) = match spec.split_once('@') {
            Some((n, w)) => (n, Some(w)),
            None => (spec.as_str(), None),
        };
        let resolved = resolve::resolve(ctx.dirs, &repos, name, want)?;
        if desired.iter().any(|d| d.resolved.name == resolved.name) {
            continue;
        }
        desired.push(Desired {
            spec: spec.clone(),
            resolved,
        });
    }

    // Keep the dependency closure: a locked package that a desired one
    // depends on (transitively) must survive the removal pass.
    let mut keep: std::collections::BTreeSet<String> =
        desired.iter().map(|d| d.resolved.name.clone()).collect();
    let mut queue: Vec<PackageManifest> = desired
        .iter()
        .map(|d| d.resolved.manifest.clone())
        .collect();
    while let Some(m) = queue.pop() {
        for dep in &m.depends {
            if keep.insert(dep.pkg.clone()) {
                let r = resolve::resolve(ctx.dirs, &repos, &dep.pkg, None)?;
                queue.push(r.manifest);
            }
        }
    }

    let lock = resolve::read_lock(&ctx.lock_path())?;
    let state = DeployState::load(&ctx.state_path())?;
    let deployed_ok = |name: &str| {
        state.deployments.get(name).is_some_and(|d| {
            !d.targets.is_empty() && harnesses.iter().all(|h| d.targets.contains_key(h))
        })
    };

    let removed: Vec<String> = lock
        .packages
        .iter()
        .filter(|p| !keep.contains(&p.name))
        .map(|p| p.name.clone())
        .collect();
    let mut unchanged = Vec::new();
    let mut apply = Vec::new(); // (spec, is_update)
    for d in &desired {
        match lock.packages.iter().find(|p| p.name == d.resolved.name) {
            Some(entry) if entry.rev == d.resolved.rev && deployed_ok(&entry.name) => {
                unchanged.push(d.resolved.name.clone());
            }
            Some(_) => apply.push((d, true)),
            None => apply.push((d, false)),
        }
    }

    if dry_run {
        for name in &removed {
            println!("would remove {name}");
        }
        for (d, is_update) in &apply {
            println!(
                "would {} {} ({})",
                if *is_update { "update" } else { "install" },
                d.resolved.name,
                d.resolved.manifest.version
            );
        }
        for name in &unchanged {
            println!("unchanged {name}");
        }
        return Ok(());
    }

    for name in &removed {
        remove(ctx, name, false)?;
    }
    let (mut added_n, mut updated_n) = (0, 0);
    for (d, is_update) in &apply {
        install(ctx, &d.spec, harnesses, false, "sync")?;
        if *is_update {
            updated_n += 1;
        } else {
            added_n += 1;
        }
    }
    println!(
        "sync: {added_n} added, {updated_n} updated, {} removed, {} unchanged",
        removed.len(),
        unchanged.len()
    );
    Ok(())
}

// ---- sub targets --------------------------------------------------------------

/// List every (harness, account) pair that has an overlay, with its
/// installed-package count from the pair's lockfile.
pub fn sub_list(dirs: &Dirs, json: bool) -> Result<()> {
    let mut pairs = Vec::new();
    let subs = dirs.subs_dir();
    if let Ok(harnesses) = std::fs::read_dir(&subs) {
        for h in harnesses.flatten() {
            let Some(harness) = h.file_name().to_str().map(String::from) else {
                continue;
            };
            let Ok(accounts) = std::fs::read_dir(h.path()) else {
                continue;
            };
            for a in accounts.flatten() {
                if !a.path().is_dir() {
                    continue;
                }
                let Some(account) = a.file_name().to_str().map(String::from) else {
                    continue;
                };
                let lock = resolve::read_lock(&dirs.sub_lockfile(&harness, &account))?;
                pairs.push(serde_json::json!({
                    "harness": harness,
                    "account": account,
                    "packages": lock.packages.len(),
                }));
            }
        }
    }
    if json {
        return print_json(&serde_json::json!({ "pairs": pairs }));
    }
    if pairs.is_empty() {
        println!("no per-subscription packages (aciddog-pkg install --scope sub ...)");
        return Ok(());
    }
    for p in &pairs {
        println!(
            "{:<10} {:<24} {} package(s)",
            p["harness"].as_str().unwrap(),
            p["account"].as_str().unwrap(),
            p["packages"]
        );
    }
    Ok(())
}

/// Delete a pair's overlay dir, lockfile and deploy state. No per-file
/// undeploy is needed: every deployed artifact lives inside the overlay.
pub fn sub_purge(dirs: &Dirs, harness: &str, account: &str) -> Result<()> {
    let id =
        HarnessId::parse(harness).ok_or_else(|| anyhow::anyhow!("unknown harness '{harness}'"))?;
    validate_account(account)?;
    let mut removed = 0;
    for path in [
        dirs.sub_overlay_dir(id.name(), account),
        dirs.sub_deploy_state(id.name(), account),
        dirs.sub_lockfile(id.name(), account),
    ] {
        if !path.exists() {
            continue;
        }
        if path.is_dir() {
            std::fs::remove_dir_all(&path)
                .with_context(|| format!("removing {}", path.display()))?;
        } else {
            std::fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
        }
        removed += 1;
    }
    if removed == 0 {
        println!("nothing to purge for {harness}/{account}");
    } else {
        println!("purged {harness}/{account}");
    }
    Ok(())
}

// ---- update -----------------------------------------------------------------

pub fn update(ctx: &Ctx, packages: &[String], dry_run: bool) -> Result<()> {
    let repos = resolve::load_known_repos(ctx.dirs, true)?;
    let lock_path = ctx.lock_path();
    let mut lock = resolve::read_lock(&lock_path)?;
    if lock.packages.is_empty() {
        println!("nothing installed at {:?} scope", ctx.scope);
        return Ok(());
    }

    let names: Vec<String> = if packages.is_empty() {
        lock.packages.iter().map(|p| p.name.clone()).collect()
    } else {
        packages.to_vec()
    };

    let state = DeployState::load(&ctx.state_path())?;
    let mut changed = 0;
    for name in names {
        let entry = resolve::require_locked(&lock, &name)?.clone();
        let qualified = format!("{}/{}", entry.repo, entry.name);
        let resolved = match resolve::resolve(ctx.dirs, &repos, &qualified, None) {
            Ok(r) => r,
            Err(e) => {
                eprintln!("warning: cannot re-resolve {name}: {e}");
                continue;
            }
        };
        if resolved.rev == entry.rev {
            println!("{name} {} is up to date", entry.version);
            continue;
        }
        changed += 1;
        println!(
            "{name}: {} ({}) -> {} ({})",
            entry.version,
            &entry.rev[..12],
            resolved.manifest.version,
            &resolved.rev[..12]
        );
        if dry_run {
            continue;
        }

        // Redeploy to the harnesses this package was deployed to.
        let deployed_harnesses: Vec<String> = state
            .deployments
            .get(&name)
            .map(|d| d.targets.keys().cloned().collect())
            .unwrap_or_default();
        if !deployed_harnesses.is_empty() {
            deploy_one(
                ctx,
                &resolved.manifest,
                &deployed_harnesses,
                false,
                false,
                false,
                "direct",
            )?;
        }

        resolve::upsert_lock(
            &mut lock,
            LockEntry {
                name: resolved.name.clone(),
                repo: resolved.repo.clone(),
                rev: resolved.rev.clone(),
                version: resolved.manifest.version.clone(),
            },
        );
    }
    if !dry_run && changed > 0 {
        resolve::write_lock(&lock_path, &lock)?;
    }
    println!(
        "{changed} package(s) updated{}",
        if dry_run { " (dry run)" } else { "" }
    );
    Ok(())
}

// ---- doctor -----------------------------------------------------------------

pub fn doctor(ctx: &Ctx, matrix: bool) -> Result<()> {
    if matrix {
        print!("{:<12}", "");
        for c in Capability::ALL {
            print!("{:<12}", c.name());
        }
        println!();
        for h in HarnessId::ALL {
            print!("{:<12}", h.name());
            for c in Capability::ALL {
                let s = match support(h, c) {
                    Support::Native => "native",
                    Support::Polyfill => "polyfill",
                    Support::Unsupported => "-",
                };
                print!("{s:<12}");
            }
            println!();
        }
        return Ok(());
    }

    // git present?
    match std::process::Command::new("git").arg("--version").output() {
        Ok(o) if o.status.success() => println!("git: ok"),
        _ => println!("git: MISSING — repos/install/update will not work"),
    }

    // Harnesses detected.
    let detected = detect_all(&ctx.dirs.home);
    for h in HarnessId::ALL {
        let mark = if detected.contains(&h) {
            "detected"
        } else {
            "not found"
        };
        println!("harness {:<10} {mark}", h.name());
    }
    if detected.contains(&HarnessId::Pi) {
        println!(
            "note: pi trust-gates project-local resources; approve the project in pi \
             (or set defaultProjectTrust) for .pi deploys to load"
        );
    }

    // Deploy drift: files whose hash no longer matches what we wrote.
    let state = DeployState::load(&ctx.state_path())?;
    let mut drift = 0;
    for (pkg, dep) in &state.deployments {
        for (harness, target) in &dep.targets {
            for f in &target.files {
                match std::fs::read(&f.path) {
                    Ok(bytes) if super::deploy::state::sha256_hex(&bytes) == f.sha256 => {}
                    Ok(_) => {
                        println!("drift: {pkg}/{harness}: user-modified {}", f.path);
                        drift += 1;
                    }
                    Err(_) => {
                        println!("drift: {pkg}/{harness}: missing {}", f.path);
                        drift += 1;
                    }
                }
            }
        }
    }
    if drift == 0 && !state.deployments.is_empty() {
        println!("deployments: clean ({} packages)", state.deployments.len());
    }
    Ok(())
}

// ---- scaffolding -------------------------------------------------------------

pub fn package_new(name: &str) -> Result<()> {
    super::authoring::scaffold_package(Path::new(name), name)?;
    println!("created {name}/package.wcl");
    Ok(())
}

pub fn package_lint(path: &Path) -> Result<()> {
    let manifest = load::load_package(path)?;
    println!(
        "ok: {} {} ({} skills, {} agents, {} commands, {} mcp, {} hooks, {} settings, {} polyfills)",
        manifest.name,
        manifest.version,
        manifest.skills.len(),
        manifest.agents.len(),
        manifest.commands.len(),
        manifest.mcps.len(),
        manifest.hooks.len(),
        manifest.settings.len(),
        manifest.polyfills.len(),
    );
    Ok(())
}

// ---- profiles ---------------------------------------------------------------

fn profile_path(dirs: &Dirs, name: &str) -> PathBuf {
    dirs.profiles_dir().join(format!("{name}.wcl"))
}

fn load_profile_by_name(dirs: &Dirs, name: &str) -> Result<Profile> {
    let path = profile_path(dirs, name);
    if path.exists() {
        return load::load_profile(&path);
    }
    // Project file acts as an anonymous profile.
    let project = std::env::current_dir()?.join(".aciddog-pkg/project.wcl");
    if name == "project" && project.exists() {
        return load::load_profile(&project);
    }
    bail!("no profile '{name}' ({} not found)", path.display());
}

pub fn profile_list(dirs: &Dirs) -> Result<()> {
    let dir = dirs.profiles_dir();
    let mut found = false;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        for e in entries.flatten() {
            let path = e.path();
            if path.extension().and_then(|x| x.to_str()) == Some("wcl")
                && let Ok(p) = load::load_profile(&path)
            {
                println!(
                    "{:<20} {} packages, scope {}",
                    p.name,
                    p.uses.len(),
                    p.scope
                );
                found = true;
            }
        }
    }
    if !found {
        println!("no profiles in {}", dir.display());
    }
    Ok(())
}

pub fn profile_show(dirs: &Dirs, name: &str) -> Result<()> {
    let p = load_profile_by_name(dirs, name)?;
    println!("profile {} (scope {})", p.name, p.scope);
    if let Some(d) = &p.description {
        println!("  {d}");
    }
    if let Some(hs) = &p.harnesses {
        println!("  harnesses: {}", hs.join(", "));
    }
    for u in &p.uses {
        match &u.harnesses {
            Some(hs) => println!("  use {} ({})", u.pkg, hs.join(", ")),
            None => println!("  use {}", u.pkg),
        }
    }
    Ok(())
}

pub fn profile_apply(
    dirs: &Dirs,
    name: &str,
    scope_flag: Option<&str>,
    dry_run: bool,
) -> Result<()> {
    let profile = load_profile_by_name(dirs, name)?;
    let scope = match scope_flag.unwrap_or(&profile.scope) {
        "user" => Scope::User,
        "project" => Scope::Project,
        other => bail!(
            "profile {name}: unknown scope '{other}' (profiles support user/project; \
             sub scope is not supported for profiles)"
        ),
    };
    let ctx = Ctx::new(dirs, scope)?;
    let via = format!("profile:{name}");
    for u in &profile.uses {
        let harnesses: Vec<String> = u
            .harnesses
            .clone()
            .or_else(|| profile.harnesses.clone())
            .unwrap_or_default();
        if dry_run {
            println!("would install+deploy {} ({:?})", u.pkg, harnesses);
            continue;
        }
        install(&ctx, &u.pkg, &harnesses, false, &via)?;
    }
    if !dry_run {
        println!("profile '{name}' applied at {:?} scope", scope);
    }
    Ok(())
}

pub fn profile_remove(dirs: &Dirs, name: &str) -> Result<()> {
    let profile = load_profile_by_name(dirs, name)?;
    let scope = match profile.scope.as_str() {
        "project" => Scope::Project,
        _ => Scope::User,
    };
    let ctx = Ctx::new(dirs, scope)?;
    let state_path = ctx.state_path();
    let mut state = DeployState::load(&state_path)?;
    let via = format!("profile:{name}");

    for u in &profile.uses {
        let Some(dep) = state.deployments.get_mut(&u.pkg) else {
            continue;
        };
        dep.via.retain(|v| v != &via);
        if dep.via.is_empty() {
            let report = undeploy_state(&u.pkg, None, &mut state, false)?;
            for w in &report.warnings {
                eprintln!("warning: {w}");
            }
            println!(
                "undeployed {} ({} files removed)",
                u.pkg, report.files_removed
            );
        } else {
            println!("kept {} (still required via {})", u.pkg, dep.via.join(", "));
        }
    }
    state.save(&state_path)?;
    println!("profile '{name}' removed");
    Ok(())
}
