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
                    harnesses::install(&harness, &config, dry_run)?
                }
                HarnessCmd::Update {
                    harnesses: names,
                    dry_run,
                } => harnesses::update(&names, &config, &dirs, dry_run)?,
                HarnessCmd::List => harnesses::list(&dirs)?,
            }
            Ok(0)
        }
        cmd => {
            pkg::dispatch(cmd, &dirs)?;
            Ok(0)
        }
    }
}
