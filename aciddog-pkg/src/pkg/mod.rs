pub mod authoring;
pub mod capability;
pub mod deploy;
pub mod gitio;
pub mod harness;
pub mod model;
pub mod ops;
pub mod promote;
pub mod resolve;
pub mod store;
pub mod tools;
pub mod vocab;
pub mod wclout;

use anyhow::{Context, Result, bail};

use crate::cli::{Command, PackageCmd, ProfileCmd, RepoCmd, SubCmd};
use crate::dirs::Dirs;
use capability::HarnessId;
use deploy::actions::Scope;

pub fn dispatch(cmd: Command, dirs: &Dirs, json: bool) -> Result<()> {
    match cmd {
        Command::Repo(repo) => match repo {
            RepoCmd::Add {
                url,
                name,
                readonly,
            } => {
                no_json(json)?;
                ops::repo_add(dirs, &url, name.as_deref(), readonly)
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
            RepoCmd::Inspect { path } => authoring::repo_inspect(&path, json),
            RepoCmd::AddPackage { name, dir, path } => {
                no_json(json)?;
                authoring::repo_add_package(&dir, &name, path.as_deref())
            }
        },
        Command::Search { term } => ops::search(dirs, &term, json),
        Command::Info { package } => ops::info(dirs, &package, json),
        Command::List {
            available,
            scope,
            harnesses,
            account,
        } => {
            let scope = scope_or(scope.as_deref(), Scope::User);
            let ctx = make_ctx(dirs, scope, &harnesses, account.as_deref())?;
            ops::list(&ctx, available, json)
        }
        Command::Install {
            package,
            scope,
            harnesses,
            account,
            no_deploy,
            no_git_exclude,
        } => {
            no_json(json)?;
            let ctx = make_ctx(dirs, parse_scope(&scope), &harnesses, account.as_deref())?
                .with_git_exclude(!no_git_exclude);
            ops::install(&ctx, &package, &harnesses, no_deploy, "direct")
        }
        Command::Remove {
            package,
            keep_files,
            scope,
            harnesses,
            account,
        } => {
            no_json(json)?;
            let scope = scope_or(scope.as_deref(), Scope::User);
            let ctx = make_ctx(dirs, scope, &harnesses, account.as_deref())?;
            ops::remove(&ctx, &package, keep_files)
        }
        Command::Update {
            packages,
            dry_run,
            no_git_exclude,
            scope,
            harnesses,
            account,
        } => {
            no_json(json)?;
            let scope = scope_or(scope.as_deref(), detect_scope());
            let ctx = make_ctx(dirs, scope, &harnesses, account.as_deref())?
                .with_git_exclude(!no_git_exclude);
            ops::update(&ctx, &packages, dry_run)
        }
        Command::Deploy {
            packages,
            harnesses,
            scope,
            account,
            dry_run,
            strict,
            force,
            no_git_exclude,
        } => {
            no_json(json)?;
            let ctx = make_ctx(dirs, parse_scope(&scope), &harnesses, account.as_deref())?
                .with_git_exclude(!no_git_exclude);
            ops::deploy_cmd(&ctx, &packages, &harnesses, dry_run, strict, force)
        }
        Command::Undeploy {
            packages,
            harnesses,
            force,
            scope,
            account,
        } => {
            no_json(json)?;
            let scope = scope_or(scope.as_deref(), detect_scope());
            let ctx = make_ctx(dirs, scope, &harnesses, account.as_deref())?;
            ops::undeploy_cmd(&ctx, &packages, &harnesses, force)
        }
        Command::Status {
            packages,
            scope,
            harnesses,
            account,
        } => {
            let scope = scope_or(scope.as_deref(), detect_scope());
            let ctx = make_ctx(dirs, scope, &harnesses, account.as_deref())?;
            ops::status(&ctx, &packages, json)
        }
        Command::Promote {
            package,
            bump,
            message,
            dry_run,
            stale_ok,
            scope,
            harnesses,
            account,
        } => {
            no_json(json)?;
            let scope = scope_or(scope.as_deref(), detect_scope());
            let ctx = make_ctx(dirs, scope, &harnesses, account.as_deref())?;
            let opts = promote::PromoteOpts {
                bump: promote::Bump::parse(&bump)
                    .with_context(|| format!("unknown bump '{bump}'"))?,
                message,
                dry_run,
                stale_ok,
            };
            promote::promote(&ctx, &package, &opts)
        }
        Command::Sync {
            specs,
            scope,
            harnesses,
            account,
            dry_run,
            empty_ok,
            no_git_exclude,
        } => {
            no_json(json)?;
            let scope = scope_or(scope.as_deref(), detect_scope());
            let ctx = make_ctx(dirs, scope, &harnesses, account.as_deref())?
                .with_git_exclude(!no_git_exclude);
            ops::sync(&ctx, &specs, &harnesses, dry_run, empty_ok)
        }
        Command::Sub(sub) => match sub {
            SubCmd::List => ops::sub_list(dirs, json),
            SubCmd::Purge { harness, account } => {
                no_json(json)?;
                ops::sub_purge(dirs, &harness, &account)
            }
        },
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
            // publish reports a machine-readable result; the rest are
            // text-only mutations.
            if !matches!(pkg, PackageCmd::Publish { .. }) {
                no_json(json)?;
            }
            match pkg {
                PackageCmd::New { name } => ops::package_new(&name),
                PackageCmd::Lint { path } => ops::package_lint(&path),
                PackageCmd::Publish {
                    dir,
                    message,
                    bump,
                    dry_run,
                } => authoring::package_publish(
                    &dir,
                    &authoring::PublishOpts {
                        message,
                        bump: promote::Bump::parse(&bump)
                            .with_context(|| format!("unknown bump '{bump}'"))?,
                        dry_run,
                        json,
                    },
                ),
                PackageCmd::Add {
                    kind,
                    name,
                    dir,
                    event,
                    scope,
                } => authoring::package_add_item(&dir, &kind, &name, &event, &scope),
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

/// Build the invocation Ctx, enforcing the sub-scope pairing rules: sub
/// requires exactly one --harness plus --account; --account is invalid
/// anywhere else.
fn make_ctx<'a>(
    dirs: &'a Dirs,
    scope: Scope,
    harnesses: &[String],
    account: Option<&str>,
) -> Result<ops::Ctx<'a>> {
    if scope != Scope::Sub {
        if account.is_some() {
            bail!("--account is only valid with --scope sub");
        }
        return ops::Ctx::new(dirs, scope);
    }
    let Some(account) = account else {
        bail!("--scope sub requires --account <name>");
    };
    let [harness] = harnesses else {
        bail!("--scope sub requires exactly one --harness (claude or codex)");
    };
    let id =
        HarnessId::parse(harness).ok_or_else(|| anyhow::anyhow!("unknown harness '{harness}'"))?;
    ops::Ctx::new_sub(dirs, id, account)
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
