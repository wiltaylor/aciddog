mod cli;
mod config;
mod dirs;
mod login;
mod ops;
mod provider;
mod providers;
mod store;
mod swap;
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
        } => {
            no_json(cli.json)?;
            login::login(&dirs, &config, parse_provider(&provider)?, name, api_key)?;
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
        Command::Usage { provider, name } => {
            usage::run(
                &dirs,
                &config,
                opt_provider(provider.as_deref())?,
                name,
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
