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

/// `Run` carries every launch flag and so dwarfs the other variants. Boxing it
/// would only hide the size behind an allocation: one `Cli` is parsed and
/// matched once per process, never stored or passed around in bulk.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run a harness inside a PTY with the aciddog-run socket API attached
    ///
    /// All flags must precede the harness positional — anything after it is
    /// passed through to the harness binary.
    Run {
        /// Harness to run: claude | codex | copilot | pi | omp
        harness: String,
        /// Run under this aciddog-subman account, as `name` or
        /// `provider/name` (pi/omp support several providers — qualify when
        /// ambiguous). Claude/Codex/pi/omp: isolated per-account credentials
        /// shared by sessions on the same account, with cross-harness token
        /// sync; Copilot: switches the global active account first
        #[arg(long)]
        subscription: Option<String>,
        /// Register this session as an agent in aciddog-task under this name
        #[arg(long)]
        task_agent: Option<String>,
        /// Register this session as the *existing* aciddog-task agent with
        /// this id (reconnect identity, e.g. a mail worker on a definition's
        /// mailbox). The only way to claim an identity: the
        /// ACIDDOG_TASK_AGENT/_TASK a session exports for its harness are
        /// output only and are never read back as an identity
        #[arg(long)]
        task_agent_id: Option<String>,
        /// Don't attach; print {"pid":…,"socket":…,"harness":…} JSON on
        /// stdout once the session is ready and exit
        #[arg(long)]
        detach: bool,
        /// Tag this session with a workspace agent-definition name
        /// (recorded in the registry and session.info)
        #[arg(long)]
        agent_name: Option<String>,
        /// Resume this harness-native session id instead of starting fresh
        /// (claude --resume, codex resume, copilot/pi --session-id,
        /// omp --resume; user-passed session flags win)
        #[arg(long)]
        resume_session: Option<String>,
        /// Model to run; the harness handler maps it to the harness's flag
        #[arg(long, allow_hyphen_values = true)]
        model: Option<String>,
        /// Initial interactive prompt; the harness handler maps it to the
        /// harness's flag or positional
        #[arg(long, allow_hyphen_values = true)]
        prompt: Option<String>,
        /// System instructions for this session, composed with any harness
        /// default according to --system-prompt-mode
        #[arg(long, allow_hyphen_values = true)]
        system_prompt: Option<String>,
        /// Append to the effective default, or replace the built-in/default
        /// system prompt entirely
        #[arg(long, value_enum, default_value = "append")]
        system_prompt_mode: crate::system_prompt::SystemPromptMode,
        /// Disable a harness tool (repeatable); ids from
        /// `aciddog-pkg harness tools`, mapped per harness by the handler
        #[arg(long = "disable-tool")]
        disable_tool: Vec<String>,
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
        /// Harness: codex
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

    /// Discover harness facts by driving a throwaway headless session
    #[command(subcommand)]
    Discover(DiscoverCmd),
}

#[derive(Subcommand, Debug)]
pub enum DiscoverCmd {
    /// Open the harness's /model picker and print the models it offers
    Models {
        /// Harness with a built-in scrape script: claude | codex | copilot
        /// (or any harness with a <config>/discover/<name>.wscript)
        harness: String,
        /// Run under this aciddog-subman account (claude/codex: isolated
        /// credentials; not valid for copilot — switch globally first)
        #[arg(long)]
        subscription: Option<String>,
        /// Print {"harness","models":[…]} instead of one id per line
        #[arg(long)]
        json: bool,
    },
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
