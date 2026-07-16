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
        /// Skip the automatic post-login model discovery
        #[arg(long)]
        no_discover: bool,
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
        /// Every stored account, not just the active ones (parked accounts
        /// read their snapshot tokens, which may be stale)
        #[arg(long, conflicts_with = "name")]
        all: bool,
    },
    /// Materialize an account's credentials into a private config workspace
    /// (claude/openai only); prints the environment variable pointing at it
    Materialize {
        provider: String,
        name: String,
        /// The session dir to create (must not already contain files).
        /// With --harness, the shared workspace holding per-harness subtrees.
        #[arg(long)]
        dir: PathBuf,
        /// Build the `<dir>/<harness>/` subtree for this harness instead of
        /// the legacy root layout
        #[arg(long)]
        harness: Option<String>,
    },
    /// Copy refreshed credentials back from a session dir into the store
    /// (and the live home copy when the account is the active one)
    Collect {
        provider: String,
        name: String,
        /// The session dir a previous `materialize` created
        #[arg(long)]
        dir: PathBuf,
        /// Collect from the `<dir>/<harness>/` subtree
        #[arg(long)]
        harness: Option<String>,
    },
    /// Fan the freshest OAuth token out across a shared credential
    /// workspace's harness subtrees, the account snapshot, and (when the
    /// account is active) the live home copies. Idempotent.
    Sync {
        provider: String,
        name: String,
        /// The shared workspace holding per-harness subtrees
        #[arg(long)]
        dir: PathBuf,
        /// The harness whose credential change triggered this sync
        /// (tie-break preference only)
        #[arg(long)]
        from: Option<String>,
        /// Internal: the caller (aciddog-run) already holds the runtime
        /// workspace flock — do not take it here (it is not reentrant
        /// across processes and would deadlock)
        #[arg(long)]
        locked: bool,
    },
    /// Show or edit an account's model list (no flags = show; --json ok)
    Models {
        provider: String,
        name: String,
        /// Add a model to the list (repeatable)
        #[arg(long)]
        add: Vec<String>,
        /// Remove a model from the list (repeatable)
        #[arg(long)]
        remove: Vec<String>,
        /// Replace the whole list (repeatable)
        #[arg(long, conflicts_with_all = ["add", "remove", "clear"])]
        set: Vec<String>,
        /// Reset to the provider's default models
        #[arg(long, conflicts_with_all = ["add", "remove"])]
        clear: bool,
        /// Replace the list with models scraped from the harness's /model
        /// picker (spawns a headless session via aciddog-run)
        #[arg(long, conflicts_with_all = ["add", "remove", "set", "clear"])]
        discover: bool,
    },
    /// Show or set the harnesses an account is enabled for (no flags =
    /// show; the provider's home harness, when it has one, is always kept)
    Harnesses {
        provider: String,
        name: String,
        /// Replace the enabled-harness list (repeatable)
        #[arg(long)]
        set: Vec<String>,
        /// Reset to the default (home harness only; zai: none)
        #[arg(long, conflicts_with = "set")]
        clear: bool,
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
