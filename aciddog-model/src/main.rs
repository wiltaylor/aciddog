mod cache;
mod cli;
mod client;
mod compose;
mod config;
mod creds;
mod daemon;
mod dirs;
mod exec;
mod hf;
mod import;
mod model;
mod oci;
mod probe;
mod pull;
mod rc;
mod socket;
mod store;
mod token;
mod transfer;

use anyhow::Result;
use clap::Parser;

fn main() {
    if let Err(error) = run() {
        eprintln!("aciddog-model: error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = cli::Cli::parse();
    let dirs = dirs::Dirs::resolve();
    match cli.command {
        cli::Command::Daemon => daemon::run(dirs),
        cli::Command::Admin { method, params } => {
            client::print_call(&dirs, &method, params.as_deref())
        }
    }
}
