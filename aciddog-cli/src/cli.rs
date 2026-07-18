use clap::{Args, Parser, Subcommand};

#[derive(Parser, Debug)]
#[command(
    name = "aciddog",
    version,
    about = "Agentic control of aciddog via the web bridge HTTP API",
    long_about = "Umbrella CLI for aciddog: an HTTP client of the aciddog-web bridge.\n\
                  Start with `aciddog status` to discover the bridge and auth mode.\n\
                  Every route without a subcommand is reachable via `aciddog api`."
)]
pub struct Cli {
    /// Bridge base URL (default http://127.0.0.1:8787, or config.wcl cli.url)
    #[arg(long, global = true, env = "ACIDDOG_URL")]
    pub url: Option<String>,
    /// Bearer token (forge JWT); overrides the stored login
    #[arg(long, global = true, env = "ACIDDOG_TOKEN", hide_env_values = true)]
    pub token: Option<String>,
    /// Machine output: print the JSON payload
    #[arg(long, global = true)]
    pub json: bool,
    /// Per-request timeout in seconds (default 30, or config.wcl cli.timeout_secs)
    #[arg(long, global = true)]
    pub timeout: Option<u64>,
    #[command(subcommand)]
    pub command: Command,
}

/// Workspace selector shared by workspace-scoped commands.
#[derive(Args, Debug, Clone)]
pub struct WsOpt {
    /// Workspace id or name (default: $ACIDDOG_WORKSPACE, then $HERDR_WORKSPACE_ID)
    #[arg(short = 'w', long = "workspace")]
    pub workspace: Option<String>,
}

/// Split placement for pane open/move (default: split the focused pane row-after).
#[derive(Args, Debug, Clone)]
pub struct SplitTarget {
    /// Split this pane instead of the tab's focused pane
    #[arg(long)]
    pub split_pane: Option<String>,
    /// Split direction: row | col
    #[arg(long)]
    pub dir: Option<String>,
    /// Position relative to the split pane: before | after
    #[arg(long)]
    pub position: Option<String>,
}

