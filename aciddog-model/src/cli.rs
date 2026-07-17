use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "aciddog-model",
    version,
    about = "Local AI model management (targets, OCI weight pulls, docker-compose runners)"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run the model daemon.
    Daemon,
    /// Call an administrator JSON-RPC method (for setup and diagnostics).
    Admin {
        method: String,
        /// JSON object, default {}.
        params: Option<String>,
    },
}
