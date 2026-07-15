pub mod capability;
pub mod deploy;
pub mod gitio;
pub mod harness;
pub mod model;
pub mod ops;
pub mod resolve;
pub mod store;
pub mod tools;
pub mod vocab;
pub mod wclout;

use anyhow::{Result, bail};

use crate::cli::{Command, PackageCmd, ProfileCmd, RepoCmd};
use crate::dirs::Dirs;
use deploy::actions::Scope;

pub fn dispatch(cmd: Command, dirs: &Dirs, json: bool) -> Result<()> {
    match cmd {
        Command::Repo(repo) => match repo {
            RepoCmd::Add { url, name } => {
                no_json(json)?;
                ops::repo_add(dirs, &url, name.as_deref())
            }
            RepoCmd::Remove { name } => {
                no_json(json)?;
                ops::repo_remove(dirs, &name)
            }
            RepoCmd::List => ops::repo_list(dirs, json),
            RepoCmd::Refresh => {
                no_json(json)?;
                ops::repo_refresh(dirs)
            }
        },
        Command::Search { term } => ops::search(dirs, &term, json),
        Command::Info { package } => ops::info(dirs, &package, json),
        Command::List { available, scope } => {
            let ctx = ops::Ctx::new(dirs, scope_or(scope.as_deref(), Scope::User))?;
            ops::list(&ctx, available, json)
        }
        Command::Install {
            package,
            scope,
            harnesses,
            no_deploy,
        } => {
            no_json(json)?;
            let ctx = ops::Ctx::new(dirs, parse_scope(&scope))?;
            ops::install(&ctx, &package, &harnesses, no_deploy, "direct")
        }
        Command::Remove {
            package,
            keep_files,
            scope,
        } => {
            no_json(json)?;
            let ctx = ops::Ctx::new(dirs, scope_or(scope.as_deref(), Scope::User))?;
            ops::remove(&ctx, &package, keep_files)
        }
        Command::Update {
            packages,
            dry_run,
            scope,
        } => {
            no_json(json)?;
            let ctx = ops::Ctx::new(dirs, scope_or(scope.as_deref(), detect_scope()))?;
            ops::update(&ctx, &packages, dry_run)
        }
        Command::Deploy {
            packages,
            harnesses,
            scope,
            dry_run,
            strict,
            force,
        } => {
            no_json(json)?;
            let ctx = ops::Ctx::new(dirs, parse_scope(&scope))?;
            ops::deploy_cmd(&ctx, &packages, &harnesses, dry_run, strict, force)
        }
        Command::Undeploy {
            packages,
            harnesses,
            force,
            scope,
        } => {
            no_json(json)?;
            let ctx = ops::Ctx::new(dirs, scope_or(scope.as_deref(), detect_scope()))?;
            ops::undeploy_cmd(&ctx, &packages, &harnesses, force)
        }
        Command::Profile(profile) => {
            no_json(json)?;
            match profile {
                ProfileCmd::List => ops::profile_list(dirs),
                ProfileCmd::Show { name } => ops::profile_show(dirs, &name),
                ProfileCmd::Apply {
                    name,
                    scope,
                    dry_run,
                } => ops::profile_apply(dirs, &name, scope.as_deref(), dry_run),
                ProfileCmd::Remove { name } => ops::profile_remove(dirs, &name),
            }
        }
        Command::Doctor { matrix } => {
            no_json(json)?;
            let ctx = ops::Ctx::new(dirs, detect_scope())?;
            ops::doctor(&ctx, matrix)
        }
        Command::Package(pkg) => {
            no_json(json)?;
            match pkg {
                PackageCmd::New { name } => ops::package_new(&name),
                PackageCmd::Lint { path } => ops::package_lint(&path),
            }
        }
        other => anyhow::bail!("unexpected command routed to pkg: {other:?}"),
    }
}

fn no_json(json: bool) -> Result<()> {
    if json {
        bail!("--json is not supported for this command");
    }
    Ok(())
}

fn parse_scope(s: &str) -> Scope {
    Scope::parse(s).unwrap_or(Scope::User)
}

fn scope_or(flag: Option<&str>, fallback: Scope) -> Scope {
    flag.and_then(Scope::parse).unwrap_or(fallback)
}

/// Project scope when the cwd has an .aciddog-pkg dir, else user scope.
fn detect_scope() -> Scope {
    if std::env::current_dir().is_ok_and(|d| d.join(".aciddog-pkg").is_dir()) {
        Scope::Project
    } else {
        Scope::User
    }
}
