use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "aciddog-memory",
    version,
    about = "Capability-scoped graph memory and hybrid search for aciddog agents"
)]
pub struct Cli {
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run the memory daemon in the foreground.
    Daemon,
    /// Install and control the Linux user service.
    #[command(subcommand)]
    Service(ServiceCmd),
    /// Manage vault databases (administrator only).
    #[command(subcommand)]
    Vault(VaultCmd),
    /// Manage agent session capabilities (administrator only).
    #[command(subcommand)]
    Session(SessionCmd),
    /// Inspect or download the local embedding model.
    #[command(subcommand)]
    Model(ModelCmd),
    /// List vaults accessible to the current agent.
    Access,
    /// Manage memory nodes.
    #[command(subcommand)]
    Memory(MemoryCmd),
    /// Manage typed directed links.
    #[command(subcommand)]
    Link(LinkCmd),
    /// Traverse links from a named memory.
    Traverse {
        vault: String,
        name: String,
        #[arg(long, default_value = "both")]
        direction: String,
        #[arg(long, default_value_t = 1)]
        depth: usize,
    },
    /// Hybrid lexical and semantic search across accessible vaults.
    Search {
        query: String,
        #[arg(long)]
        vault: Option<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Call a raw daemon RPC method.
    Rpc {
        method: String,
        params: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ServiceCmd {
    Install,
    Uninstall,
    Start,
    Stop,
    Status,
}

#[derive(Subcommand, Debug)]
pub enum ModelCmd {
    Status,
    Download,
}

#[derive(Subcommand, Debug)]
pub enum VaultCmd {
    Create {
        name: String,
        #[arg(long, default_value = "global")]
        scope: String,
        #[arg(long)]
        workspace: Option<String>,
        #[arg(long)]
        path: Option<PathBuf>,
    },
    List,
    Remove {
        vault: String,
        #[arg(long)]
        workspace: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum SessionCmd {
    Issue {
        agent: String,
        workspace: String,
        #[arg(long = "grant", value_name = "VAULT=read|write")]
        grants: Vec<String>,
        #[arg(long, default_value_t = 86400)]
        ttl_secs: i64,
    },
    Revoke {
        token: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum MemoryCmd {
    Add {
        vault: String,
        name: String,
        #[arg(long, conflicts_with = "file")]
        content: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    Get {
        vault: String,
        name: String,
    },
    List {
        vault: String,
    },
    Edit {
        vault: String,
        name: String,
        #[arg(long)]
        new_name: Option<String>,
        #[arg(long, conflicts_with = "file")]
        content: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    Rm {
        vault: String,
        name: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum LinkCmd {
    Add {
        vault: String,
        source: String,
        relation: String,
        target: String,
    },
    Rm {
        vault: String,
        source: String,
        relation: String,
        target: String,
    },
    List {
        vault: String,
        node: String,
        #[arg(long, default_value = "both")]
        direction: String,
    },
}
