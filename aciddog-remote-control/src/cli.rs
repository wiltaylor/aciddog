use clap::{Args, Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "aciddog-remote-control",
    version,
    about = "Capability-scoped remote shells"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run the container-side remote-control daemon.
    Daemon(DaemonArgs),
    /// Run, configure, or inspect a native remote endpoint.
    #[command(subcommand)]
    Endpoint(EndpointCommand),
    /// Call an administrator JSON-RPC method (for setup and diagnostics).
    Admin {
        method: String,
        /// JSON object, default {}.
        params: Option<String>,
    },
    /// List only machines granted to this agent.
    Machines {
        #[arg(long)]
        json: bool,
    },
    /// Run a command in a temporary remote PTY.
    Exec {
        machine: String,
        #[arg(long)]
        elevated: bool,
        #[arg(required = true, trailing_var_arg = true)]
        command: Vec<String>,
    },
    /// Manage persistent remote PTY shells.
    #[command(subcommand)]
    Shell(ShellCommand),
}

#[derive(Args, Debug, Clone)]
pub struct DaemonArgs {
    /// Native endpoints connect here. The web bridge proxies its public WS route here.
    #[arg(
        long,
        env = "ACIDDOG_REMOTE_NATIVE_LISTEN",
        default_value = "127.0.0.1:8791"
    )]
    pub native_listen: String,
    /// URL embedded in pairing codes.
    #[arg(
        long,
        env = "ACIDDOG_REMOTE_PUBLIC_URL",
        default_value = "ws://127.0.0.1:8791"
    )]
    pub public_url: String,
}

#[derive(Subcommand, Debug)]
pub enum EndpointCommand {
    /// Pair with a daemon, save its identity, and keep reconnecting.
    Pair {
        code: String,
        #[arg(long)]
        name: String,
    },
    /// Connect to the previously paired daemon.
    Connect {
        #[arg(long)]
        url: Option<String>,
        /// Serve only elevated shells. On Windows, run this process with UAC approval.
        #[arg(long)]
        elevation_helper: bool,
    },
    /// Listen for an outbound daemon connection.
    Listen {
        #[arg(long, default_value = "0.0.0.0:8791")]
        addr: String,
        /// Serve only elevated shells. On Windows, run this process with UAC approval.
        #[arg(long)]
        elevation_helper: bool,
    },
    /// Print the endpoint public key and daemon configuration.
    Info,
}

#[derive(Subcommand, Debug)]
pub enum ShellCommand {
    Open {
        machine: String,
        #[arg(long)]
        elevated: bool,
        #[arg(long, default_value_t = 120)]
        cols: u16,
        #[arg(long, default_value_t = 40)]
        rows: u16,
    },
    Exec {
        shell: String,
        #[arg(required = true, trailing_var_arg = true)]
        command: Vec<String>,
    },
    Send {
        shell: String,
        data: String,
        /// Send raw input; requires the grant's interactive permission.
        #[arg(long)]
        raw: bool,
    },
    Read {
        shell: String,
        #[arg(long, default_value_t = 0)]
        cursor: u64,
    },
    Resize {
        shell: String,
        cols: u16,
        rows: u16,
    },
    Attach {
        shell: String,
    },
    Close {
        shell: String,
    },
}
