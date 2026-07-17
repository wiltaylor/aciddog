use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "aciddog-env",
    version,
    about = "Ephemeral environments (docker + vmlab) for aciddog agents"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run the env daemon.
    Daemon,
    /// Call an administrator JSON-RPC method (for setup and diagnostics).
    Admin {
        method: String,
        /// JSON object, default {}.
        params: Option<String>,
    },
    /// List the environment templates granted to this agent.
    Templates {
        #[arg(long)]
        json: bool,
    },
    /// Create an environment from a granted template (or an arbitrary spec).
    Create {
        /// Template name; omit when passing --spec.
        template: Option<String>,
        /// Arbitrary spec JSON (requires the arbitrary grant).
        #[arg(long)]
        spec: Option<String>,
        /// Environment name (kebab-case slug).
        #[arg(long)]
        name: Option<String>,
        /// Wait until the environment is ready (or errors).
        #[arg(long)]
        wait: bool,
    },
    /// List this agent's live environments.
    List {
        #[arg(long)]
        json: bool,
    },
    /// Show one environment (including the machine to shell into).
    Status { env: String },
    /// Destroy an environment.
    Destroy { env: String },
}
