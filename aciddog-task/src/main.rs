mod cli;
mod client;
mod cmds;
mod config;
mod daemon;
mod dirs;
mod model;

use anyhow::Result;
use clap::Parser;

use crate::cli::{Cli, Command};

fn main() {
    let cli = Cli::parse();
    let exit = match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("aciddog-task: error: {err:#}");
            1
        }
    };
    std::process::exit(exit);
}

fn run(cli: Cli) -> Result<i32> {
    let dirs = dirs::Dirs::resolve();
    match cli.command {
        Command::Daemon => {
            let config = config::Config::load(cli.config.as_deref(), &dirs)?;
            daemon::run(config, dirs)
        }
        _ => cmds::run(cli, &dirs),
    }
}
