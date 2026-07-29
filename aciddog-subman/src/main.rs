mod cli;
mod config;
mod dirs;
mod harness;
mod isolate;
mod login;
mod ops;
mod provider;
mod providers;
mod store;
mod swap;
mod sync;
mod usage;

use anyhow::Result;
use clap::Parser;

use crate::cli::{Cli, Command};
use crate::provider::parse_provider;

fn main() {
    let cli = Cli::parse();
    let exit = match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("aciddog-subman: error: {err:#}");
            1
        }
    };
    std::process::exit(exit);
}

fn run(cli: Cli) -> Result<i32> {
    let dirs = dirs::Dirs::resolve();
    let config = config::Config::load(cli.config.as_deref(), &dirs)?;

    match cli.command {
        Command::Login {
            provider,
            name,
            api_key,
            no_discover,
        } => {
            no_json(cli.json)?;
            login::login(
                &dirs,
                &config,
                parse_provider(&provider)?,
                name,
                api_key,
                no_discover,
            )?;
        }
        Command::Import { provider, name } => {
            no_json(cli.json)?;
            swap::import(&dirs, parse_provider(&provider)?, &name)?;
        }
        Command::List { provider } => {
            ops::list(&dirs, opt_provider(provider.as_deref())?, cli.json)?;
        }
        Command::Switch {
            provider,
            name,
            strict,
        } => {
            no_json(cli.json)?;
            swap::switch(&dirs, parse_provider(&provider)?, &name, strict)?;
        }
        Command::Active { provider } => {
            ops::active(&dirs, opt_provider(provider.as_deref())?, cli.json)?;
        }
        Command::Usage {
            provider,
            name,
            all,
        } => {
            usage::run(
                &dirs,
                &config,
                opt_provider(provider.as_deref())?,
                name,
                all,
                cli.json,
            )?;
        }
        Command::Materialize {
            provider,
            name,
            dir,
            harness,
        } => {
            isolate::materialize(
                &dirs,
                parse_provider(&provider)?,
                &name,
                harness.as_deref(),
                &dir,
                cli.json,
            )?;
        }
        Command::Collect {
            provider,
            name,
            dir,
            harness,
        } => {
            no_json(cli.json)?;
            isolate::collect(
                &dirs,
                parse_provider(&provider)?,
                &name,
                harness.as_deref(),
                &dir,
            )?;
        }
        Command::Sync {
            provider,
            name,
            dir,
            from,
            locked,
        } => {
            no_json(cli.json)?;
            sync::sync(
                &dirs,
                parse_provider(&provider)?,
                &name,
                &dir,
                from.as_deref(),
                locked,
            )?;
        }
        Command::Models {
            provider,
            name,
            add,
            remove,
            set,
            clear,
            discover,
        } => {
            if discover {
                ops::discover_models(&dirs, parse_provider(&provider)?, &name, cli.json)?;
            } else {
                if !add.is_empty() || !remove.is_empty() || !set.is_empty() || clear {
                    no_json(cli.json)?;
                }
                ops::models(
                    &dirs,
                    parse_provider(&provider)?,
                    &name,
                    &ops::ModelEdit {
                        add,
                        remove,
                        set,
                        clear,
                    },
                    cli.json,
                )?;
            }
        }
        Command::Harnesses {
            provider,
            name,
            set,
            clear,
        } => {
            if !set.is_empty() || clear {
                no_json(cli.json)?;
            }
            ops::harnesses(
                &dirs,
                parse_provider(&provider)?,
                &name,
                &set,
                clear,
                cli.json,
            )?;
        }
        Command::Remove { provider, name } => {
            no_json(cli.json)?;
            ops::remove(&dirs, parse_provider(&provider)?, &name)?;
        }
        Command::Rename { provider, old, new } => {
            no_json(cli.json)?;
            ops::rename(&dirs, parse_provider(&provider)?, &old, &new)?;
        }
    }
    Ok(0)
}

fn opt_provider(s: Option<&str>) -> Result<Option<provider::ProviderId>> {
    s.map(parse_provider).transpose()
}

fn no_json(json: bool) -> Result<()> {
    if json {
        anyhow::bail!("--json is not supported for this command");
    }
    Ok(())
}
