use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "aicore",
    version,
    about = "AI agent harness runner and core package manager"
)]
pub struct Cli {
    /// Path to config file (default: ~/.config/aicore/config.wcl)
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run a harness inside a PTY with the AiCore socket API attached
    Run {
        /// Harness to run: claude | codex | copilot | opencode | pi | omp
        harness: String,
        /// Arguments passed through to the harness binary
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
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
    /// List running AiCore sessions
    Sessions,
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

    /// Install, update or list the harness CLIs themselves
    #[command(subcommand)]
    Harness(HarnessCmd),

    /// Run, check or get editor support for wscript automation/handler scripts
    #[command(subcommand)]
    Script(ScriptCmd),

    /// Manage package repositories
    #[command(subcommand)]
    Repo(RepoCmd),
    /// Search packages across repositories
    Search { term: String },
    /// Show package details and per-harness deploy summary
    Info { package: String },
    /// List installed packages (or available with --available)
    List {
        #[arg(long)]
        available: bool,
    },
    /// Install a package (and deploy it unless --no-deploy)
    Install {
        /// Package name, optionally repo-qualified and versioned: [repo/]name[@tag]
        package: String,
        #[arg(long, value_parser = ["user", "project"], default_value = "user")]
        scope: String,
        /// Restrict to specific harnesses
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        #[arg(long)]
        no_deploy: bool,
    },
    /// Remove a package (undeploy + drop from store and lockfile)
    Remove {
        package: String,
        /// Leave deployed files in place
        #[arg(long)]
        keep_files: bool,
    },
    /// Update installed packages to the newest matching versions
    Update {
        packages: Vec<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Deploy installed packages into harnesses
    Deploy {
        packages: Vec<String>,
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        #[arg(long, value_parser = ["user", "project"], default_value = "user")]
        scope: String,
        #[arg(long)]
        dry_run: bool,
        /// Treat skipped (unsupported) components as errors
        #[arg(long)]
        strict: bool,
        /// Overwrite files/settings the user has edited since deploy
        #[arg(long)]
        force: bool,
    },
    /// Undeploy packages from harnesses
    Undeploy {
        packages: Vec<String>,
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        #[arg(long)]
        force: bool,
    },
    /// Manage profiles (named sets of packages)
    #[command(subcommand)]
    Profile(ProfileCmd),
    /// Check environment health: harnesses, git, deploy drift
    Doctor {
        /// Print the capability matrix
        #[arg(long)]
        matrix: bool,
    },
    /// Package authoring helpers
    #[command(subcommand)]
    Package(PackageCmd),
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
    /// Type-check a script against the aicore API without running it
    Check {
        /// Path to the .wscript file
        file: PathBuf,
        /// Check as a harness handler (launch helpers + fs available)
        #[arg(long)]
        handler: bool,
    },
    /// Write aicore.wscripti (+ wscript.toml) for LSP/wscript-check support
    Interface {
        /// Directory to write into
        #[arg(long, default_value = ".")]
        out: PathBuf,
    },
}

#[derive(Subcommand, Debug)]
pub enum HarnessCmd {
    /// Install a harness CLI (claude, codex, copilot, opencode, pi, omp)
    Install {
        harness: String,
        /// Print the command without running it
        #[arg(long)]
        dry_run: bool,
    },
    /// Update harness CLIs (default: every detected harness)
    Update {
        harnesses: Vec<String>,
        /// Print the commands without running them
        #[arg(long)]
        dry_run: bool,
    },
    /// List harnesses with detection status and versions
    List,
}

#[derive(Subcommand, Debug)]
pub enum RepoCmd {
    /// Add a git-hosted package repository
    Add {
        url: String,
        #[arg(long)]
        name: Option<String>,
    },
    /// Remove a repository
    Remove { name: String },
    /// List configured repositories
    List,
    /// Fetch latest manifests for all repositories
    Refresh,
}

#[derive(Subcommand, Debug)]
pub enum ProfileCmd {
    /// List profiles
    List,
    /// Show a profile's packages and targets
    Show { name: String },
    /// Install + deploy every package in the profile
    Apply {
        name: String,
        #[arg(long, value_parser = ["user", "project"])]
        scope: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
    /// Undeploy the profile's packages (unless still required elsewhere)
    Remove { name: String },
}

#[derive(Subcommand, Debug)]
pub enum PackageCmd {
    /// Scaffold a new package directory
    New { name: String },
    /// Validate a package manifest and referenced files
    Lint {
        #[arg(default_value = ".")]
        path: PathBuf,
    },
}
