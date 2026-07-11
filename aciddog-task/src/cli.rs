use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "aciddog-task",
    version,
    about = "Agent task manager: kanban board, mailboxes and ephemeral agents"
)]
pub struct Cli {
    /// Path to config file (default: ~/.config/aciddog-task/config.wcl)
    #[arg(long, global = true)]
    pub config: Option<PathBuf>,

    /// Print machine-readable JSON instead of human output
    #[arg(long, global = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Run the task daemon in the foreground
    Daemon,
    /// Show daemon info (version, pid, data dir, seq)
    Info,
    /// Manage agent registrations
    #[command(subcommand)]
    Agent(AgentCmd),
    /// Manage ephemeral agent templates
    #[command(subcommand)]
    Template(TemplateCmd),
    /// Manage kanban columns and transition rules
    #[command(subcommand)]
    Column(ColumnCmd),
    /// Show the kanban board (columns × tasks)
    Board,
    /// Manage tasks
    #[command(subcommand)]
    Task(TaskCmd),
    /// Send, read and acknowledge mailbox messages
    #[command(subcommand)]
    Mail(MailCmd),
    /// Print the agent identity from the environment
    Whoami,
    /// Subscribe to daemon change events and stream them
    Watch {
        /// Resume from this sequence number
        #[arg(long)]
        since: Option<u64>,
    },
    /// Call a raw JSON-RPC method on the daemon (escape hatch)
    Rpc {
        /// Method name, e.g. board.get
        method: String,
        /// Params as JSON (default: {})
        params: Option<String>,
        /// Keep the connection open and print notifications (for subscribe)
        #[arg(long)]
        follow: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum AgentCmd {
    /// Register (or re-announce) a persistent agent
    Register {
        /// Agent name (lowercase kebab-case)
        name: String,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        cwd: Option<String>,
    },
    /// Mark an agent offline (persistent) or tear it down (ephemeral)
    Deregister {
        /// Agent id or name
        agent: String,
    },
    /// List registered agents
    List,
    /// Delete a persistent agent registration
    Remove {
        /// Agent id or name
        agent: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum TemplateCmd {
    /// Create an ephemeral agent template
    Add {
        /// Template name (lowercase kebab-case)
        name: String,
        /// Harness to run (claude | codex | copilot | opencode | pi | omp)
        #[arg(long)]
        harness: String,
        /// Working directory for spawned sessions
        #[arg(long)]
        cwd: String,
        /// Extra argument passed to the harness (repeatable)
        #[arg(long = "arg")]
        args: Vec<String>,
        /// Extra environment variable KEY=VALUE (repeatable)
        #[arg(long = "env")]
        env: Vec<String>,
        /// Message delivered to the agent's mailbox on spawn
        #[arg(long)]
        boot_message: Option<String>,
        /// Respawn once if the agent crashes mid-task
        #[arg(long)]
        restart_on_crash: bool,
    },
    /// List templates
    List,
    /// Show one template
    Show {
        /// Template id or name
        template: String,
    },
    /// Edit template fields
    Edit {
        /// Template id or name
        template: String,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        cwd: Option<String>,
        /// Replace the argument list (repeatable)
        #[arg(long = "arg")]
        args: Option<Vec<String>>,
        /// Replace the env list KEY=VALUE (repeatable)
        #[arg(long = "env")]
        env: Option<Vec<String>>,
        #[arg(long)]
        boot_message: Option<String>,
        #[arg(long)]
        restart_on_crash: Option<bool>,
    },
    /// Delete a template
    Rm {
        /// Template id or name
        template: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum ColumnCmd {
    /// List columns in board order
    List,
    /// Add a column
    Add {
        /// Column name
        name: String,
        /// Place after this column (id or name); default: end of board
        #[arg(long)]
        after: Option<String>,
        /// Entering this column completes the task (tears down ephemeral agents)
        #[arg(long)]
        terminal: bool,
    },
    /// Remove a column (must be empty)
    Rm {
        /// Column id or name
        column: String,
    },
    /// Rename a column
    Rename {
        /// Column id or name
        column: String,
        new_name: String,
    },
    /// Replace which columns tasks may move to from a column
    Allow {
        /// Source column (id or name)
        from: String,
        /// Destination columns (ids or names); empty = no moves out
        to: Vec<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum TaskCmd {
    /// Create a task
    Add {
        title: String,
        #[arg(long)]
        desc: Option<String>,
        /// Parent task id (makes this a subtask)
        #[arg(long)]
        parent: Option<String>,
        /// Column (id or name); default: first column
        #[arg(long)]
        column: Option<String>,
    },
    /// Show a task with worklog and subtasks
    Show { id: String },
    /// List tasks
    List {
        /// Filter by column (id or name)
        #[arg(long)]
        column: Option<String>,
        /// Filter by assignee (agent id or name)
        #[arg(long)]
        assignee: Option<String>,
        /// Only tasks assigned to me (from ACIDDOG_TASK_AGENT)
        #[arg(long)]
        mine: bool,
        /// Filter by parent task id
        #[arg(long)]
        parent: Option<String>,
    },
    /// Edit title/description
    Edit {
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        desc: Option<String>,
    },
    /// Delete a task
    Rm {
        id: String,
        /// Also delete subtasks
        #[arg(long)]
        recurse: bool,
    },
    /// Move a task to another column (transition rules apply)
    Move {
        id: String,
        /// Destination column (id or name)
        to: String,
    },
    /// Assign a task to an agent or spawn an ephemeral agent from a template
    Assign {
        id: String,
        /// Agent (id or name)
        #[arg(long, conflicts_with = "template")]
        agent: Option<String>,
        /// Template (id or name) — spawns an ephemeral agent for this task
        #[arg(long)]
        template: Option<String>,
    },
    /// Unassign a task (tears down an ephemeral assignee)
    Unassign { id: String },
    /// Move a task to the terminal column (complete it)
    Done { id: String },
    /// Append a worklog entry
    Log { id: String, text: String },
}

#[derive(Subcommand, Debug)]
pub enum MailCmd {
    /// Send a message to `user` or an agent (id or name)
    Send {
        /// Recipient: `user` or an agent id/name
        to: String,
        body: String,
        /// Task this message relates to
        #[arg(long)]
        task: Option<String>,
    },
    /// Read a mailbox (defaults to your own: agent identity, else `user`)
    Inbox {
        /// Only unread messages
        #[arg(long)]
        unread: bool,
        /// Mailbox to read: `user` or an agent id/name
        #[arg(long)]
        mailbox: Option<String>,
    },
    /// Acknowledge messages by id
    Ack { ids: Vec<String> },
    /// Delete old acknowledged messages
    Prune {
        /// Age threshold in days
        #[arg(long, default_value_t = 30)]
        older_than: u32,
    },
}