/// Package deploy target (settings precedence Global < Subscription < Workspace).
#[derive(Args, Debug, Clone)]
pub struct PkgTargetArgs {
    /// Target scope: user | project | sub
    #[arg(long, default_value = "user")]
    pub scope: String,
    /// project scope: the deploy root (workspace root, repo checkout or worktree)
    #[arg(long)]
    pub workspace_root: Option<String>,
    /// sub scope: harness of the (harness, account) pair
    #[arg(long)]
    pub sub_harness: Option<String>,
    /// sub scope: account name of the pair
    #[arg(long)]
    pub sub_account: Option<String>,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    /// Bridge reachability, version, auth mode and stored-token state (start here)
    Status,
    /// Log in to the bridge and store the token (~/.local/state/aciddog-cli/token.json)
    Login {
        /// forge username
        user: String,
        /// Password (prefer $ACIDDOG_PASSWORD or --password-stdin to keep it off argv)
        #[arg(long, env = "ACIDDOG_PASSWORD", hide_env_values = true)]
        password: Option<String>,
        /// Read the password from the first line of stdin
        #[arg(long, conflicts_with = "password")]
        password_stdin: bool,
    },
    /// Delete the stored token
    Logout,
    /// Show the authenticated user's claims (GET /api/auth/me)
    Whoami,
    /// Generic escape hatch: call any bridge route (raw response, no unwrapping)
    Api {
        /// HTTP method: GET | POST | PUT | PATCH | DELETE
        method: String,
        /// Route path starting with / (query strings allowed)
        path: String,
        /// JSON body: inline, @file, or - for stdin
        body: Option<String>,
        /// Also print the response status and headers
        #[arg(short = 'i', long)]
        include: bool,
    },
    /// Bridge info: features, preview default, tunnel URL (GET /api/bridge/info)
    Info,
    /// forge liveness + auth_enabled (GET /api/health, never sends auth)
    Health,
    /// Full state snapshot: workspaces, tabs, panes (GET /api/state)
    State {
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Stream bus events as NDJSON lines {topic, data} (WebSocket /api/ws)
    Events {
        /// Comma-separated topic filter (e.g. state_changed,task_changed)
        #[arg(long)]
        topics: Option<String>,
        /// Use the /api/events SSE stream instead of the WebSocket
        #[arg(long)]
        sse: bool,
    },
    /// Workspaces: list/create/close/rename + declarative packages
    #[command(subcommand)]
    Workspace(WorkspaceCmd),
    /// Tabs inside a workspace
    #[command(subcommand)]
    Tab(TabCmd),
    /// Panes inside a tab (terminal | desktop | web | files)
    #[command(subcommand)]
    Pane(PaneCmd),
    /// Split-tree layout ratios
    #[command(subcommand)]
    Layout(LayoutCmd),
    /// Per-workspace isolated desktops
    #[command(subcommand)]
    Desktop(DesktopCmd),
    /// Workspace agent definitions and running instances
    #[command(subcommand)]
    Agent(AgentCmd),
    /// Workspace script definitions (column automation)
    #[command(subcommand)]
    Script(ScriptCmd),
    /// Workspace test suites (define/run/follow)
    #[command(subcommand)]
    Test(TestCmd),
    /// Workspace model benchmarks (case-by-case runs against local models or
    /// subscriptions)
    #[command(subcommand)]
    Bench(BenchCmd),
    /// Workspace cron jobs (scheduled scripts, mail or tickets)
    #[command(subcommand)]
    Cron(CronCmd),
    /// Harness default prompts for aciddog-run
    #[command(subcommand)]
    Runner(RunnerCmd),
    /// Kanban boards, columns, tasks, tags (aciddog-task via the bridge)
    #[command(subcommand)]
    Task(TaskCmd),
    /// Task-daemon mailboxes (user <-> agent mail)
    #[command(subcommand)]
    Mail(MailCmd),
    /// Workspace chat sessions (multi-agent conversations)
    #[command(subcommand)]
    Chat(ChatCmd),
    /// Memory vaults (aciddog-memory)
    #[command(subcommand)]
    Memory(MemoryCmd),
    /// Saved chat logs
    #[command(subcommand)]
    Chatlog(ChatlogCmd),
    /// Bridge-confined filesystem access
    #[command(subcommand)]
    Fs(FsCmd),
    /// Read-only git views (status/diffs) for any dir under the fs root
    #[command(subcommand)]
    Git(GitCmd),
    /// Workspace git repos + worktrees (declared in workspace.wcl)
    #[command(subcommand)]
    Repo(RepoCmd),
    /// Named git credentials (secrets never returned, never on argv)
    #[command(subcommand)]
    Gitcred(GitcredCmd),
    /// Package/harness manager (aciddog-pkg via the bridge)
    #[command(subcommand)]
    Pkg(PkgCmd),
    /// Subscription accounts (aciddog-subman via the bridge)
    #[command(subcommand)]
    Subman(SubmanCmd),
    /// Ephemeral environments (env daemon passthrough, admin methods)
    #[command(subcommand)]
    Env(EnvCmd),
    /// Remote-control daemon passthrough (admin methods)
    #[command(subcommand)]
    Remote(RemoteCmd),
    /// Local AI models (model daemon passthrough: targets, pulls, deployments)
    #[command(subcommand)]
    Model(ModelCmd),
    /// Deliver a test payload to a workspace webhook (hook-secret auth, no JWT)
    #[command(subcommand)]
    Webhook(WebhookCmd),
    /// Terminal pane access
    #[command(subcommand)]
    Term(TermCmd),
}

#[derive(Subcommand, Debug)]
pub enum WorkspaceCmd {
    /// List workspaces (id, name, root)
    List,
    /// Create a workspace; prints its id
    Create { name: Option<String> },
    /// Close a workspace (its panes and desktop go away; files stay on disk)
    Close {
        /// Workspace id or name
        workspace: String,
        /// Required confirmation
        #[arg(long)]
        yes: bool,
    },
    /// Rename a workspace
    Rename {
        /// Workspace id or name
        workspace: String,
        name: String,
    },
    /// Declarative workspace packages (package blocks in workspace.wcl)
    #[command(subcommand)]
    Package(WsPackageCmd),
}

#[derive(Subcommand, Debug)]
pub enum WsPackageCmd {
    /// Declare a package and converge it
    Add {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Package repository name
        #[arg(long)]
        repo: Option<String>,
        /// Version spec
        #[arg(long)]
        version: Option<String>,
        /// Deploy into this workspace repo's checkout (default: workspace root)
        #[arg(long)]
        into: Option<String>,
        /// With --into: also deploy into each of the repo's worktrees
        #[arg(long)]
        worktrees: bool,
        /// Don't hide deployed files via the repo's info/exclude
        #[arg(long)]
        no_git_exclude: bool,
    },
    /// Remove a package declaration and its deployed files
    Rm {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Converge all declared packages
    Sync {
        #[command(flatten)]
        ws: WsOpt,
    },
}

#[derive(Subcommand, Debug)]
pub enum TabCmd {
    /// Create a tab; prints its id
    Create {
        #[command(flatten)]
        ws: WsOpt,
        #[arg(long)]
        name: Option<String>,
    },
    /// Close a tab
    Close { tab_id: String },
    /// Rename a tab
    Rename { tab_id: String, name: String },
}

#[derive(Subcommand, Debug)]
pub enum PaneCmd {
    /// Open a pane in a tab
    Open {
        tab_id: String,
        /// Pane kind: terminal | desktop | web | files
        #[arg(long, default_value = "terminal")]
        kind: String,
        /// Working directory (terminal/files)
        #[arg(long)]
        cwd: Option<String>,
        /// URL (web panes)
        #[arg(long)]
        url: Option<String>,
        /// Run `aciddog-run run <harness>` instead of the shell (claude|codex|copilot|pi|omp)
        #[arg(long)]
        agent: Option<String>,
        #[command(flatten)]
        target: SplitTarget,
    },
    /// Close a pane
    Close { pane_id: String },
    /// Rename a pane
    Rename { pane_id: String, title: String },
    /// Focus a pane
    Focus { pane_id: String },
    /// Move a pane to another tab (omit --to-tab for a new tab)
    Move {
        pane_id: String,
        #[arg(long)]
        to_tab: Option<String>,
        #[command(flatten)]
        target: SplitTarget,
    },
    /// Set a web pane's URL
    SetUrl { pane_id: String, url: String },
    /// Send an image file to a pane's agent (the bridge types the saved path)
    Image {
        pane_id: String,
        /// Image file (max 32 MB)
        file: String,
        /// Filename hint (default: the file's basename)
        #[arg(long)]
        filename: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum LayoutCmd {
    /// Set a split node's ratio (0..1)
    Ratio {
        tab_id: String,
        split_id: u64,
        ratio: f64,
    },
}

#[derive(Subcommand, Debug)]
pub enum DesktopCmd {
    /// Ensure a workspace's desktop is running; prints its display number
    Ensure {
        #[command(flatten)]
        ws: WsOpt,
    },
}

// Variants are parsed once per process — size is irrelevant.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand, Debug)]
pub enum AgentCmd {
    /// List agent definitions and running instances
    List {
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Spawn a headless instance of a definition; prints {pid, agent, cwd}
    Spawn {
        /// Agent definition name
        def: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Run in this workspace repo's main checkout
        #[arg(long)]
        repo: Option<String>,
        /// With --repo: run in this existing worktree
        #[arg(long, requires = "repo")]
        worktree: Option<String>,
        /// With --repo: create (or reuse) this worktree and run in it
        #[arg(long, requires = "repo", conflicts_with = "worktree")]
        new_worktree: Option<String>,
    },
    /// Stop a running instance by pid
    Stop {
        pid: u32,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Attach a running instance to a UI pane; prints the pane
    Attach {
        pid: u32,
        #[command(flatten)]
        ws: WsOpt,
        /// Attach into this tab (default: a sensible one)
        #[arg(long)]
        tab: Option<String>,
    },
    /// Agent definitions in workspace.wcl
    #[command(subcommand)]
    Def(AgentDefCmd),
}

#[allow(clippy::large_enum_variant)]
#[derive(Subcommand, Debug)]
pub enum AgentDefCmd {
    /// Create or update an agent definition (use --from-json for the full shape)
    Save {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Full request body as JSON (@file or - for stdin); flags override its fields
        #[arg(long)]
        from_json: Option<String>,
        /// Harness: claude | codex | copilot | pi | omp
        #[arg(long)]
        harness: Option<String>,
        #[arg(long)]
        model: Option<String>,
        /// Launch prompt (or @file)
        #[arg(long)]
        prompt: Option<String>,
        /// System prompt (or @file)
        #[arg(long)]
        system_prompt: Option<String>,
        /// System prompt mode: append | replace
        #[arg(long)]
        system_prompt_mode: Option<String>,
        /// subman account (provider/name, e.g. claude/work)
        #[arg(long)]
        subscription: Option<String>,
        /// Vault grant "name:read" or "name:write" (repeatable)
        #[arg(long = "vault")]
        vaults: Vec<String>,
        /// Disable a harness tool id (repeatable)
        #[arg(long = "disable-tool")]
        disabled_tools: Vec<String>,
        /// Remote machine grant by name (repeatable; fine-grained opts via --from-json)
        #[arg(long = "remote")]
        remotes: Vec<String>,
        /// Environment template grant (repeatable)
        #[arg(long = "env-template")]
        env_templates: Vec<String>,
        /// Allow arbitrary environment specs
        #[arg(long)]
        env_arbitrary: bool,
        /// Max concurrent environments
        #[arg(long)]
        env_max: Option<u64>,
        /// Environment TTL in minutes
        #[arg(long)]
        env_ttl: Option<u64>,
        /// Keep one instance always running
        #[arg(long)]
        pinned: bool,
        /// Task launches start in repo main instead of the task worktree
        #[arg(long)]
        no_task_worktree: bool,
        /// No task-daemon mailbox (unaddressable, never mail-woken)
        #[arg(long)]
        no_mailbox: bool,
        /// Show a workspace sidebar entry that opens this agent
        #[arg(long)]
        leader: bool,
        /// Rename: the definition's previous name
        #[arg(long)]
        rename_from: Option<String>,
    },
    /// Delete an agent definition
    Rm {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
    },
}

#[derive(Subcommand, Debug)]
pub enum ScriptCmd {
    /// List script definitions
    List {
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Create or update a script definition
    Save {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Shell command (/bin/sh -c)
        #[arg(long)]
        command: String,
        /// Timeout in seconds (1..86400)
        #[arg(long, default_value_t = 600)]
        timeout_secs: u64,
        /// Give the script a task-daemon mailbox
        #[arg(long)]
        mailbox: bool,
        /// Rename: the definition's previous name
        #[arg(long)]
        rename_from: Option<String>,
    },
    /// Delete a script definition
    Rm {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
    },
}

#[derive(Subcommand, Debug)]
pub enum TestCmd {
    /// List test definitions
    List {
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Create or update a test definition
    Save {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Shell command (/bin/sh -c)
        #[arg(long)]
        command: String,
        /// Run in this workspace repo's main checkout
        #[arg(long)]
        repo: Option<String>,
        /// Subdirectory below the checkout
        #[arg(long)]
        dir: Option<String>,
        /// Timeout in seconds
        #[arg(long, default_value_t = 3600)]
        timeout_secs: u64,
        /// Extra env var K=V (repeatable)
        #[arg(long = "env")]
        env: Vec<String>,
        /// Run inside an ephemeral environment from this template
        #[arg(long)]
        env_template: Option<String>,
        /// With --env-template: environment TTL in minutes
        #[arg(long, requires = "env_template")]
        env_ttl: Option<u64>,
        /// Rename: the definition's previous name
        #[arg(long)]
        rename_from: Option<String>,
    },
    /// Delete a test definition
    Rm {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Start a run (409 while one is already running); --follow streams output
    Run {
        /// Test definition name
        test: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Poll output until the run finishes; exit reflects the run status
        #[arg(long)]
        follow: bool,
    },
    /// Cancel a run
    Cancel {
        run_id: String,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// List runs (newest first)
    Runs {
        #[command(flatten)]
        ws: WsOpt,
        /// Filter to one test definition
        #[arg(long)]
        test: Option<String>,
    },
    /// Read a run's output from a byte cursor
    Output {
        run_id: String,
        #[command(flatten)]
        ws: WsOpt,
        #[arg(long, default_value_t = 0)]
        cursor: u64,
        /// Keep polling until the run finishes
        #[arg(long)]
        follow: bool,
    },
}

#[derive(Subcommand, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum BenchCmd {
    /// List benchmark definitions
    List {
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Create or update a benchmark definition
    Save {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Shell command run once per case (/bin/sh -c)
        #[arg(long)]
        command: String,
        /// Run in this workspace repo's main checkout
        #[arg(long)]
        repo: Option<String>,
        /// Subdirectory below the checkout
        #[arg(long)]
        dir: Option<String>,
        /// Per-case timeout in seconds
        #[arg(long, default_value_t = 600)]
        timeout_secs: u64,
        /// Extra env var K=V exported for every case (repeatable)
        #[arg(long = "env")]
        env: Vec<String>,
        /// Run each case inside an ephemeral environment from this template
        #[arg(long)]
        env_template: Option<String>,
        /// With --env-template: environment TTL in minutes
        #[arg(long, requires = "env_template")]
        env_ttl: Option<u64>,
        /// Baseline case name (repeatable; no model, no subscription)
        #[arg(long = "case")]
        cases: Vec<String>,
        /// Full case list as a JSON array (inline / @file / -), each item
        /// {name, model?: {target, model, runner, port?, options?: ["K=V"]},
        /// subscription?, env?: ["K=V"]} — combined with --case entries
        #[arg(long)]
        cases_json: Option<String>,
        /// Rename: the definition's previous name
        #[arg(long)]
        rename_from: Option<String>,
    },
    /// Delete a benchmark definition
    Rm {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Start a run (409 while one is already running); --follow streams output
    Run {
        /// Benchmark definition name
        benchmark: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Poll output until the run finishes; exit reflects the run status
        #[arg(long)]
        follow: bool,
    },
    /// Cancel a run (remaining cases are marked cancelled)
    Cancel {
        run_id: String,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// List runs (newest first) with per-case results
    Runs {
        #[command(flatten)]
        ws: WsOpt,
        /// Filter to one benchmark definition
        #[arg(long)]
        benchmark: Option<String>,
    },
    /// Read a run's output from a byte cursor
    Output {
        run_id: String,
        #[command(flatten)]
        ws: WsOpt,
        #[arg(long, default_value_t = 0)]
        cursor: u64,
        /// Keep polling until the run finishes
        #[arg(long)]
        follow: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum CronCmd {
    /// List cron jobs and their last-run status
    List {
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Fire a cron job now (runs even when disabled); exit reflects the outcome
    Run {
        /// Cron job name
        name: String,
        #[command(flatten)]
        ws: WsOpt,
    },
}

#[derive(Subcommand, Debug)]
pub enum RunnerCmd {
    /// List harness default prompts
    Defaults,
    /// Set a harness's default prompt
    SetDefault {
        harness: String,
        /// Prompt text (or @file)
        #[arg(long)]
        prompt: String,
        /// append | replace
        #[arg(long, default_value = "append")]
        mode: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum TaskCmd {
    /// Task daemon availability
    Info,
    /// Boards
    #[command(subcommand)]
    Board(TaskBoardCmd),
    /// List a workspace's boards
    Boards {
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Create a task; prints it
    Add {
        title: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Target board id (default: the workspace's default board)
        #[arg(long)]
        board: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// Parent task id (subtask)
        #[arg(long)]
        parent: Option<String>,
        /// Starting column id (default: the first column)
        #[arg(long)]
        column: Option<String>,
        /// Workspace repo the task works in (reserves worktree = task id)
        #[arg(long)]
        repo: Option<String>,
        /// Tag id (repeatable)
        #[arg(long = "tag")]
        tags: Vec<String>,
    },
    /// Show a task and its subtasks
    Show { id: String },
    /// Edit a task's fields
    Edit {
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long, conflicts_with = "clear_repo")]
        repo: Option<String>,
        /// Clear the repository assignment
        #[arg(long)]
        clear_repo: bool,
        /// Replace the tag set (repeatable)
        #[arg(long = "tag", conflicts_with = "clear_tags")]
        tags: Vec<String>,
        /// Clear all tags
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
    /// Move a task to a column (the column IS its status)
    Move {
        id: String,
        /// Destination column id
        to: String,
    },
    /// Assign a task to a registered agent (triggers pickup)
    Assign { id: String, agent: String },
    /// Unassign a task
    Unassign { id: String },
    /// Move a task (+ subtasks) to another board's first column
    Reassign {
        id: String,
        /// Target board id
        #[arg(long, conflicts_with = "workspace")]
        board: Option<String>,
        /// Target workspace id/name (its default board)
        #[arg(short = 'w', long)]
        workspace: Option<String>,
    },
    /// Block a task for manual attention
    Block {
        id: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Clear a reason-only block (409 while questions are open)
    Unblock { id: String },
    /// Answer an agent-asked question on a task
    Answer {
        id: String,
        /// Question id
        #[arg(long)]
        question: String,
        /// Free-text answer
        #[arg(long)]
        text: Option<String>,
        /// Selected option (repeatable)
        #[arg(long = "select")]
        selected: Vec<String>,
        /// Follow-up note
        #[arg(long)]
        follow_up: Option<String>,
    },
    /// Append a worklog entry (optionally with a file attachment)
    Log {
        id: String,
        text: String,
        /// Attach this file inline
        #[arg(long, conflicts_with = "attach_existing")]
        attach: Option<String>,
        /// Attachment name (default: the file's basename)
        #[arg(long, requires = "attach")]
        attach_name: Option<String>,
        /// Attachment MIME type
        #[arg(long, requires = "attach")]
        attach_mime: Option<String>,
        /// Reference an existing task attachment by id or name
        #[arg(long)]
        attach_existing: Option<String>,
    },
    /// Task file attachments (base64 payloads both directions)
    #[command(subcommand)]
    Attach(TaskAttachCmd),
    /// Board columns
    #[command(subcommand)]
    Column(TaskColumnCmd),
    /// Board tags
    #[command(subcommand)]
    Tag(TaskTagCmd),
    /// Default columns/tags for new boards
    #[command(subcommand)]
    Defaults(TaskDefaultsCmd),
    /// List all registered agents (across workspaces)
    Agents,
    /// Registered agent management
    #[command(subcommand)]
    Agent(TaskAgentCmd),
}

#[derive(Subcommand, Debug)]
pub enum TaskBoardCmd {
    /// Show a board snapshot (columns + tasks)
    Show {
        #[command(flatten)]
        ws: WsOpt,
        /// Explicit board id (default: the workspace's default board)
        #[arg(long)]
        board: Option<String>,
    },
    /// Create an extra board in a workspace
    Create {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Rename a board
    Rename { id: String, name: String },
    /// Delete a board with all its columns and tasks
    Rm {
        board: String,
        /// Required confirmation
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum TaskAttachCmd {
    /// Upload a file as a task attachment
    Add {
        id: String,
        file: String,
        /// Attachment name (default: the file's basename)
        #[arg(long)]
        name: Option<String>,
        /// MIME type (default: application/octet-stream)
        #[arg(long)]
        mime: Option<String>,
    },
    /// Download an attachment (by id or name)
    Get {
        id: String,
        /// Attachment id or name
        file: String,
        /// Output path, or - for stdout (default: the attachment's name)
        #[arg(long)]
        out: Option<String>,
    },
    /// Update an attachment's name/mime/content
    Update {
        id: String,
        /// Attachment id or name
        file: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        mime: Option<String>,
        /// Replace the content with this file's bytes
        #[arg(long)]
        data: Option<String>,
    },
    /// Remove an attachment
    Rm {
        id: String,
        /// Attachment id or name
        file: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum TaskColumnCmd {
    /// Add a column to a board
    Add {
        board: String,
        name: String,
        /// Insert after this column id
        #[arg(long)]
        after: Option<String>,
        /// Column description (rendered into agent prompts)
        #[arg(long)]
        description: Option<String>,
        /// Agent definition launched when a card enters
        #[arg(long, conflicts_with = "script")]
        agent: Option<String>,
        /// Script definition run when a card enters
        #[arg(long)]
        script: Option<String>,
        /// WIP limit (overflow queues)
        #[arg(long)]
        max_tasks: Option<u64>,
    },
    /// Edit a column (--clear-* send explicit nulls)
    Edit {
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        description: Option<String>,
        /// Allowed destination column ids, comma-separated
        #[arg(long, conflicts_with = "clear_transitions")]
        transitions: Option<String>,
        #[arg(long)]
        clear_transitions: bool,
        #[arg(long)]
        order: Option<u64>,
        #[arg(long, conflicts_with = "clear_agent")]
        agent: Option<String>,
        #[arg(long)]
        clear_agent: bool,
        #[arg(long, conflicts_with = "clear_script")]
        script: Option<String>,
        #[arg(long)]
        clear_script: bool,
        #[arg(long, conflicts_with = "clear_max_tasks")]
        max_tasks: Option<u64>,
        #[arg(long)]
        clear_max_tasks: bool,
    },
    /// Delete a column
    Rm { id: String },
}

#[derive(Subcommand, Debug)]
pub enum TaskTagCmd {
    /// Create a tag (colors: slate blue cyan green amber orange red pink violet)
    Add {
        board: String,
        name: String,
        color: String,
    },
    /// Edit a tag
    Edit {
        id: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        color: Option<String>,
    },
    /// Delete a tag
    Rm { id: String },
    /// Add the default tag set to a board
    AddDefaults { board: String },
}

#[derive(Subcommand, Debug)]
pub enum TaskDefaultsCmd {
    /// Show the default columns and tags for new boards
    Show,
    /// Replace the defaults (JSON: {"columns":[...]} or {"tags":[...]}, @file or -)
    Set {
        /// JSON body: inline, @file, or - for stdin
        body: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum TaskAgentCmd {
    /// Deregister an agent (keeps history)
    Deregister { id: String },
    /// Remove an agent entirely
    Rm { id: String },
}

#[derive(Subcommand, Debug)]
pub enum MailCmd {
    /// Unread counts per mailbox
    Unread,
    /// Read a mailbox: `user` (default) or an agent id (whole thread)
    Inbox {
        #[arg(default_value = "user")]
        r#box: String,
    },
    /// Send mail to an agent id (or `user`)
    Send {
        to: String,
        body: String,
        /// Related task id
        #[arg(long)]
        task: Option<String>,
    },
    /// Acknowledge messages by id
    Ack {
        #[arg(required = true)]
        ids: Vec<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum ChatCmd {
    /// List a workspace's chat sessions
    List {
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Create a chat with participating agent definitions
    Create {
        title: String,
        /// Participating agent definition name; repeat per agent
        #[arg(long = "agent", required = true)]
        agents: Vec<String>,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Show a chat's participants and thread
    Show { id: String },
    /// Post a message to a chat (as the user; fans out to all participants)
    Post { id: String, body: String },
    /// Close a chat — participants spun up for it are stopped
    Close { id: String },
}

#[derive(Subcommand, Debug)]
pub enum MemoryCmd {
    /// List memory vaults (global + a workspace's)
    Vaults {
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Vault management
    #[command(subcommand)]
    Vault(MemoryVaultCmd),
}

#[derive(Subcommand, Debug)]
pub enum MemoryVaultCmd {
    /// Create a vault (kebab-case name)
    Create {
        name: String,
        /// global | workspace
        #[arg(long, default_value = "workspace")]
        scope: String,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Delete a vault
    Rm {
        name: String,
        /// global | workspace
        #[arg(long, default_value = "workspace")]
        scope: String,
        #[command(flatten)]
        ws: WsOpt,
    },
}

#[derive(Subcommand, Debug)]
pub enum ChatlogCmd {
    /// List a workspace's saved chat logs
    List {
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Read a chat log's records (cursor pagination)
    Read {
        id: String,
        #[command(flatten)]
        ws: WsOpt,
        #[arg(long, default_value_t = 0)]
        after: u64,
        #[arg(long, default_value_t = 2000)]
        limit: u64,
    },
    /// Download a chat log asset
    Asset {
        id: String,
        /// Asset name
        name: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Output path, or - for stdout (default: the asset name)
        #[arg(long)]
        out: Option<String>,
    },
    /// Delete a chat log
    Rm {
        id: String,
        #[command(flatten)]
        ws: WsOpt,
    },
}

#[derive(Subcommand, Debug)]
pub enum FsCmd {
    /// List a directory (confined to the bridge's fs root)
    Ls { path: String },
    /// Print a file's content
    Cat { path: String },
    /// Write a file
    Write {
        path: String,
        /// Content string (mutually exclusive with --from)
        #[arg(long, conflicts_with = "from")]
        content: Option<String>,
        /// Read content from a file, or - for stdin
        #[arg(long)]
        from: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum GitCmd {
    /// Working-tree status for a dir
    Status { dir: String },
    /// Diff one file (working tree vs HEAD)
    Diff { dir: String, path: String },
    /// Branch status vs the merge-base with the default branch
    BranchStatus { dir: String },
    /// Diff one file vs the merge-base with the default branch
    BranchDiff { dir: String, path: String },
}

#[derive(Subcommand, Debug)]
pub enum RepoCmd {
    /// List a workspace's repos
    List {
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Clone a repo into the workspace (declared in workspace.wcl)
    Add {
        url: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Checkout name (default: the URL basename)
        #[arg(long)]
        name: Option<String>,
        /// Stored git credential name
        #[arg(long)]
        credential: Option<String>,
    },
    /// Remove a repo declaration (refused while agents run inside)
    Rm {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
        /// Also delete the checkout from disk
        #[arg(long)]
        delete_files: bool,
    },
    /// Branches and worktrees of a repo
    Info {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// git fetch
    Fetch {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Fast-forward pull of the main checkout
    Pull {
        name: String,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Worktrees under <repo>/.tree/<name>
    #[command(subcommand)]
    Worktree(WorktreeCmd),
}

#[derive(Subcommand, Debug)]
pub enum WorktreeCmd {
    /// Create a worktree (branch off the default branch)
    Add {
        repo: String,
        name: String,
        #[command(flatten)]
        ws: WsOpt,
    },
    /// Delete a worktree
    Rm {
        repo: String,
        name: String,
        #[command(flatten)]
        ws: WsOpt,
        #[arg(long)]
        force: bool,
        #[arg(long)]
        delete_branch: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum GitcredCmd {
    /// List stored credentials (never returns secrets)
    List,
    /// Save a credential; the secret comes from a file or stdin, never argv
    Save {
        name: String,
        /// ssh_key | user_pass | github_token
        #[arg(long)]
        kind: String,
        /// Username (user_pass)
        #[arg(long)]
        username: Option<String>,
        /// Display label
        #[arg(long)]
        label: Option<String>,
        /// Read the secret from this file
        #[arg(long, conflicts_with = "secret_stdin")]
        secret_file: Option<String>,
        /// Read the secret from stdin
        #[arg(long)]
        secret_stdin: bool,
    },
    /// Delete a credential
    Rm { name: String },
}

#[derive(Subcommand, Debug)]
pub enum PkgCmd {
    /// Agent harness CLIs (claude/codex/copilot/pi/omp)
    #[command(subcommand)]
    Harness(PkgHarnessCmd),
    /// Package repositories
    #[command(subcommand)]
    Repo(PkgRepoCmd),
    /// List installed packages for a target
    List {
        #[command(flatten)]
        target: PkgTargetArgs,
    },
    /// Search the available catalog (empty = everything)
    Available { search: Option<String> },
    /// Show one package
    Info { package: String },
    /// Install a package
    Install {
        package: String,
        #[command(flatten)]
        target: PkgTargetArgs,
        /// Deploy only for these harnesses (repeatable)
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        /// Install without deploying
        #[arg(long)]
        no_deploy: bool,
    },
    /// Remove a package
    Rm {
        package: String,
        #[command(flatten)]
        target: PkgTargetArgs,
        /// Keep the deployed files on disk
        #[arg(long)]
        keep_files: bool,
    },
    /// Update packages (none = all)
    Update {
        packages: Vec<String>,
        #[command(flatten)]
        target: PkgTargetArgs,
    },
    /// Deploy installed packages to harness config dirs
    Deploy {
        packages: Vec<String>,
        #[command(flatten)]
        target: PkgTargetArgs,
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        #[arg(long)]
        force: bool,
    },
    /// Undeploy packages from harness config dirs
    Undeploy {
        packages: Vec<String>,
        #[command(flatten)]
        target: PkgTargetArgs,
        #[arg(long = "harness")]
        harnesses: Vec<String>,
        #[arg(long)]
        force: bool,
    },
    /// (harness, account) pairs with per-subscription packages
    Subs,
    /// Drift report: locally modified deployed files
    Status {
        #[command(flatten)]
        target: PkgTargetArgs,
    },
    /// Push local edits of a deployed package back to its source repo
    Promote {
        package: String,
        #[command(flatten)]
        target: PkgTargetArgs,
        /// patch | minor | major
        #[arg(long)]
        bump: Option<String>,
        #[arg(long)]
        message: Option<String>,
        /// Stored git credential for the push
        #[arg(long)]
        credential: Option<String>,
    },
    /// Package authoring drafts (bridge-managed writable checkouts)
    #[command(subcommand)]
    Draft(PkgDraftCmd),
}

#[derive(Subcommand, Debug)]
pub enum PkgHarnessCmd {
    /// Harness install/version/login status (bridge-cached; --refresh re-probes)
    List {
        #[arg(long)]
        refresh: bool,
    },
    /// Install a harness CLI
    Install { harness: String },
    /// Update harnesses (none = all detected)
    Update { harnesses: Vec<String> },
    /// Probe a live harness for its tool catalog (slow; needs a login)
    DiscoverTools { harness: String },
}

#[derive(Subcommand, Debug)]
pub enum PkgRepoCmd {
    /// List package repositories
    List,
    /// Add a package repository
    Add {
        url: String,
        #[arg(long)]
        name: Option<String>,
        /// Stored git credential name
        #[arg(long)]
        credential: Option<String>,
    },
    /// Remove a package repository
    Rm { name: String },
    /// Refresh all package repositories
    Refresh,
}

#[derive(Subcommand, Debug)]
pub enum PkgDraftCmd {
    /// Draft status per configured repo
    Repos,
    /// List GitHub owners a credential can create repos under
    GithubOwners {
        #[arg(long)]
        credential: String,
    },
    /// Connect an existing repo URL or create one on GitHub
    Connect {
        name: String,
        /// Existing repo URL (connect mode)
        #[arg(long, conflicts_with_all = ["github", "owner", "private"])]
        url: Option<String>,
        /// Create the repo on GitHub instead
        #[arg(long, requires = "owner")]
        github: bool,
        /// GitHub owner (user or org)
        #[arg(long)]
        owner: Option<String>,
        /// Create the GitHub repo private
        #[arg(long)]
        private: bool,
        #[arg(long)]
        description: Option<String>,
        /// Stored git credential name
        #[arg(long)]
        credential: Option<String>,
    },
    /// Clone/fetch the draft checkout
    Ensure { repo: String },
    /// Hard-reset the draft to the remote
    Reset { repo: String },
    /// The draft's package tree
    Tree { repo: String },
    /// Print a draft file (path relative to the draft checkout)
    Cat { repo: String, path: String },
    /// Write a draft file
    Write {
        repo: String,
        path: String,
        /// Read content from a file, or - for stdin
        #[arg(long)]
        from: String,
    },
    /// Delete a draft file
    Rm { repo: String, path: String },
    /// Packages inside a draft
    #[command(subcommand)]
    Package(PkgDraftPackageCmd),
    /// Items (skill/agent/command/hook/settings) inside a draft package
    #[command(subcommand)]
    Item(PkgDraftItemCmd),
    /// Files inside a draft skill
    #[command(subcommand)]
    Skill(PkgDraftSkillCmd),
    /// Lint, bump, commit, push and fan-out updates
    Push {
        repo: String,
        #[arg(long)]
        message: String,
        /// patch | minor | major
        #[arg(long)]
        bump: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum PkgDraftPackageCmd {
    /// Scaffold a new package in the draft
    New { repo: String, name: String },
    /// Save a package's manifest fields
    Save {
        repo: String,
        package: String,
        #[arg(long)]
        description: String,
        #[arg(long)]
        license: Option<String>,
    },
    /// Delete a package from the draft
    Rm { repo: String, package: String },
}

#[derive(Subcommand, Debug)]
pub enum PkgDraftItemCmd {
    /// Add an item (kind: skill | agent | command | hook | settings)
    Add {
        repo: String,
        package: String,
        kind: String,
        name: String,
        /// Hook event
        #[arg(long)]
        event: Option<String>,
        /// Settings scope
        #[arg(long)]
        scope: Option<String>,
    },
    /// Print an item's content
    Cat {
        repo: String,
        package: String,
        kind: String,
        name: String,
        #[arg(long)]
        scope: Option<String>,
    },
    /// Save an item's content
    Save {
        repo: String,
        package: String,
        kind: String,
        name: String,
        /// Read content from a file, or - for stdin
        #[arg(long)]
        from: String,
        #[arg(long)]
        scope: Option<String>,
        #[arg(long)]
        event: Option<String>,
    },
    /// Delete an item
    Rm {
        repo: String,
        package: String,
        kind: String,
        name: String,
        #[arg(long)]
        scope: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum PkgDraftSkillCmd {
    /// List a skill's files
    Tree {
        repo: String,
        package: String,
        skill: String,
    },
    /// Print a skill file
    Cat {
        repo: String,
        package: String,
        skill: String,
        path: String,
    },
    /// Save a skill file
    Save {
        repo: String,
        package: String,
        skill: String,
        path: String,
        /// Read content from a file, or - for stdin
        #[arg(long)]
        from: String,
    },
    /// Create a folder inside a skill
    Mkdir {
        repo: String,
        package: String,
        skill: String,
        path: String,
    },
    /// Delete a skill file or folder
    Rm {
        repo: String,
        package: String,
        skill: String,
        path: String,
    },
}

#[derive(Subcommand, Debug)]
pub enum SubmanCmd {
    /// List subscription accounts
    Accounts,
    /// Usage reports for stored accounts
    Usage {
        #[arg(long)]
        provider: Option<String>,
    },
    /// Activate an account (swaps harness credential files)
    Switch { provider: String, name: String },
    /// Import the harness's current login as a named account
    Import { provider: String, name: String },
    /// Remove an account
    Rm { provider: String, name: String },
    /// Replace an account's model list (none = provider defaults)
    SetModels {
        provider: String,
        name: String,
        models: Vec<String>,
    },
    /// Replace the harnesses an account is enabled for
    SetHarnesses {
        provider: String,
        name: String,
        harnesses: Vec<String>,
    },
    /// Scrape an account's models from its harness (minutes-slow)
    DiscoverModels { provider: String, name: String },
    /// Store an API-key login (e.g. zai); the key comes from a file or stdin
    LoginKey {
        name: String,
        /// Read the key from this file
        #[arg(long, conflicts_with = "key_stdin")]
        key_file: Option<String>,
        /// Read the key from stdin
        #[arg(long)]
        key_stdin: bool,
    },
}

#[derive(Subcommand, Debug)]
pub enum EnvCmd {
    /// Call an allowlisted env-daemon admin method
    Call {
        method: String,
        /// JSON params, default {}
        params: Option<String>,
    },
    /// Daemon info
    Info,
    /// List environment templates
    Templates,
    /// List provider hosts
    Hosts,
    /// List live environments
    List,
    /// Destroy an environment by id
    Destroy { env: String },
}

#[derive(Subcommand, Debug)]
pub enum RemoteCmd {
    /// Call an allowlisted remote-control admin method
    Call {
        method: String,
        /// JSON params, default {}
        params: Option<String>,
    },
    /// Daemon info
    Info,
    /// List remote machines
    Machines,
    /// List session transcripts
    Transcripts,
    /// Read a transcript by id
    TranscriptRead { id: String },
    /// Delete a transcript by id
    TranscriptRm { id: String },
    /// Delete a machine
    MachineRm { machine: String },
}

#[derive(Subcommand, Debug)]
pub enum ModelCmd {
    /// Call an allowlisted model-daemon admin method
    Call {
        method: String,
        /// JSON params, default {}
        params: Option<String>,
    },
    /// List model targets with probed hardware
    Targets,
    /// Probe a target's hardware (arch, RAM, GPUs, unified memory, disk)
    Probe { target: String },
    /// Add or update an API-managed target
    TargetSave {
        /// Target name (kebab-case slug)
        name: String,
        /// Remote-control machine name, or "local"
        #[arg(long)]
        machine: String,
        /// Absolute model weights dir on the target
        #[arg(long)]
        model_dir: String,
        /// Absolute compose deploy dir on the target
        #[arg(long)]
        deploy_dir: String,
        /// Override the probe's unified-memory heuristic
        #[arg(long)]
        unified_memory: Option<bool>,
    },
    /// Remove an API-managed target
    TargetRm { name: String },
    /// List registered OCI registries (runner images + model weights)
    Registries,
    /// Register or update a registry
    RegistrySave {
        /// Registry name (kebab-case slug)
        name: String,
        /// Registry host[:port]
        host: String,
        /// Allow plain-HTTP access (self-hosted LAN registries)
        #[arg(long)]
        insecure: bool,
    },
    /// Remove a registered registry
    RegistryRm { name: String },
    /// List repositories in a registered registry
    RegistryCatalog {
        registry: String,
        /// Case-insensitive substring filter
        #[arg(long)]
        q: Option<String>,
        /// Repository namespace prefix (e.g. "models/" or "runners/")
        #[arg(long)]
        prefix: Option<String>,
    },
    /// List a repository's tags in a registered registry
    RegistryTags {
        registry: String,
        repository: String,
    },
    /// List the files inside an artifact (resolves its manifest)
    RegistryFiles {
        registry: String,
        repository: String,
        tag: String,
    },
    /// Read a runner image's dev.aciddog.runner manifest label
    RunnerManifest {
        registry: String,
        repository: String,
        tag: String,
    },
    /// Search Hugging Face models (sorted by downloads)
    HfSearch { q: String },
    /// List a Hugging Face repo's files with sizes
    HfFiles { repo: String },
    /// Import Hugging Face files into a registered registry as an OCI artifact
    HfImport {
        /// Registered registry name
        registry: String,
        /// Hugging Face repo id (e.g. Qwen/Qwen2.5-7B-Instruct-GGUF)
        hf_repo: String,
        /// File to import (repeatable)
        #[arg(long = "file", required = true)]
        file: Vec<String>,
        /// Target OCI repository (lowercase path segments)
        #[arg(long)]
        repository: String,
        /// Target tag
        #[arg(long, default_value = "latest")]
        tag: String,
    },
    /// List Hugging Face import jobs (newest first)
    Imports,
    /// Cancel a running import
    ImportCancel { id: String },
    /// List runner presets
    Runners,
    /// List model presets
    Models,
    /// Save an API-managed model preset
    ModelSave {
        /// Preset name (kebab-case slug)
        name: String,
        /// OCI reference of the weight artifact (e.g. host/models/qwen:q4)
        #[arg(long)]
        reference: String,
        /// Entry file inside the artifact (e.g. model.gguf)
        #[arg(long)]
        file: String,
        #[arg(long)]
        context: Option<u64>,
        #[arg(long)]
        quant: Option<String>,
        #[arg(long)]
        family: Option<String>,
    },
    /// Remove an API-managed model preset
    ModelRm { name: String },
    /// Save an API-managed runner preset (options via --options-json)
    RunnerSave {
        /// Preset name (kebab-case slug)
        name: String,
        #[arg(long)]
        image: String,
        #[arg(long)]
        image_aarch64: Option<String>,
        /// Container-side port of the OpenAI-compatible API
        #[arg(long)]
        port: u16,
        /// Command args, repeatable ({port}/{model_path}/{model_file} templates)
        #[arg(long = "arg")]
        args: Vec<String>,
        /// Environment entries KEY=VALUE, repeatable
        #[arg(long = "env")]
        env: Vec<String>,
        #[arg(long)]
        gpus: bool,
        #[arg(long)]
        shm_size: Option<String>,
        /// JSON array of options: [{"name","flag"?,"env"?,"default"?}]
        #[arg(long)]
        options_json: Option<String>,
    },
    /// Remove an API-managed runner preset
    RunnerRm { name: String },
    /// List models installed on targets
    Installed {
        #[arg(long)]
        target: Option<String>,
    },
    /// List weight-pull jobs
    Pulls {
        #[arg(long)]
        target: Option<String>,
    },
    /// Pull a model's weights onto a target
    Pull { target: String, model: String },
    /// Cancel a running pull
    PullCancel { pull: String },
    /// Retry a failed pull (resumes byte-exact)
    PullRetry { pull: String },
    /// List deployments
    Deploys,
    /// List saved deployment definitions (target + model + runner combos)
    DeployDefs,
    /// Save a deployment definition
    DeployDefSave {
        /// Definition name (kebab-case slug; the live deployment carries it)
        name: String,
        #[arg(long)]
        target: String,
        #[arg(long)]
        model: String,
        #[arg(long)]
        runner: String,
        /// Runner option overrides, key=value (repeatable)
        #[arg(long = "set")]
        options: Vec<String>,
        /// Host port for the OpenAI-compatible API (default: runner preset)
        #[arg(long)]
        port: Option<u16>,
    },
    /// Delete a deployment definition (must be inactive)
    DeployDefRm { name: String },
    /// Activate a definition: pull weights if needed and start the compose
    Activate { name: String },
    /// Deactivate a definition: stop and remove its docker compose
    Deactivate { name: String },
    /// Deploy a model + runner onto a target
    Deploy {
        target: String,
        model: String,
        runner: String,
        /// Deployment name (kebab-case slug)
        #[arg(long)]
        name: Option<String>,
        /// Runner option overrides, key=value (repeatable)
        #[arg(long = "set")]
        options: Vec<String>,
        /// Host port for the OpenAI-compatible API (default: runner preset)
        #[arg(long)]
        port: Option<u16>,
    },
    /// Show one deployment
    Status { deploy: String },
    /// Tail a deployment's compose logs
    Logs {
        deploy: String,
        #[arg(long, default_value_t = 200)]
        tail: u32,
    },
    /// Stop and remove a deployment
    Destroy { deploy: String },
    /// Garbage-collect unreferenced cache blobs (and a target's model dirs)
    Gc {
        #[arg(long)]
        target: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum WebhookCmd {
    /// POST a payload to /api/webhook/{workspace}/{hook} (hook-secret auth)
    Send {
        /// Workspace id or name
        workspace: String,
        /// Hook name (webhook block in workspace.wcl)
        hook: String,
        /// Payload body: @file or - for stdin
        #[arg(long)]
        body: String,
        /// Shared token (sent as X-Webhook-Token)
        #[arg(long = "hook-token", conflicts_with = "sign_secret_file")]
        hook_token: Option<String>,
        /// Sign the body with this secret file (X-Hub-Signature-256)
        #[arg(long)]
        sign_secret_file: Option<String>,
        /// GitHub event name (X-GitHub-Event)
        #[arg(long)]
        event: Option<String>,
    },
}

#[derive(Subcommand, Debug)]
pub enum TermCmd {
    /// Capture a terminal pane's screen + recent scrollback and print it
    Read {
        pane_id: String,
        /// Strip ANSI escape sequences from the output
        #[arg(long)]
        strip_ansi: bool,
        /// Requested terminal size for the replay
        #[arg(long, default_value_t = 200)]
        cols: u16,
        #[arg(long, default_value_t = 50)]
        rows: u16,
    },
}
