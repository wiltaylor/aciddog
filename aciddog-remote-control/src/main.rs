mod cli;
mod crypto;
mod daemon;
mod dirs;
mod endpoint;
mod local;
mod model;
mod protocol;
mod pty;
mod store;
mod vnc;

use anyhow::Result;
use clap::Parser;

fn main() {
    let result = run();
    if let Err(error) = result {
        eprintln!("aciddog-remote-control: error: {error:#}");
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let cli = cli::Cli::parse();
    let dirs = dirs::Dirs::resolve();
    match cli.command {
        cli::Command::Daemon(args) => daemon::run(dirs, args),
        cli::Command::Endpoint(command) => endpoint::run(dirs, command),
        cli::Command::Admin { method, params } => {
            local::print_call(&dirs, true, &method, params.as_deref())
        }
        cli::Command::Machines { json } => local::machines(&dirs, json),
        cli::Command::Exec {
            machine,
            elevated,
            command,
        } => local::exec(&dirs, &machine, elevated, &command.join(" ")),
        cli::Command::Shell(command) => local::shell_command(&dirs, command),
        cli::Command::Vnc(command) => local::vnc_command(&dirs, command),
    }
}
