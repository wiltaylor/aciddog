use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "aciddog-run",
    version,
    about = "AI agent harness runner with a Unix-socket JSON-RPC automation API"
)]
pub struct Cli {
    /// Path to config file (default: ~/.config/aciddog-run/config.wcl)
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run a harness inside a PTY with the aciddog-run socket API attached
    ///
    /// All flags must precede the harness positional — anything after it is
    /// passed through to the harness binary.
    Run {
        /// Harness to run: claude | codex | copilot | opencode | pi | omp
        harness: String,
        /// Switch to this aciddog-subman account before launching
        /// (claude/codex/copilot only)
        #[arg(long)]
        subscription: Option<String>,
        /// Register this session as an agent in aciddog-task under this name
        #[arg(long)]
        task_agent: Option<String>,
        /// Don't attach; print {"pid":…,"socket":…,"harness":…} JSON on
        /// stdout once the session is ready and exit
        #[arg(long)]
        detach: bool,
        /// Tag this session with a workspace agent-definition name
        /// (recorded in the registry and session.info)
        #[arg(long)]
        agent_name: Option<String>,
        /// Model to run; the harness handler maps it to the harness's flag
        #[arg(long, allow_hyphen_values = true)]
        model: Option<String>,
        /// Initial interactive prompt; the harness handler maps it to the
        /// harness's flag or positional
        #[arg(long, allow_hyphen_values = true)]
        prompt: Option<String>,
        /// Arguments passed through to the harness binary
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Attach this terminal to a running harness session
    Attach {
        /// Session pid (default: session in current directory, else newest)
        #[arg(long)]
        session: Option<u32>,
    },
    /// Call a JSON-RPC method on a running session
    Rpc {
        /// Session pid (default: session in current directory, else newest)
        #[arg(long)]
        session: Option<u32>,
        /// Method name, e.g. screen.get
        method: String,
        /// Params as JSON (default: {})
        params: Option<String>,
        /// Keep the connection open and print notifications (for state.subscribe)
        #[arg(long)]
        follow: bool,
    },
    /// List running aciddog-run sessions
    Sessions {
        /// Emit machine-readable JSON
        #[arg(long)]
        json: bool,
    },
    /// Stop a running session: SIGTERM the daemon, escalate to SIGKILL
    Stop {
        /// Session pid (default: session in current directory, else newest)
        #[arg(long)]
        session: Option<u32>,
        /// How long to wait for a clean exit before SIGKILL
        #[arg(long, default_value_t = 10_000)]
        timeout_ms: u64,
    },
    /// Install or remove persistent state-reporting integration for a harness
    Integrate {
        /// Harness: codex | opencode
        harness: String,
        #[arg(long)]
        remove: bool,
    },
    /// Internal: hook client invoked by harness hooks (reads JSON on stdin)
    #[command(name = "_hook", hide = true)]
    Hook { harness: String, event: String },

    /// Run, check or get editor support for wscript automation/handler scripts
    #[command(subcommand)]
    Script(ScriptCmd),
}

#[derive(Subcommand, Debug)]
pub enum ScriptCmd {
    /// Run an automation script against a live session (entry: fn main())
    Run {
        /// Path to the .wscript file
        file: PathBuf,
        /// Session pid (default: session in current directory, else newest)
        #[arg(long)]
        session: Option<u32>,
    },
    /// Type-check a script against the aciddog-run API without running it
    Check {
        /// Path to the .wscript file
        file: PathBuf,
        /// Check as a harness handler (launch helpers + fs available)
        #[arg(long)]
        handler: bool,
    },
    /// Write aciddog-run.wscripti (+ wscript.toml) for LSP/wscript-check support
    Interface {
        /// Directory to write into
        #[arg(long, default_value = ".")]
        out: PathBuf,
    },
}
