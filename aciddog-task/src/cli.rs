use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "aciddog-task",
    version,
    about = "Agent task manager: per-workspace kanban boards and mailboxes"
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
    /// Manage a board's kanban columns
    #[command(subcommand)]
    Column(ColumnCmd),
    /// Show a workspace's kanban board (columns × tasks)
    Board {
        /// Board (workspace) id; default: $ACIDDOG_TASK_WORKSPACE
        #[arg(long)]
        board: Option<String>,
    },
    /// Manage the default columns applied to new boards
    #[command(subcommand)]
    Defaults(DefaultsCmd),
    /// Manage tasks
    #[command(subcommand)]
    Task(TaskCmd),
    /// Send, read and acknowledge mailbox messages
    #[command(subcommand)]
    Mail(MailCmd),
    /// Participate in multi-agent chat sessions
    #[command(subcommand)]
    Chat(ChatCmd),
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
    /// Register (or re-announce) an agent
    Register {
        /// Agent name (lowercase kebab-case)
        name: String,
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        cwd: Option<String>,
        /// Workspace (board) this agent belongs to;
        /// default: $ACIDDOG_TASK_WORKSPACE when set
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Mark an agent offline (registration kept)
    Deregister {
        /// Agent id or name
        agent: String,
    },
    /// List registered agents
    List {
        /// Only agents of this workspace
        #[arg(long)]
        workspace: Option<String>,
    },
    /// Delete an agent registration
    Remove {
        /// Agent id or name
        agent: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum DefaultsCmd {
    /// Show the default columns for new boards
    Show,
    /// Replace the default columns (in order; the last is the done column)
    Set {
        /// Column names in order, e.g. "Backlog" "Doing" "Done"
        columns: Vec<String>,
    },
    /// Replace the default tags: NAME=COLOR …
    SetTags {
        /// Colors: slate, blue, cyan, green, amber, orange, red, pink, violet
        tags: Vec<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ColumnCmd {
    /// List a board's columns in order
    List {
        /// Board (workspace) id; default: $ACIDDOG_TASK_WORKSPACE
        #[arg(long)]
        board: Option<String>,
    },
    /// Add a column to a board (the rightmost column is the done column)
    Add {
        /// Column name
        name: String,
        /// Place after this column (id or name); default: end of board
        #[arg(long)]
        after: Option<String>,
        /// What this stage means (shown to agents working the board)
        #[arg(long, default_value = "")]
        description: String,
        /// Allowed destination column (id or name); may be repeated.
        /// Default: the adjacent columns
        #[arg(long = "transition")]
        transitions: Vec<String>,
        /// Board (workspace) id; default: $ACIDDOG_TASK_WORKSPACE
        #[arg(long)]
        board: Option<String>,
    },
    /// Remove a column (must be empty)
    Rm {
        /// Column id or name
        column: String,
        /// Board (workspace) id; default: $ACIDDOG_TASK_WORKSPACE
        #[arg(long)]
        board: Option<String>,
    },
    /// Rename a column
    Rename {
        /// Column id or name
        column: String,
        new_name: String,
        /// Board (workspace) id; default: $ACIDDOG_TASK_WORKSPACE
        #[arg(long)]
        board: Option<String>,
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
        /// Board (workspace) id; default: $ACIDDOG_TASK_WORKSPACE
        #[arg(long)]
        board: Option<String>,
        /// Workspace repository name
        #[arg(long)]
        repo: Option<String>,
        /// Tag id or name; may be repeated
        #[arg(long = "tag")]
        tags: Vec<String>,
    },
    /// Show a task with worklog and subtasks
    Show { id: String },
    /// List tasks
    List {
        /// Filter by board (workspace) id
        #[arg(long)]
        board: Option<String>,
        /// Filter by column (id or name; needs --board for names)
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
        /// Show archived tasks instead of active ones
        #[arg(long)]
        archived: bool,
    },
    /// Archive every settled task in a column (intended for Done): the cards
    /// are hidden from the board, never deleted
    ArchiveColumn {
        /// Column id or name
        column: String,
        /// Board (workspace) id; needed to resolve a column *name*
        #[arg(long)]
        board: Option<String>,
    },
    /// Restore an archived task (and its subtasks) to its column
    Unarchive { id: String },
    /// Edit task fields
    Edit {
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        desc: Option<String>,
        #[arg(long)]
        repo: Option<String>,
        #[arg(long)]
        clear_repo: bool,
        /// Replace tags with these tag ids/names; repeat as needed
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Remove every tag
        #[arg(long)]
        clear_tags: bool,
    },
    /// Delete a task
    Rm {
        id: String,
        /// Also delete subtasks
        #[arg(long)]
        recurse: bool,
    },
    /// Move a task to another column on its board
    Move {
        id: String,
        /// Destination column (id or name)
        to: String,
    },
    /// Assign a task to an agent
    Assign {
        id: String,
        /// Agent (id or name)
        #[arg(long)]
        agent: String,
    },
    /// Unassign a task
    Unassign { id: String },
    /// Complete a task: move it to the board's rightmost column (must be an
    /// allowed transition from the current column)
    Done { id: String },
    /// Mark a task blocked on human attention
    Block {
        id: String,
        /// Why the task needs a human
        #[arg(long)]
        reason: String,
    },
    /// Clear a task's blocked state (refused while questions await answers)
    Unblock { id: String },
    /// Ask the human a question on a task (blocks it until answered)
    Ask {
        id: String,
        /// The question text
        prompt: String,
        /// Question kind: freetext | single | multi | bool
        #[arg(long, default_value = "freetext")]
        kind: String,
        /// A choice for single/multi questions; repeat per choice
        #[arg(long = "option")]
        options: Vec<String>,
    },
    /// Show a task's questions and their answers
    Questions { id: String },
    /// Move a task (and its subtasks) to another workspace's board
    Reassign {
        id: String,
        /// Target board (workspace) id
        #[arg(long)]
        board: String,
    },
    /// Append a worklog entry
    Log {
        id: String,
        text: String,
        /// Attach a file to this entry (also adds it to the task's files)
        #[arg(long)]
        attach: Option<std::path::PathBuf>,
        /// Attachment name; default: the file's name
        #[arg(long, requires = "attach")]
        attach_name: Option<String>,
    },
    /// Manage a task's file attachments
    #[command(subcommand)]
    Attach(AttachCmd),
}

#[derive(Subcommand, Debug)]
pub enum AttachCmd {
    /// Attach a file to a task
    Add {
        /// Task id
        id: String,
        /// File to attach
        path: std::path::PathBuf,
        /// Attachment name; default: the file's name
        #[arg(long)]
        name: Option<String>,
        /// MIME type; default: guessed from the extension
        #[arg(long)]
        mime: Option<String>,
    },
    /// List a task's attachments
    List {
        /// Task id
        id: String,
    },
    /// Fetch an attachment: text prints to stdout, binary is written to a
    /// file in the current directory (its path is printed)
    Get {
        /// Task id
        id: String,
        /// Attachment name or id
        file: String,
        /// Write to this path instead (`-` = raw bytes to stdout)
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Remove an attachment from a task
    Rm {
        /// Task id
        id: String,
        /// Attachment name or id
        file: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum ChatCmd {
    /// List chat sessions
    List {
        /// Workspace id; default: $ACIDDOG_TASK_WORKSPACE
        #[arg(long)]
        workspace: Option<String>,
        /// Include closed chats
        #[arg(long)]
        all: bool,
    },
    /// Show a chat's thread
    Show { id: String },
    /// Post a message to a chat (author = your agent identity, else `user`)
    Post { id: String, body: String },
    /// Close a chat session
    Close { id: String },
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
        /// Email-style subject line
        #[arg(long)]
        subject: Option<String>,
        /// Attach a file (repeatable, max 8 per message)
        #[arg(long = "attach")]
        attach: Vec<std::path::PathBuf>,
    },
    /// Read a mailbox (defaults to your own: agent identity, else `user`)
    Inbox {
        /// Only unread messages
        #[arg(long)]
        unread: bool,
        /// Show archived messages instead of hiding them
        #[arg(long)]
        archived: bool,
        /// Mailbox to read: `user` or an agent id/name
        #[arg(long)]
        mailbox: Option<String>,
    },
    /// Acknowledge messages by id
    Ack { ids: Vec<String> },
    /// Archive messages (implies ack; hidden from the default inbox view)
    Archive { ids: Vec<String> },
    /// Restore archived messages to the inbox view
    Unarchive { ids: Vec<String> },
    /// Fetch a mail attachment: text prints to stdout, binary is written to
    /// a file in the current directory (its path is printed)
    Get {
        /// Message id
        id: String,
        /// Attachment name or id
        file: String,
        /// Write to this path instead (`-` = raw bytes to stdout)
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Delete old acknowledged messages (archived mail is kept)
    Prune {
        /// Age threshold in days (default: the daemon's `prune_days` config, 30)
        #[arg(long)]
        older_than: Option<u32>,
    },
}
