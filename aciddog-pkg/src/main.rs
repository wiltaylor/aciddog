mod cli;
mod config;
mod dirs;
mod harnesses;
mod pkg;

use anyhow::Result;
use clap::Parser;

use crate::cli::{Cli, Command, HarnessCmd};

fn main() {
    let cli = Cli::parse();
    let exit = match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("aciddog-pkg: error: {err:#}");
            1
        }
    };
    std::process::exit(exit);
}

fn run(cli: Cli) -> Result<i32> {
    let dirs = dirs::Dirs::resolve();
    let config = config::Config::load(cli.config.as_deref(), &dirs)?;

    match cli.command {
        Command::Harness(cmd) => {
            match cmd {
                HarnessCmd::Install { harness, dry_run } => {
                    no_json(cli.json)?;
                    harnesses::install(&harness, &config, dry_run)?
                }
                HarnessCmd::Update {
                    harnesses: names,
                    dry_run,
                } => {
                    no_json(cli.json)?;
                    harnesses::update(&names, &config, &dirs, dry_run)?
                }
                HarnessCmd::List => harnesses::list(&dirs, cli.json)?,
                HarnessCmd::Tools => harnesses::tools(cli.json)?,
            }
            Ok(0)
        }
        cmd => {
            pkg::dispatch(cmd, &dirs, cli.json)?;
            Ok(0)
        }
    }
}

fn no_json(json: bool) -> Result<()> {
    if json {
        anyhow::bail!("--json is not supported for this command");
    }
    Ok(())
}
