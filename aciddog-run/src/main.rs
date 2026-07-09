mod cli;
mod config;
mod dirs;
mod hookclient;
mod runner;

use anyhow::Result;
use clap::Parser;

use crate::cli::{Cli, Command};

fn main() {
    let cli = Cli::parse();
    let exit = match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("aciddog-run: error: {err:#}");
            1
        }
    };
    std::process::exit(exit);
}

fn run(cli: Cli) -> Result<i32> {
    let dirs = dirs::Dirs::resolve();
    let config = config::Config::load(cli.config.as_deref(), &dirs)?;

    match cli.command {
        Command::Run { harness, args } => runner::run_session(&harness, &args, &config, &dirs),
        Command::Rpc {
            session,
            method,
            params,
            follow,
        } => {
            runner::client::rpc(&dirs, session, &method, params.as_deref(), follow)?;
            Ok(0)
        }
        Command::Sessions => {
            runner::client::list_sessions(&dirs)?;
            Ok(0)
        }
        Command::Integrate { harness, remove } => {
            runner::integrate::integrate(&harness, remove, &dirs)?;
            Ok(0)
        }
        Command::Hook { harness, event } => Ok(hookclient::run(&harness, &event)),
        Command::Script(cmd) => match cmd {
            cli::ScriptCmd::Run { file, session } => {
                runner::script::runcmd::run(&dirs, session, &file)
            }
            cli::ScriptCmd::Check { file, handler } => {
                runner::script::runcmd::check(&file, handler)
            }
            cli::ScriptCmd::Interface { out } => {
                runner::script::runcmd::write_interface(&out)?;
                Ok(0)
            }
        },
    }
}
