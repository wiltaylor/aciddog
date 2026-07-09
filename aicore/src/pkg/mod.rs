pub mod capability;
pub mod deploy;
pub mod gitio;
pub mod harness;
pub mod model;
pub mod ops;
pub mod resolve;
pub mod store;
pub mod vocab;
pub mod wclout;

use anyhow::Result;

use crate::cli::{Command, PackageCmd, ProfileCmd, RepoCmd};
use crate::config::Config;
use crate::dirs::Dirs;
use deploy::actions::Scope;

pub fn dispatch(cmd: Command, _config: &Config, dirs: &Dirs) -> Result<()> {
    match cmd {
        Command::Repo(repo) => match repo {
            RepoCmd::Add { url, name } => ops::repo_add(dirs, &url, name.as_deref()),
            RepoCmd::Remove { name } => ops::repo_remove(dirs, &name),
            RepoCmd::List => ops::repo_list(dirs),
            RepoCmd::Refresh => ops::repo_refresh(dirs),
        },
        Command::Search { term } => ops::search(dirs, &term),
        Command::Info { package } => ops::info(dirs, &package),
        Command::List { available } => {
            let ctx = ops::Ctx::new(dirs, Scope::User)?;
            ops::list(&ctx, available)
        }
        Command::Install {
            package,
            scope,
            harnesses,
            no_deploy,
        } => {
            let ctx = ops::Ctx::new(dirs, parse_scope(&scope))?;
            ops::install(&ctx, &package, &harnesses, no_deploy, "direct")
        }
        Command::Remove {
            package,
            keep_files,
        } => {
            let ctx = ops::Ctx::new(dirs, Scope::User)?;
            ops::remove(&ctx, &package, keep_files)
        }
        Command::Update { packages, dry_run } => {
            let ctx = ops::Ctx::new(dirs, detect_scope())?;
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
            let ctx = ops::Ctx::new(dirs, parse_scope(&scope))?;
            ops::deploy_cmd(&ctx, &packages, &harnesses, dry_run, strict, force)
        }
        Command::Undeploy {
            packages,
            harnesses,
            force,
        } => {
            let ctx = ops::Ctx::new(dirs, detect_scope())?;
            ops::undeploy_cmd(&ctx, &packages, &harnesses, force)
        }
        Command::Profile(profile) => match profile {
            ProfileCmd::List => ops::profile_list(dirs),
            ProfileCmd::Show { name } => ops::profile_show(dirs, &name),
            ProfileCmd::Apply {
                name,
                scope,
                dry_run,
            } => ops::profile_apply(dirs, &name, scope.as_deref(), dry_run),
            ProfileCmd::Remove { name } => ops::profile_remove(dirs, &name),
        },
        Command::Doctor { matrix } => {
            let ctx = ops::Ctx::new(dirs, detect_scope())?;
            ops::doctor(&ctx, matrix)
        }
        Command::Package(pkg) => match pkg {
            PackageCmd::New { name } => ops::package_new(&name),
            PackageCmd::Lint { path } => ops::package_lint(&path),
        },
        other => anyhow::bail!("unexpected command routed to pkg: {other:?}"),
    }
}

fn parse_scope(s: &str) -> Scope {
    Scope::parse(s).unwrap_or(Scope::User)
}

/// Project scope when the cwd has an .aicore dir, else user scope.
fn detect_scope() -> Scope {
    if std::env::current_dir().is_ok_and(|d| d.join(".aicore").is_dir()) {
        Scope::Project
    } else {
        Scope::User
    }
}
