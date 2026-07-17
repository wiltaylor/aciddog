mod cli;
mod client;
mod config;
mod daemon;
mod dirs;
mod model;
mod providers;
mod rc;
mod socket;
mod store;
mod token;

use anyhow::Result;
use clap::Parser;

fn main() {
    if let Err(error) = run() {
        eprintln!("aciddog-env: error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = cli::Cli::parse();
    let dirs = dirs::Dirs::resolve();
    match cli.command {
        cli::Command::Daemon => daemon::run(dirs),
        cli::Command::Admin { method, params } => {
            client::print_call(&dirs, true, &method, params.as_deref())
        }
        cli::Command::Templates { json } => client::templates(&dirs, json),
        cli::Command::Create {
            template,
            spec,
            name,
            wait,
        } => client::create(
            &dirs,
            template.as_deref(),
            spec.as_deref(),
            name.as_deref(),
            wait,
        ),
        cli::Command::List { json } => client::list(&dirs, json),
        cli::Command::Status { env } => client::status(&dirs, &env),
        cli::Command::Destroy { env } => client::destroy(&dirs, &env),
    }
}
