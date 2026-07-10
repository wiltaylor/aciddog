use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "aciddog-subman",
    version,
    about = "AI subscription manager: multiple accounts per provider, credential switching, usage"
)]
pub struct Cli {
    /// Path to config file (default: ~/.config/aciddog-subman/config.wcl)
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Emit machine-readable JSON (read commands only: list, active, usage)
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Authenticate a new account via the harness's own login flow
    /// (zai: store an API key instead)
    Login {
        /// Provider: claude | copilot | openai | zai
        provider: String,
        /// Account name (default: "default")
        #[arg(long)]
        name: Option<String>,
        /// API key for keyless providers (zai); "-" reads it from stdin
        #[arg(long)]
        api_key: Option<String>,
    },
    /// Adopt the current live harness login as a named account
    Import { provider: String, name: String },
    /// List accounts (all providers, or one)
    List { provider: Option<String> },
    /// Make an account the active one (swaps credential files in place)
    Switch {
        provider: String,
        name: String,
        /// Fail instead of warning when a live harness session could race the swap
        #[arg(long)]
        strict: bool,
    },
    /// Show the active account per provider
    Active { provider: Option<String> },
    /// Show usage remaining (default: the active account per provider)
    Usage {
        provider: Option<String>,
        /// A specific account instead of the active one (requires a provider)
        #[arg(long)]
        name: Option<String>,
    },
    /// Delete an account's stored snapshot
    Remove { provider: String, name: String },
    /// Rename an account
    Rename {
        provider: String,
        old: String,
        new: String,
    },
}
