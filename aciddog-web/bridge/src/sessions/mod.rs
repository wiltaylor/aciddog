//! The bridge-owned session model: workspaces → tabs → typed panes arranged in
//! a per-tab split tree. All state is in-memory (a bridge restart starts fresh
//! with one default workspace); terminal panes own a PTY-hosted shell.
//!
//! Locking: `state` and `ptys` are std mutexes held only for short sync
//! sections, never across an await. PTY spawning happens between two lock
//! sections with re-validation, so a slow spawn can't block other mutations.
//!
//! **The store has no `async fn`, and that is the guarantee** (#37): every
//! caller of a mutation is an axum handler or a tokio task, so the only reason
//! those std mutexes are provably never held across an await is that the code
//! taking them cannot await at all. So a method here is not "a pass-through
//! worth inlining into its handler" just because it has one caller — inlining
//! it would move the `lock()` into `async fn` and delete the guarantee. #37
//! therefore *grouped* the one-caller edits rather than deleting them: an
//! operation addressed at an existing tab or pane hangs off [`TabRef`] /
//! [`PaneRef`] instead of sitting loose on `Sessions`. Both are borrowed
//! handles that hold **no** guard, only `&Sessions` and an id, so keeping one
//! across an await is as harmless as keeping the `Arc`.

#[cfg(test)]
pub mod fakepty;
pub mod layout;
pub mod pty;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

use forge_server::EventBus;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;

use layout::{Direction, LayoutNode, Position};
use pty::{PtyHost, PtySession, PtySpawn, SystemPtyHost};

/// Harnesses `aciddog-run run <name>` accepts. The name becomes an argv
/// element of the spawned runner, so it is allowlisted, never sanitized.
pub const HARNESSES: &[&str] = &["claude", "codex", "copilot", "pi", "omp"];

/// Subscription providers with an interactive (terminal-hosted) login flow.
/// Must stay a subset of aciddog-subman's providers; zai (API key) is
/// handled over HTTP by subman.rs instead.
pub const LOGIN_PROVIDERS: &[&str] = &["claude", "copilot", "openai"];

/// Same account-name grammar as aciddog-subman and pkg.rs: kebab-case,
/// ≤64 chars, structurally excluding a leading `-` and path separators.
fn is_kebab_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && !s.starts_with('-')
        && !s.ends_with('-')
        && !s.contains("--")
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn parse_attach_agent(spec: &str) -> Option<(String, u32)> {
    let rest = spec.strip_prefix("attach:")?;
    let (pid, harness) = rest.split_once(':')?;
    if !HARNESSES.contains(&harness) {
        return None;
    }
    Some((harness.to_string(), pid.parse().ok()?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PaneKind {
    Terminal,
    Desktop,
    Web,
    Files,
}

#[derive(Clone, Serialize)]
pub struct Workspace {
    pub id: String,
    /// Drives the workspace's X display `:N` / VNC port 5900+N; smallest free
    /// positive integer, reused after close (desktop-up is idempotent).
    pub number: u32,
    pub name: String,
    /// Root directory: default cwd for the workspace's terminals and agents,
    /// and the target of workspace-scope package deploys. Confined to fs_root.
    pub root: String,
    /// Git repos declared in workspace.wcl (checkouts under the root); kept
    /// in the snapshot so the sidebar lists them without extra fetches.
    pub repos: Vec<crate::workspace_store::RepoDef>,
    /// Packages declared in workspace.wcl — desired state, converged by the
    /// bridge's package sync (boot reconcile + on-edit + manual).
    pub packages: Vec<crate::workspace_store::PackageDecl>,
    /// Test definitions declared in workspace.wcl; kept in the snapshot so
    /// the Tests section renders them without extra fetches.
    pub tests: Vec<crate::workspace_store::TestDef>,
    /// Cron job definitions declared in workspace.wcl; kept in the snapshot
    /// so the settings section renders them without extra fetches.
    pub crons: Vec<crate::workspace_store::CronDef>,
    /// Last cron run outcome per job (live state, not persisted).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cron_runs: Vec<crate::cron::CronRunStatus>,
    /// Names of leader agent definitions (`leader = true` in workspace.wcl);
    /// kept in the snapshot so the sidebar lists them without extra fetches.
    pub leaders: Vec<String>,
    /// Last package-sync outcome (live state, not persisted).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pkg_sync: Option<PkgSyncStatus>,
}

#[derive(Clone, Serialize)]
pub struct PkgSyncStatus {
    /// "syncing" | "ok" | "error"
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Unix seconds of the last transition.
    pub at: u64,
}

impl PkgSyncStatus {
    pub fn now(status: &str, error: Option<String>) -> Self {
        PkgSyncStatus {
            status: status.to_string(),
            error,
            at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        }
    }
}

#[derive(Clone, Serialize)]
pub struct Tab {
    pub id: String,
    pub workspace_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub focused_pane_id: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct Pane {
    pub id: String,
    pub workspace_id: String,
    pub tab_id: String,
    pub kind: PaneKind,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Harness name when this terminal runs `aciddog-run run <harness>` —
    /// the harness, never the definition name (see `agent_name`). Attach
    /// panes carry the harness parsed out of `attach:<pid>:<harness>`, so
    /// both branches agree and the frontend can pass it as `harness`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// Workspace agent-definition name of the session this pane hosts
    /// (`aciddog-run run --agent-name`). Display only: the title prefers it
    /// over the harness. Absent for untagged sessions and plain
    /// `run <harness>` panes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_name: Option<String>,
    /// Latest agent state (idle|working|blocked|waiting_subagents|error),
    /// kept in the snapshot so late-joining browsers converge.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_state: Option<String>,
    /// aciddog-run daemon pid when this pane is attached to an existing session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_session_pid: Option<u32>,
    /// The session's `--model`, reported by the agent monitor's
    /// session.info fetch (badge in the pane header).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_model: Option<String>,
    /// The session's `--subscription` account, same source.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_subscription: Option<String>,
}

/// The `GET /api/state` body (see `src/api/types.ts`).
#[derive(Serialize)]
pub struct StateSnapshot {
    pub workspaces: Vec<Workspace>,
    pub tabs: Vec<Tab>,
    pub panes: Vec<Pane>,
    pub layouts: HashMap<String, LayoutNode>,
}

#[derive(Debug)]
pub enum SessionError {
    NotFound(String),
    BadRequest(String),
    Spawn(String),
}

impl std::fmt::Display for SessionError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SessionError::NotFound(m) => write!(f, "not found: {m}"),
            SessionError::BadRequest(m) => write!(f, "bad request: {m}"),
            SessionError::Spawn(m) => write!(f, "spawn failed: {m}"),
        }
    }
}

#[derive(Default)]
struct SessionState {
    workspaces: Vec<Workspace>,
    tabs: Vec<Tab>,
    panes: Vec<Pane>,
    layouts: HashMap<String, LayoutNode>,
    next_ws: u64,
    next_tab: u64,
    next_pane: u64,
    next_split: u64,
}

/// Where to place a newly opened pane.
#[derive(Deserialize)]
pub struct SplitTarget {
    pub pane_id: String,
    pub dir: Direction,
    #[serde(default = "default_position")]
    pub position: Position,
}

fn default_position() -> Position {
    Position::After
}

pub struct OpenPane {
    pub tab_id: String,
    pub kind: PaneKind,
    pub cwd: Option<PathBuf>,
    pub url: Option<String>,
    pub target: Option<SplitTarget>,
    /// Launch `aciddog-run run <harness>` instead of the shell.
    pub agent: Option<String>,
    /// Workspace agent-definition name of the session this pane hosts
    /// (`aciddog-run run --agent-name`). Display only: the title prefers it
    /// over the harness. Absent for untagged sessions and plain `run
    /// <harness>` panes. Not to be confused with `agent`, which is the
    /// harness.
    pub agent_name: Option<String>,
    /// Launch `aciddog-subman login <provider> --name <name>` instead of the
    /// shell — subscription logins are interactive OAuth flows that need a
    /// real terminal. Mutually exclusive with `agent`.
    pub subman_login: Option<SubmanLogin>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct SubmanLogin {
    pub provider: String,
    pub name: String,
}

pub struct Sessions {
    state: Mutex<SessionState>,
    ptys: Mutex<HashMap<String, Arc<PtySession>>>,
    /// Where terminal panes come from (#17). Production is always
    /// [`SystemPtyHost`]; a test substitutes the recording fake and drives
    /// every pane path with nothing forked. Held rather than called
    /// statically so the substitution point is a field, not a convention.
    pty_host: Arc<dyn PtyHost>,
    /// Serializes workspace identity rewrites. `rename_workspace` persists to
    /// `workspace.wcl` *outside* the state lock (the write is slow enough to
    /// stall every `snapshot()` if held), which leaves the write and the
    /// in-memory assignment as two steps — and two concurrent renames could
    /// otherwise interleave to write-A, write-B, assign-B, assign-A, leaving
    /// the file and the snapshot disagreeing. Deliberately *not* the state
    /// lock: readers must stay unblocked, and only renames contend here.
    identity: Mutex<()>,
    shell: String,
    scrollback: usize,
    home: PathBuf,
    /// Confinement root for workspace root directories (same contract as the
    /// fs/git endpoints).
    fs_root: PathBuf,
    /// Program spawned for agent panes (`aciddog-run`, PATH or override).
    aciddog_run_bin: String,
    /// Program spawned for subscription-login panes (`aciddog-subman`).
    subman_bin: String,
    /// The git credential store (`Config::gitcred_dir`), read when a pane is
    /// spawned to hand the workspace's repo credentials to the session's own
    /// git commands.
    gitcred_dir: PathBuf,
    /// Self-handle for spawning per-agent-pane monitor tasks from `&self`.
    self_ref: Weak<Sessions>,
    bus: EventBus,
    exit_tx: mpsc::UnboundedSender<String>,
    workspace_base: Option<PathBuf>,
    /// Whether per-workspace isolated desktops exist (`HERDR_WEB_DESKTOP`,
    /// set in the container). Gates DISPLAY injection into spawned processes
    /// — outside the container the host's own DISPLAY must win.
    desktop_enabled: bool,
}

impl Sessions {
    /// Returns the store plus the receiver the pane-exit reaper task drains.
    /// Session events are published on the forge [`EventBus`], fanned out to
    /// browsers over `/api/events` (SSE) and `/api/ws` (WebSocket).
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        shell: String,
        scrollback: usize,
        home: PathBuf,
        fs_root: PathBuf,
        aciddog_run_bin: String,
        subman_bin: String,
        gitcred_dir: PathBuf,
        bus: EventBus,
    ) -> (Arc<Sessions>, mpsc::UnboundedReceiver<String>) {
        Self::build(
            Arc::new(SystemPtyHost),
            shell,
            scrollback,
            home,
            fs_root,
            aciddog_run_bin,
            subman_bin,
            gitcred_dir,
            bus,
            None,
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_workspace_base(
        shell: String,
        scrollback: usize,
        home: PathBuf,
        fs_root: PathBuf,
        aciddog_run_bin: String,
        subman_bin: String,
        gitcred_dir: PathBuf,
        bus: EventBus,
        workspace_base: PathBuf,
        desktop_enabled: bool,
    ) -> (Arc<Sessions>, mpsc::UnboundedReceiver<String>) {
        Self::build(
            Arc::new(SystemPtyHost),
            shell,
            scrollback,
            home,
            fs_root,
            aciddog_run_bin,
            subman_bin,
            gitcred_dir,
            bus,
            Some(workspace_base),
            desktop_enabled,
        )
    }

    /// The same store with the PTY host substituted — the seam's whole point,
    /// and test-only because the only other adapter is the recording fake.
    /// Every other constructor is `SystemPtyHost`, so a test that wants a
    /// real fork has to keep asking for one by name.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn with_pty_host(
        pty_host: Arc<dyn PtyHost>,
        shell: String,
        scrollback: usize,
        home: PathBuf,
        fs_root: PathBuf,
        aciddog_run_bin: String,
        subman_bin: String,
        gitcred_dir: PathBuf,
        bus: EventBus,
        workspace_base: Option<PathBuf>,
        desktop_enabled: bool,
    ) -> (Arc<Sessions>, mpsc::UnboundedReceiver<String>) {
        Self::build(
            pty_host,
            shell,
            scrollback,
            home,
            fs_root,
            aciddog_run_bin,
            subman_bin,
            gitcred_dir,
            bus,
            workspace_base,
            desktop_enabled,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn build(
        pty_host: Arc<dyn PtyHost>,
        shell: String,
        scrollback: usize,
        home: PathBuf,
        fs_root: PathBuf,
        aciddog_run_bin: String,
        subman_bin: String,
        gitcred_dir: PathBuf,
        bus: EventBus,
        workspace_base: Option<PathBuf>,
        desktop_enabled: bool,
    ) -> (Arc<Sessions>, mpsc::UnboundedReceiver<String>) {
        let (exit_tx, exit_rx) = mpsc::unbounded_channel();
        (
            Arc::new_cyclic(|self_ref| Sessions {
                state: Mutex::new(SessionState::default()),
                ptys: Mutex::new(HashMap::new()),
                pty_host,
                identity: Mutex::new(()),
                shell,
                scrollback,
                home,
                fs_root,
                aciddog_run_bin,
                subman_bin,
                gitcred_dir,
                self_ref: self_ref.clone(),
                bus,
                exit_tx,
                workspace_base,
                desktop_enabled,
            }),
            exit_rx,
        )
    }

    /// The fresh-boot state: one workspace with one tab and one shell.
    /// Private since #37 — every caller is inside this file (the persistent
    /// bootstrap's empty case, and closing the last workspace).
    fn bootstrap_default(&self) {
        if let Err(e) = self.create_workspace(Some("main".into()), None) {
            tracing::error!("bootstrap default workspace: {e}");
        }
    }

    pub fn bootstrap_persistent(&self) {
        let Some(base) = &self.workspace_base else {
            self.bootstrap_default();
            return;
        };
        match crate::workspace_store::discover(base) {
            Ok(workspaces) if !workspaces.is_empty() => {
                for ws in workspaces {
                    if let Err(e) = self.register_workspace(
                        ws.id,
                        ws.name,
                        ws.root,
                        ws.repos,
                        ws.packages,
                        ws.tests,
                        ws.crons,
                        crate::workspace_store::leader_names(&ws.agents),
                    ) {
                        tracing::warn!("load workspace: {e}");
                    }
                }
            }
            Ok(_) => self.bootstrap_default(),
            Err(e) => tracing::error!("discover workspaces: {e:#}"),
        }
    }

    pub fn snapshot(&self) -> StateSnapshot {
        let s = self.state.lock().unwrap();
        StateSnapshot {
            workspaces: s.workspaces.clone(),
            tabs: s.tabs.clone(),
            panes: s.panes.clone(),
            layouts: s.layouts.clone(),
        }
    }

    /* ---------------------------- workspaces ---------------------------- */

    pub fn create_workspace(
        &self,
        name: Option<String>,
        root: Option<PathBuf>,
    ) -> Result<String, SessionError> {
        if root.is_none() {
            if let Some(base) = &self.workspace_base {
                let requested = name.unwrap_or_else(|| "Workspace".into());
                let ws = crate::workspace_store::create(base, &requested)
                    .map_err(|e| SessionError::Spawn(format!("create workspace: {e:#}")))?;
                return self.register_workspace(
                    ws.id,
                    ws.name,
                    ws.root,
                    ws.repos,
                    ws.packages,
                    ws.tests,
                    ws.crons,
                    crate::workspace_store::leader_names(&ws.agents),
                );
            }
        }
        let root = match root {
            Some(p) => self.validate_root(&p)?,
            None => self.home.clone(),
        };
        let mut s = self.state.lock().unwrap();
        s.next_ws += 1;
        let id = format!("ws{}", s.next_ws);
        drop(s);
        self.register_workspace(
            id,
            name.unwrap_or_else(|| "workspace".into()),
            root,
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn register_workspace(
        &self,
        ws_id: String,
        name: String,
        root: PathBuf,
        repos: Vec<crate::workspace_store::RepoDef>,
        packages: Vec<crate::workspace_store::PackageDecl>,
        tests: Vec<crate::workspace_store::TestDef>,
        crons: Vec<crate::workspace_store::CronDef>,
        leaders: Vec<String>,
    ) -> Result<String, SessionError> {
        let (ws_id, tab_id) = {
            let mut s = self.state.lock().unwrap();
            if s.workspaces.iter().any(|w| w.id == ws_id) {
                return Err(SessionError::BadRequest(format!(
                    "duplicate workspace {ws_id}"
                )));
            }
            let number = (1..)
                .find(|n| !s.workspaces.iter().any(|w| w.number == *n))
                .unwrap();
            s.workspaces.push(Workspace {
                id: ws_id.clone(),
                number,
                name,
                root: root.display().to_string(),
                repos,
                packages,
                tests,
                crons,
                cron_runs: Vec::new(),
                leaders,
                pkg_sync: None,
            });
            s.next_tab += 1;
            let tab_id = format!("t{}", s.next_tab);
            s.tabs.push(Tab {
                id: tab_id.clone(),
                workspace_id: ws_id.clone(),
                name: "shell".into(),
                focused_pane_id: None,
            });
            (ws_id, tab_id)
        };

        // Seed the first terminal (cwd defaults to the workspace root); a
        // workspace whose shell fails to spawn is still usable (empty tab
        // with an add-pane prompt).
        if let Err(e) = self.open_pane(OpenPane {
            tab_id,
            kind: PaneKind::Terminal,
            cwd: None,
            url: None,
            target: None,
            agent: None,
            agent_name: None,
            subman_login: None,
        }) {
            tracing::warn!("seed terminal for {ws_id}: {e}");
            self.emit_state_changed("workspace_created");
        }
        Ok(ws_id)
    }

    /// Expand `~`, canonicalise + confine a workspace root: must be an
    /// existing directory under `fs_root` (the fs/git endpoints' contract,
    /// via the same `files::resolve` primitive).
    fn validate_root(&self, p: &Path) -> Result<PathBuf, SessionError> {
        let raw = p.display().to_string();
        let canon = crate::files::resolve(&self.fs_root, &raw).map_err(|e| {
            SessionError::BadRequest(match e {
                crate::files::FsError::NotFound(p) => format!("root not found: {p}"),
                crate::files::FsError::Forbidden(p) => {
                    format!("root is outside the allowed file root: {p}")
                }
                crate::files::FsError::Io(m) => format!("root {raw}: {m}"),
            })
        })?;
        if !canon.is_dir() {
            return Err(SessionError::BadRequest(format!(
                "root {raw} is not a directory"
            )));
        }
        Ok(canon)
    }

    pub fn close_workspace(&self, id: &str) -> Result<(), SessionError> {
        let (doomed, root) = {
            let s = self.state.lock().unwrap();
            let root = s
                .workspaces
                .iter()
                .find(|w| w.id == id)
                .map(|w| PathBuf::from(&w.root))
                .ok_or_else(|| SessionError::NotFound(format!("workspace {id}")))?;
            let doomed: Vec<String> = s
                .panes
                .iter()
                .filter(|p| p.workspace_id == id)
                .map(|p| p.id.clone())
                .collect();
            (doomed, root)
        };
        self.kill_panes(&doomed);
        if let Some(base) = &self.workspace_base {
            crate::workspace_store::delete(base, &root)
                .map_err(|e| SessionError::Spawn(format!("delete workspace: {e:#}")))?;
        }
        let was_last = {
            let mut s = self.state.lock().unwrap();
            s.workspaces.retain(|w| w.id != id);
            let tab_ids: Vec<String> = s
                .tabs
                .iter()
                .filter(|t| t.workspace_id == id)
                .map(|t| t.id.clone())
                .collect();
            s.tabs.retain(|t| t.workspace_id != id);
            for tid in &tab_ids {
                s.layouts.remove(tid);
            }
            s.panes.retain(|p| p.workspace_id != id);
            s.workspaces.is_empty()
        };
        if was_last {
            self.bootstrap_default();
        }
        self.emit_state_changed("workspace_closed");
        Ok(())
    }

    /// Persist first, then believe it. `write_identity` re-reads and rewrites
    /// the whole `workspace.wcl`, so it is both slow and fallible: doing it
    /// under the state lock blocks every `snapshot()` in the process on a
    /// read-parse-write-rename chain, and doing it after the in-memory
    /// assignment leaves a refused rename showing in the only copy the UI
    /// ever reads.
    pub fn rename_workspace(&self, id: &str, name: String) -> Result<(), SessionError> {
        // Held across the write *and* the assignment, so the two steps are one
        // unit against a concurrent rename. Readers never touch it.
        let _identity = self.identity.lock().unwrap();
        let root = {
            let s = self.state.lock().unwrap();
            let ws = s
                .workspaces
                .iter()
                .find(|w| w.id == id)
                .ok_or_else(|| SessionError::NotFound(format!("workspace {id}")))?;
            ws.root.clone()
        };
        if self.workspace_base.is_some() {
            // Identity-only rewrite: agent definitions live on disk, not
            // in the in-memory Workspace, and must survive a rename.
            crate::workspace_store::write_identity(Path::new(&root), id, &name)
                .map_err(|e| SessionError::Spawn(format!("save workspace: {e:#}")))?;
        }
        {
            let mut s = self.state.lock().unwrap();
            // Re-validate: the workspace can close while the file is written.
            let ws = s
                .workspaces
                .iter_mut()
                .find(|w| w.id == id)
                .ok_or_else(|| SessionError::NotFound(format!("workspace {id}")))?;
            ws.name = name;
        }
        self.emit_state_changed("workspace_renamed");
        Ok(())
    }

    /// Fallback target for agent commands that arrive without a workspace id
    /// (e.g. `webui open` from a shell that isn't a pane). Private since #37:
    /// its one caller now asks for [`Self::reveal_web`], which owns the
    /// fallback.
    fn first_workspace_id(&self) -> Option<String> {
        let s = self.state.lock().unwrap();
        s.workspaces.first().map(|w| w.id.clone())
    }

    pub fn workspace_number(&self, id: &str) -> Option<u32> {
        let s = self.state.lock().unwrap();
        s.workspaces.iter().find(|w| w.id == id).map(|w| w.number)
    }

    /// The workspace's isolated X display number, for `DISPLAY=:N` in
    /// spawned-process env. None when per-workspace desktops aren't enabled
    /// (dev outside the container — the host's own DISPLAY must win).
    pub fn display_number(&self, id: &str) -> Option<u32> {
        self.desktop_enabled
            .then(|| self.workspace_number(id))
            .flatten()
    }

    /// The workspace a tab belongs to. Used by the API-grant policy layer to
    /// decide whether a tab-keyed request stays inside an agent's scope.
    pub fn tab_workspace(&self, tab_id: &str) -> Option<String> {
        let s = self.state.lock().unwrap();
        s.tabs
            .iter()
            .find(|t| t.id == tab_id)
            .map(|t| t.workspace_id.clone())
    }

    /// The workspace a pane belongs to (same use as [`Self::tab_workspace`]).
    pub fn pane_workspace(&self, pane_id: &str) -> Option<String> {
        let s = self.state.lock().unwrap();
        s.panes
            .iter()
            .find(|p| p.id == pane_id)
            .map(|p| p.workspace_id.clone())
    }

    pub fn workspace_root(&self, id: &str) -> Option<PathBuf> {
        let s = self.state.lock().unwrap();
        s.workspaces
            .iter()
            .find(|w| w.id == id)
            .map(|w| PathBuf::from(&w.root))
    }

    /// Git credential env for a process spawned into this workspace, built
    /// from the repo blocks already cached on the snapshot. Every spawn path
    /// (terminal panes, agent panes, headless agents) injects it so the git
    /// commands the session runs *itself* authenticate the same way the
    /// bridge's own clone/fetch do. Unknown workspace = no env.
    pub fn workspace_git_env(&self, workspace_id: &str) -> Vec<(String, String)> {
        let repos = {
            let s = self.state.lock().unwrap();
            match s.workspaces.iter().find(|w| w.id == workspace_id) {
                Some(ws) => ws.repos.clone(),
                None => return Vec::new(),
            }
        };
        crate::gitrepo::workspace_cred_env(&self.gitcred_dir, workspace_id, &repos)
    }

    /// Re-read the workspace's repo definitions from workspace.wcl into the
    /// snapshot and notify clients. Called after every repo mutation.
    pub fn refresh_workspace_repos(&self, id: &str) {
        let Some(root) = self.workspace_root(id) else {
            return;
        };
        let repos = if root.join("workspace.wcl").is_file() {
            match crate::workspace_store::read(&root) {
                Ok(ws) => ws.repos,
                Err(e) => {
                    tracing::warn!(workspace = %id, "refresh repos: {e:#}");
                    return;
                }
            }
        } else {
            Vec::new()
        };
        {
            let mut s = self.state.lock().unwrap();
            let Some(ws) = s.workspaces.iter_mut().find(|w| w.id == id) else {
                return;
            };
            ws.repos = repos;
        }
        self.emit_state_changed("repos_changed");
    }

    /// Re-read the workspace's package declarations from workspace.wcl into
    /// the snapshot and notify clients. Called after every package mutation.
    pub fn refresh_workspace_packages(&self, id: &str) {
        let Some(root) = self.workspace_root(id) else {
            return;
        };
        let packages = if root.join("workspace.wcl").is_file() {
            match crate::workspace_store::read(&root) {
                Ok(ws) => ws.packages,
                Err(e) => {
                    tracing::warn!(workspace = %id, "refresh packages: {e:#}");
                    return;
                }
            }
        } else {
            Vec::new()
        };
        {
            let mut s = self.state.lock().unwrap();
            let Some(ws) = s.workspaces.iter_mut().find(|w| w.id == id) else {
                return;
            };
            ws.packages = packages;
        }
        self.emit_state_changed("packages_changed");
    }

    /// Re-read the workspace's test definitions from workspace.wcl into the
    /// snapshot and notify clients. Called after every test-def mutation.
    pub fn refresh_workspace_tests(&self, id: &str) {
        let Some(root) = self.workspace_root(id) else {
            return;
        };
        let tests = if root.join("workspace.wcl").is_file() {
            match crate::workspace_store::read(&root) {
                Ok(ws) => ws.tests,
                Err(e) => {
                    tracing::warn!(workspace = %id, "refresh tests: {e:#}");
                    return;
                }
            }
        } else {
            Vec::new()
        };
        {
            let mut s = self.state.lock().unwrap();
            let Some(ws) = s.workspaces.iter_mut().find(|w| w.id == id) else {
                return;
            };
            ws.tests = tests;
        }
        self.emit_state_changed("tests_changed");
    }

    /// Re-read the workspace's cron job definitions from workspace.wcl into
    /// the snapshot and notify clients. Called after every cron-def mutation.
    pub fn refresh_workspace_crons(&self, id: &str) {
        let Some(root) = self.workspace_root(id) else {
            return;
        };
        let crons = if root.join("workspace.wcl").is_file() {
            match crate::workspace_store::read(&root) {
                Ok(ws) => ws.crons,
                Err(e) => {
                    tracing::warn!(workspace = %id, "refresh crons: {e:#}");
                    return;
                }
            }
        } else {
            Vec::new()
        };
        {
            let mut s = self.state.lock().unwrap();
            let Some(ws) = s.workspaces.iter_mut().find(|w| w.id == id) else {
                return;
            };
            ws.crons = crons;
        }
        self.emit_state_changed("crons_changed");
    }

    /// Record a cron job's last-run outcome (live state shown in the
    /// workspace settings section; replaced per job name).
    pub fn set_cron_run(&self, id: &str, status: crate::cron::CronRunStatus) {
        {
            let mut s = self.state.lock().unwrap();
            let Some(ws) = s.workspaces.iter_mut().find(|w| w.id == id) else {
                return;
            };
            match ws.cron_runs.iter_mut().find(|r| r.name == status.name) {
                Some(slot) => *slot = status,
                None => ws.cron_runs.push(status),
            }
        }
        self.emit_state_changed("cron_run");
    }

    /// Re-read the workspace's leader agent names from workspace.wcl into
    /// the snapshot and notify clients. Called after agent-def mutations.
    pub fn refresh_workspace_agents(&self, id: &str) {
        let Some(root) = self.workspace_root(id) else {
            return;
        };
        let leaders = if root.join("workspace.wcl").is_file() {
            match crate::workspace_store::read(&root) {
                Ok(ws) => crate::workspace_store::leader_names(&ws.agents),
                Err(e) => {
                    tracing::warn!(workspace = %id, "refresh agents: {e:#}");
                    return;
                }
            }
        } else {
            Vec::new()
        };
        {
            let mut s = self.state.lock().unwrap();
            let Some(ws) = s.workspaces.iter_mut().find(|w| w.id == id) else {
                return;
            };
            ws.leaders = leaders;
        }
        self.emit_state_changed("agents_changed");
    }

    /// Record the workspace's last package-sync outcome (live state shown in
    /// the Packages panel; how boot-reconcile failures surface).
    pub fn set_pkg_sync(&self, id: &str, status: PkgSyncStatus) {
        {
            let mut s = self.state.lock().unwrap();
            let Some(ws) = s.workspaces.iter_mut().find(|w| w.id == id) else {
                return;
            };
            ws.pkg_sync = Some(status);
        }
        self.emit_state_changed("pkg_sync");
    }

    pub fn attached_agent_pane(&self, workspace_id: &str, pid: u32) -> Option<Pane> {
        let s = self.state.lock().unwrap();
        s.panes
            .iter()
            .find(|pane| pane.workspace_id == workspace_id && pane.agent_session_pid == Some(pid))
            .cloned()
    }

    /// Which workspace owns X display `:n`. Private since #37: the desktop
    /// watcher's only use of it is the first step of [`Self::reveal_desktop`].
    fn workspace_for_number(&self, n: u32) -> Option<String> {
        let s = self.state.lock().unwrap();
        s.workspaces
            .iter()
            .find(|w| w.number == n)
            .map(|w| w.id.clone())
    }

    /* ------------------------------- tabs -------------------------------- */

    /// Operations addressed at a tab that already exists — see [`TabRef`].
    /// Creation stays on `Sessions` because it has no id to address yet.
    pub fn tab<'a>(&'a self, tab_id: &'a str) -> TabRef<'a> {
        TabRef {
            sessions: self,
            id: tab_id,
        }
    }

    pub fn create_tab(
        &self,
        workspace_id: &str,
        name: Option<String>,
    ) -> Result<String, SessionError> {
        let tab_id = {
            let mut s = self.state.lock().unwrap();
            if !s.workspaces.iter().any(|w| w.id == workspace_id) {
                return Err(SessionError::NotFound(format!("workspace {workspace_id}")));
            }
            s.next_tab += 1;
            let tab_id = format!("t{}", s.next_tab);
            let count = s
                .tabs
                .iter()
                .filter(|t| t.workspace_id == workspace_id)
                .count();
            s.tabs.push(Tab {
                id: tab_id.clone(),
                workspace_id: workspace_id.to_string(),
                name: name.unwrap_or_else(|| format!("tab {}", count + 1)),
                focused_pane_id: None,
            });
            tab_id
        };
        self.emit_state_changed("tab_created");
        Ok(tab_id)
    }

    /* ------------------------------- panes ------------------------------- */

    /// Operations addressed at a pane that already exists — see [`PaneRef`].
    /// Opening one stays on `Sessions`: it mints the id, and it is one of the
    /// two methods here that hold real behaviour.
    pub fn pane<'a>(&'a self, pane_id: &'a str) -> PaneRef<'a> {
        PaneRef {
            sessions: self,
            id: pane_id,
        }
    }

    pub fn open_pane(&self, req: OpenPane) -> Result<Pane, SessionError> {
        let attached_agent = req.agent.as_deref().and_then(parse_attach_agent);
        if let Some(agent) = &req.agent {
            if attached_agent.is_none() && !HARNESSES.contains(&agent.as_str()) {
                return Err(SessionError::BadRequest(format!(
                    "unknown agent harness '{agent}'"
                )));
            }
            if req.kind != PaneKind::Terminal {
                return Err(SessionError::BadRequest(
                    "agent panes must be terminals".into(),
                ));
            }
        }
        if let Some(login) = &req.subman_login {
            // zai is deliberately absent: its "login" is an API key, handled
            // by the HTTP route — there is no interactive flow to host.
            if !LOGIN_PROVIDERS.contains(&login.provider.as_str()) {
                return Err(SessionError::BadRequest(format!(
                    "unknown login provider '{}'",
                    login.provider
                )));
            }
            if !is_kebab_name(&login.name) {
                return Err(SessionError::BadRequest(format!(
                    "invalid account name '{}'",
                    login.name
                )));
            }
            if req.agent.is_some() || req.kind != PaneKind::Terminal {
                return Err(SessionError::BadRequest(
                    "login panes must be plain terminals".into(),
                ));
            }
        }

        // Reserve the pane against the tab, but spawn the PTY outside the lock.
        let pane = {
            let mut s = self.state.lock().unwrap();
            let tab = s
                .tabs
                .iter()
                .find(|t| t.id == req.tab_id)
                .ok_or_else(|| SessionError::NotFound(format!("tab {}", req.tab_id)))?;
            let workspace_id = tab.workspace_id.clone();
            let ws_root = s
                .workspaces
                .iter()
                .find(|w| w.id == workspace_id)
                .map(|w| PathBuf::from(&w.root));
            s.next_pane += 1;
            let id = format!("p{}", s.next_pane);
            let cwd = match req.kind {
                PaneKind::Terminal | PaneKind::Files => Some(
                    req.cwd
                        .clone()
                        .or(ws_root)
                        .unwrap_or_else(|| self.home.clone())
                        .display()
                        .to_string(),
                ),
                _ => None,
            };
            let url = match req.kind {
                PaneKind::Web => Some(req.url.clone().unwrap_or_default()),
                _ => None,
            };
            let title = match (&req.agent, &req.subman_login) {
                (Some(_), _) if attached_agent.is_some() => match &req.agent_name {
                    // A definition-tagged session: its name is what the user
                    // spawned and what stays true across a respawn.
                    Some(name) => name.clone(),
                    // Untagged session (a hand-run harness): the pid is what
                    // distinguishes two panes on the same harness.
                    None => {
                        let (harness, pid) = attached_agent.as_ref().unwrap();
                        format!("{harness} · {pid}")
                    }
                },
                (Some(agent), _) => agent.clone(),
                (None, Some(login)) => format!("login: {}", login.provider),
                (None, None) => default_title(req.kind, url.as_deref(), &self.shell),
            };
            Pane {
                id,
                workspace_id,
                tab_id: req.tab_id.clone(),
                kind: req.kind,
                title,
                cwd,
                url,
                agent: attached_agent
                    .as_ref()
                    .map(|v| v.0.clone())
                    .or_else(|| req.agent.clone()),
                agent_name: req.agent_name.clone(),
                // aciddog-run's initial state is `working` until the harness
                // settles; the monitor task corrects this shortly.
                agent_state: req.agent.as_ref().map(|_| "working".to_string()),
                agent_session_pid: attached_agent.as_ref().map(|v| v.1),
                // Filled by the monitor task's session.info fetch.
                agent_model: None,
                agent_subscription: None,
            }
        };

        let pty = if req.kind == PaneKind::Terminal {
            // The workspace root is both where a pane falls back to and what
            // the spawn is confined to (#25). A pane whose requested cwd has
            // stopped being a directory lands in its own workspace rather than
            // in the bridge's home, which is *above* that root and so would be
            // refused — and `/` under supervisord is what the confinement
            // exists to keep a session out of (t-5fc2a90076df).
            let root = self.workspace_root(&pane.workspace_id);
            let cwd = PathBuf::from(pane.cwd.as_deref().unwrap());
            let cwd = if cwd.is_dir() {
                cwd
            } else {
                root.clone().unwrap_or_else(|| self.home.clone())
            };
            let (program, args) = match (&req.agent, &req.subman_login) {
                (Some(_), _) if attached_agent.is_some() => (
                    self.aciddog_run_bin.as_str(),
                    vec![
                        "attach".to_string(),
                        "--session".to_string(),
                        attached_agent.as_ref().unwrap().1.to_string(),
                    ],
                ),
                (Some(harness), _) => (
                    self.aciddog_run_bin.as_str(),
                    vec!["run".to_string(), harness.clone()],
                ),
                (None, Some(login)) => (
                    self.subman_bin.as_str(),
                    vec![
                        "login".to_string(),
                        login.provider.clone(),
                        "--name".to_string(),
                        login.name.clone(),
                    ],
                ),
                (None, None) => (self.shell.as_str(), Vec::new()),
            };
            let chat_log_dir = req
                .agent
                .as_ref()
                .and_then(|_| self.workspace_root(&pane.workspace_id))
                .map(|root| root.join(".aciddog/chat-logs"));
            // Agent panes and plain terminals alike: a human in a workspace
            // terminal hits the same "could not read Username" wall an agent
            // does, and both come through here.
            let git_env = self.workspace_git_env(&pane.workspace_id);
            // The five values `workspace_spawn::WorkspaceEnv::new` takes, all
            // of them already the store's own knowledge (#25). Deliberately
            // *not* `WorkspaceEnv::resolve`: that reads an `AppState` and
            // awaits the workspace's desktop, and this store has neither — it
            // has no `async fn` at all, which is what structurally guarantees
            // its std mutexes are never held across an await. Nothing is lost:
            // a pane's desktop is ensured by its own path (agent panes on
            // open, shells from the container bashrc's `webui display`).
            let path = crate::workspace_spawn::child_path(None);
            // Through the seam, never `PtySession::spawn` directly: what a
            // pane runs is a decision this function makes, and the fork is
            // the host's business (#17).
            match self.pty_host.spawn(PtySpawn {
                pane_id: pane.id.clone(),
                workspace_id: &pane.workspace_id,
                workspace_root: root.as_deref().unwrap_or(&cwd),
                display: self.display_number(&pane.workspace_id),
                path: &path,
                program,
                args: &args,
                cwd: &cwd,
                chat_log_dir: chat_log_dir.as_deref(),
                extra_env: &git_env,
                scrollback: self.scrollback,
                exit_tx: self.exit_tx.clone(),
            }) {
                Ok(p) => Some(Arc::new(p)),
                Err(e) => return Err(SessionError::Spawn(e.to_string())),
            }
        } else {
            None
        };

        // Re-validate under the lock: the tab may have closed mid-spawn.
        {
            let mut s = self.state.lock().unwrap();
            if !s.tabs.iter().any(|t| t.id == req.tab_id) {
                if let Some(pty) = &pty {
                    pty.kill();
                }
                return Err(SessionError::NotFound(format!("tab {}", req.tab_id)));
            }

            let split_id = {
                s.next_split += 1;
                s.next_split
            };
            let new_layout = match s.layouts.remove(&req.tab_id) {
                None => LayoutNode::leaf(&pane.id),
                Some(tree) => {
                    // Explicit target, else the tab's focused pane, else the
                    // first leaf; fall back to splitting the first leaf
                    // row-wise when the target has vanished.
                    let (at, dir, pos) = match &req.target {
                        Some(t) => (t.pane_id.clone(), t.dir, t.position),
                        None => {
                            let focused = s
                                .tabs
                                .iter()
                                .find(|t| t.id == req.tab_id)
                                .and_then(|t| t.focused_pane_id.clone())
                                .filter(|p| tree.contains(p));
                            let at = focused.unwrap_or_else(|| tree.leaves()[0].to_string());
                            (at, Direction::Row, Position::After)
                        }
                    };
                    match tree.insert(&at, &pane.id, dir, pos, split_id) {
                        Ok(t) => t,
                        Err(tree) => {
                            let at = tree.leaves()[0].to_string();
                            tree.insert(&at, &pane.id, Direction::Row, Position::After, split_id)
                                .unwrap_or_else(|t| t)
                        }
                    }
                }
            };
            s.layouts.insert(req.tab_id.clone(), new_layout);
            s.panes.push(pane.clone());
            if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == req.tab_id) {
                tab.focused_pane_id = Some(pane.id.clone());
            }
        }

        if let Some(pty) = pty {
            // Agent panes get a monitor task that follows the aciddog-run
            // status socket; its lifetime is tied to the PTY's exit watch.
            if pane.agent.is_some() {
                let monitor_pid = pane.agent_session_pid.or_else(|| pty.child_pid());
                match (monitor_pid, tokio::runtime::Handle::try_current()) {
                    (Some(pid), Ok(handle)) => {
                        if let Some(sessions) = self.self_ref.upgrade() {
                            handle.spawn(crate::agentmon::monitor(
                                pane.id.clone(),
                                pid,
                                sessions,
                                pty.exited(),
                            ));
                        }
                    }
                    (None, _) => {
                        tracing::warn!(pane = %pane.id, "agent pane has no child pid; state untracked");
                    }
                    // No tokio runtime (sync unit tests): skip monitoring.
                    (_, Err(_)) => {}
                }
            }
            self.ptys.lock().unwrap().insert(pane.id.clone(), pty);
        }
        self.emit_state_changed("pane_opened");
        Ok(pane)
    }

    /// Move a pane within its tab or to another tab in the same workspace
    /// (`to_tab: None` → a fresh tab). Returns the destination tab id. Only
    /// the layout trees and the pane's `tab_id` change — the PTY (keyed by
    /// pane id) is untouched, so a moved terminal keeps running.
    pub fn move_pane(
        &self,
        pane_id: &str,
        to_tab: Option<&str>,
        target: Option<SplitTarget>,
    ) -> Result<String, SessionError> {
        let dest_tab_id = {
            let mut s = self.state.lock().unwrap();
            let pane = s
                .panes
                .iter()
                .find(|p| p.id == pane_id)
                .ok_or_else(|| SessionError::NotFound(format!("pane {pane_id}")))?;
            let source_tab_id = pane.tab_id.clone();
            let workspace_id = pane.workspace_id.clone();

            // Dropping a pane onto itself is a no-op.
            if target.as_ref().is_some_and(|t| t.pane_id == pane_id) {
                return Ok(source_tab_id);
            }

            let dest_tab_id = match to_tab {
                Some(id) => {
                    let tab = s
                        .tabs
                        .iter()
                        .find(|t| t.id == id)
                        .ok_or_else(|| SessionError::NotFound(format!("tab {id}")))?;
                    if tab.workspace_id != workspace_id {
                        // A terminal's env (HERDR_WORKSPACE_ID) and an agent's
                        // cwd are fixed at spawn; a cross-workspace move would
                        // leave them silently bound to the old workspace.
                        return Err(SessionError::BadRequest(
                            "cannot move a pane across workspaces".into(),
                        ));
                    }
                    id.to_string()
                }
                // Mint the tab inline (not via create_tab) so the whole move
                // is one mutation and one state_changed event.
                None => {
                    s.next_tab += 1;
                    let tab_id = format!("t{}", s.next_tab);
                    let count = s
                        .tabs
                        .iter()
                        .filter(|t| t.workspace_id == workspace_id)
                        .count();
                    s.tabs.push(Tab {
                        id: tab_id.clone(),
                        workspace_id: workspace_id.clone(),
                        name: format!("tab {}", count + 1),
                        focused_pane_id: None,
                    });
                    tab_id
                }
            };

            // Detach from the source tree; source focus falls to the neighbor.
            let neighbor = s
                .layouts
                .get(&source_tab_id)
                .and_then(|l| l.neighbor_of(pane_id).map(String::from));
            if let Some(tree) = s.layouts.remove(&source_tab_id) {
                if let (Some(tree), _) = tree.remove(pane_id) {
                    s.layouts.insert(source_tab_id.clone(), tree);
                }
            }
            if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == source_tab_id) {
                if tab.focused_pane_id.as_deref() == Some(pane_id) {
                    tab.focused_pane_id = neighbor;
                }
            }

            // Attach to the destination tree (same placement rules as
            // open_pane: explicit target, else focused pane, else first leaf;
            // fall back to the first leaf when the target has vanished).
            let split_id = {
                s.next_split += 1;
                s.next_split
            };
            let new_layout = match s.layouts.remove(&dest_tab_id) {
                None => LayoutNode::leaf(pane_id),
                Some(tree) => {
                    let (at, dir, pos) = match &target {
                        Some(t) => (t.pane_id.clone(), t.dir, t.position),
                        None => {
                            let focused = s
                                .tabs
                                .iter()
                                .find(|t| t.id == dest_tab_id)
                                .and_then(|t| t.focused_pane_id.clone())
                                .filter(|p| tree.contains(p));
                            let at = focused.unwrap_or_else(|| tree.leaves()[0].to_string());
                            (at, Direction::Row, Position::After)
                        }
                    };
                    match tree.insert(&at, pane_id, dir, pos, split_id) {
                        Ok(t) => t,
                        Err(tree) => {
                            let at = tree.leaves()[0].to_string();
                            tree.insert(&at, pane_id, Direction::Row, Position::After, split_id)
                                .unwrap_or_else(|t| t)
                        }
                    }
                }
            };
            s.layouts.insert(dest_tab_id.clone(), new_layout);

            if let Some(pane) = s.panes.iter_mut().find(|p| p.id == pane_id) {
                pane.tab_id = dest_tab_id.clone();
            }
            if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == dest_tab_id) {
                tab.focused_pane_id = Some(pane_id.to_string());
            }

            // A cross-tab move that emptied its source leaves pure residue —
            // close the tab (unlike close_pane, where the user may refill the
            // empty tab). The destination tab is in the same workspace, so
            // the workspace always keeps at least one tab.
            if dest_tab_id != source_tab_id && !s.panes.iter().any(|p| p.tab_id == source_tab_id) {
                s.tabs.retain(|t| t.id != source_tab_id);
                s.layouts.remove(&source_tab_id);
            }

            dest_tab_id
        };
        self.emit_state_changed("pane_moved");
        Ok(dest_tab_id)
    }

    /* ---------------------------- PTY plumbing --------------------------- */

    pub fn pty(&self, pane_id: &str) -> Option<Arc<PtySession>> {
        self.ptys.lock().unwrap().get(pane_id).cloned()
    }

    pub fn write_to_pane(&self, pane_id: &str, data: &[u8]) -> Result<(), SessionError> {
        let pty = self
            .pty(pane_id)
            .ok_or_else(|| SessionError::NotFound(format!("terminal pane {pane_id}")))?;
        pty.write_input(data)
            .map_err(|e| SessionError::BadRequest(format!("write to pane {pane_id}: {e}")))
    }

    /// Called by the reaper when a pane's shell exits — and also after an
    /// explicit close (kill → exit), so it must tolerate the pane being gone.
    pub fn handle_pane_exit(&self, pane_id: &str) {
        self.ptys.lock().unwrap().remove(pane_id);
        if self.remove_pane_from_state(pane_id) {
            self.bus
                .publish("pane_exited", serde_json::json!({ "pane_id": pane_id }));
            self.emit_state_changed("pane_exited");
        }
    }

    /* ------------------------- agent-driven panes ------------------------ */

    /// Show `url` in the workspace's web pane and tell the browsers to look at
    /// it. `workspace_id` is the caller's `HERDR_WORKSPACE_ID`, which is empty
    /// for a shell that is not a pane — hence the first-workspace fallback.
    ///
    /// One verb rather than the three calls `agent.rs` used to make (#37):
    /// picking the workspace, opening-or-reusing the pane and publishing the
    /// hint are one operation, and two of the three steps take the state lock,
    /// so the sequence belongs on the synchronous side of the seam. Note the
    /// hint is *not* optional decoration — the pane may have been created
    /// here, and nothing else tells a client to select it.
    pub fn reveal_web(&self, workspace_id: Option<&str>, url: &str) -> Result<(), SessionError> {
        let ws = match workspace_id.filter(|w| !w.is_empty()) {
            Some(w) => w.to_string(),
            None => self.first_workspace_id().ok_or_else(|| {
                SessionError::NotFound("no workspace to open a web pane in".into())
            })?,
        };
        let (tab_id, pane_id) = self.open_or_focus_web(&ws, url)?;
        self.emit_ui(serde_json::json!({
            "type": "ui.open_url",
            "url": url,
            "workspace_id": ws,
            "tab_id": tab_id,
            "pane_id": pane_id,
        }));
        Ok(())
    }

    /// Show the desktop of the workspace on X display `:display` and tell the
    /// browsers to look at it — the desktop counterpart of
    /// [`Self::reveal_web`], driven by `desktop-watch` seeing a new window.
    ///
    /// `NotFound` means the workspace has closed while its X server kept
    /// running, which is ordinary; the watcher treats it as such.
    pub fn reveal_desktop(&self, display: u32) -> Result<(), SessionError> {
        let ws = self
            .workspace_for_number(display)
            .ok_or_else(|| SessionError::NotFound(format!("workspace on display :{display}")))?;
        let (tab_id, pane_id) = self.open_or_focus_desktop(&ws)?;
        self.emit_ui(serde_json::json!({
            "type": "ui.open_desktop",
            "workspace_id": ws,
            "tab_id": tab_id,
            "pane_id": pane_id,
            "number": display,
        }));
        Ok(())
    }

    /// Reuse the workspace's web pane (updating its URL) or create a tab with
    /// one. Returns (tab_id, pane_id) for the focus hint.
    fn open_or_focus_web(
        &self,
        workspace_id: &str,
        url: &str,
    ) -> Result<(String, String), SessionError> {
        if let Some((tab_id, pane_id)) = self.find_pane_of_kind(workspace_id, PaneKind::Web) {
            {
                let mut s = self.state.lock().unwrap();
                if let Some(p) = s.panes.iter_mut().find(|p| p.id == pane_id) {
                    p.url = Some(url.to_string());
                }
                if let Some(t) = s.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.focused_pane_id = Some(pane_id.clone());
                }
            }
            self.emit_state_changed("web_pane_reused");
            return Ok((tab_id, pane_id));
        }
        let name = url_host(url).unwrap_or_else(|| "web".into());
        let tab_id = self.create_tab(workspace_id, Some(name))?;
        let pane = self.open_pane(OpenPane {
            tab_id: tab_id.clone(),
            kind: PaneKind::Web,
            cwd: None,
            url: Some(url.to_string()),
            target: None,
            agent: None,
            agent_name: None,
            subman_login: None,
        })?;
        Ok((tab_id, pane.id))
    }

    /// Reuse the workspace's desktop pane or create a tab with one.
    fn open_or_focus_desktop(&self, workspace_id: &str) -> Result<(String, String), SessionError> {
        if let Some((tab_id, pane_id)) = self.find_pane_of_kind(workspace_id, PaneKind::Desktop) {
            {
                let mut s = self.state.lock().unwrap();
                if let Some(t) = s.tabs.iter_mut().find(|t| t.id == tab_id) {
                    t.focused_pane_id = Some(pane_id.clone());
                }
            }
            self.emit_state_changed("desktop_pane_reused");
            return Ok((tab_id, pane_id));
        }
        let tab_id = self.create_tab(workspace_id, Some("desktop".into()))?;
        let pane = self.open_pane(OpenPane {
            tab_id: tab_id.clone(),
            kind: PaneKind::Desktop,
            cwd: None,
            url: None,
            target: None,
            agent: None,
            agent_name: None,
            subman_login: None,
        })?;
        Ok((tab_id, pane.id))
    }

    /* ------------------------------ helpers ------------------------------ */

    fn find_pane_of_kind(&self, workspace_id: &str, kind: PaneKind) -> Option<(String, String)> {
        let s = self.state.lock().unwrap();
        s.panes
            .iter()
            .find(|p| p.workspace_id == workspace_id && p.kind == kind)
            .map(|p| (p.tab_id.clone(), p.id.clone()))
    }

    /// Remove a pane from the model + its tab's layout; focus moves to the
    /// layout neighbor. Returns false when the pane was already gone.
    fn remove_pane_from_state(&self, pane_id: &str) -> bool {
        let mut s = self.state.lock().unwrap();
        let Some(pane) = s.panes.iter().find(|p| p.id == pane_id) else {
            return false;
        };
        let tab_id = pane.tab_id.clone();
        s.panes.retain(|p| p.id != pane_id);

        let neighbor = s
            .layouts
            .get(&tab_id)
            .and_then(|l| l.neighbor_of(pane_id).map(String::from));
        if let Some(tree) = s.layouts.remove(&tab_id) {
            if let (Some(tree), _) = tree.remove(pane_id) {
                s.layouts.insert(tab_id.clone(), tree);
            }
        }
        if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id) {
            if tab.focused_pane_id.as_deref() == Some(pane_id) {
                tab.focused_pane_id = neighbor;
            }
        }
        true
    }

    /// Kill the PTYs behind closed panes (outside the state lock).
    fn kill_panes(&self, pane_ids: &[String]) {
        let mut ptys = self.ptys.lock().unwrap();
        for id in pane_ids {
            if let Some(pty) = ptys.remove(id) {
                pty.kill();
            }
        }
    }

    /// Broadcast a `ui.*` focus hint onto the same bus the session events use.
    /// The event's `type` field is the topic (e.g. `ui.open_url`), so
    /// `@forge/client`'s `events.on('ui.open_url', …)` receives the whole
    /// payload.
    ///
    /// The two hints that name a tab and a pane this store just created are
    /// published by [`Self::reveal_web`] / [`Self::reveal_desktop`] (#37), so
    /// the only caller left outside is `ui.open_external` — a url that gets no
    /// pane at all and therefore has no session state to speak of.
    pub fn emit_ui(&self, event: serde_json::Value) {
        let topic = event
            .get("type")
            .and_then(|t| t.as_str())
            .unwrap_or("ui")
            .to_string();
        self.bus.publish(topic, event);
    }

    fn emit_state_changed(&self, reason: &str) {
        self.bus
            .publish("state_changed", serde_json::json!({ "reason": reason }));
    }
}

/// A tab that already exists, addressed by id (#37).
///
/// Every method here was a loose `Sessions::*_tab(tab_id, …)` with exactly one
/// caller — an axum handler that did nothing but forward the request fields.
/// They were **not** inlined into those handlers: each takes the state lock,
/// and a handler is `async`, so inlining would have put a std mutex inside a
/// future. Grouping keeps the lock on the synchronous side and still takes the
/// names off the store's own surface.
///
/// Holds no guard — only a borrow of the store and the id — so it is free to
/// build and safe to hold anywhere.
pub struct TabRef<'a> {
    sessions: &'a Sessions,
    id: &'a str,
}

impl TabRef<'_> {
    pub fn close(&self) -> Result<(), SessionError> {
        let tab_id = self.id;
        let (doomed, ws_id, ws_now_empty) = {
            let mut s = self.sessions.state.lock().unwrap();
            let Some(tab) = s.tabs.iter().find(|t| t.id == tab_id) else {
                return Err(SessionError::NotFound(format!("tab {tab_id}")));
            };
            let ws_id = tab.workspace_id.clone();
            s.tabs.retain(|t| t.id != tab_id);
            s.layouts.remove(tab_id);
            let doomed: Vec<String> = s
                .panes
                .iter()
                .filter(|p| p.tab_id == tab_id)
                .map(|p| p.id.clone())
                .collect();
            s.panes.retain(|p| p.tab_id != tab_id);
            let ws_now_empty = !s.tabs.iter().any(|t| t.workspace_id == ws_id);
            (doomed, ws_id, ws_now_empty)
        };
        self.sessions.kill_panes(&doomed);
        // Legacy transient mode: the last tab closes the workspace.
        if ws_now_empty && self.sessions.workspace_base.is_none() {
            let _ = self.sessions.close_workspace(&ws_id);
            return Ok(());
        }
        // A persistent workspace is allowed to sit with no tabs at all; the UI
        // offers to open one. Conjuring a replacement here used to spawn a tab
        // and a PTY *inside* the close request, so its `state_changed` events
        // raced the close's own refetch and the client could settle on the tab
        // it had just closed — a blank canvas that no later refresh repaired.
        self.sessions.emit_state_changed("tab_closed");
        Ok(())
    }

    pub fn rename(&self, name: String) -> Result<(), SessionError> {
        {
            let mut s = self.sessions.state.lock().unwrap();
            let tab = s
                .tabs
                .iter_mut()
                .find(|t| t.id == self.id)
                .ok_or_else(|| SessionError::NotFound(format!("tab {}", self.id)))?;
            tab.name = name;
        }
        self.sessions.emit_state_changed("tab_renamed");
        Ok(())
    }

    /// Resize one split of this tab's layout tree. Tab-keyed rather than
    /// pane-keyed because a split id is only unique within its own tree.
    pub fn set_ratio(&self, split_id: u64, ratio: f32) -> Result<(), SessionError> {
        {
            let mut s = self.sessions.state.lock().unwrap();
            let layout = s
                .layouts
                .get_mut(self.id)
                .ok_or_else(|| SessionError::NotFound(format!("tab {}", self.id)))?;
            if !layout.set_ratio(split_id, ratio) {
                return Err(SessionError::NotFound(format!("split {split_id}")));
            }
        }
        self.sessions.emit_state_changed("layout_ratio");
        Ok(())
    }
}

/// A pane that already exists, addressed by id (#37) — same bargain as
/// [`TabRef`], and the same reason these are not inlined into their callers.
///
/// Two families live here: the edits a browser asks for through
/// `routes/panes.rs`, and the three mirrors the agent monitor writes back.
/// They share a shape — find the pane, mutate under the lock, publish, and
/// tolerate the pane having vanished — because both race a pane close.
///
/// What is *not* here, and why: `open_pane` and `move_pane` mint or relocate
/// rather than address (and are the two methods that hold real behaviour), and
/// `pty`/`write_to_pane`/`handle_pane_exit` are pane-keyed but their callers
/// (`term.rs`, `routes/misc.rs`, `main.rs`) were outside #37's blast radius.
pub struct PaneRef<'a> {
    sessions: &'a Sessions,
    id: &'a str,
}

impl PaneRef<'_> {
    pub fn close(&self) -> Result<(), SessionError> {
        if !self.sessions.remove_pane_from_state(self.id) {
            return Err(SessionError::NotFound(format!("pane {}", self.id)));
        }
        self.sessions
            .kill_panes(std::slice::from_ref(&self.id.to_string()));
        self.sessions.emit_state_changed("pane_closed");
        Ok(())
    }

    pub fn rename(&self, title: String) -> Result<(), SessionError> {
        {
            let mut s = self.sessions.state.lock().unwrap();
            let pane = s
                .panes
                .iter_mut()
                .find(|p| p.id == self.id)
                .ok_or_else(|| SessionError::NotFound(format!("pane {}", self.id)))?;
            pane.title = title;
        }
        self.sessions.emit_state_changed("pane_renamed");
        Ok(())
    }

    pub fn focus(&self) -> Result<(), SessionError> {
        {
            let mut s = self.sessions.state.lock().unwrap();
            let tab_id = s
                .panes
                .iter()
                .find(|p| p.id == self.id)
                .map(|p| p.tab_id.clone())
                .ok_or_else(|| SessionError::NotFound(format!("pane {}", self.id)))?;
            if let Some(tab) = s.tabs.iter_mut().find(|t| t.id == tab_id) {
                tab.focused_pane_id = Some(self.id.to_string());
            }
        }
        self.sessions.emit_state_changed("pane_focused");
        Ok(())
    }

    pub fn set_url(&self, url: String) -> Result<(), SessionError> {
        {
            let mut s = self.sessions.state.lock().unwrap();
            let pane = s
                .panes
                .iter_mut()
                .find(|p| p.id == self.id)
                .ok_or_else(|| SessionError::NotFound(format!("pane {}", self.id)))?;
            if pane.kind != PaneKind::Web {
                return Err(SessionError::BadRequest(format!(
                    "pane {} is not a web pane",
                    self.id
                )));
            }
            pane.url = Some(url);
        }
        // URL changes are frequent (per navigation) and only matter to other
        // browsers on reconnect/refresh; still broadcast so they converge.
        self.sessions.emit_state_changed("pane_url");
        Ok(())
    }

    /* ---------------------- what the agent monitor sees ------------------- */

    /// Record an agent pane's state and broadcast it as an `agent_state`
    /// event. Idempotent and tolerant of a vanished pane (the monitor task
    /// races pane close, like the exit reaper does).
    pub fn set_agent_state(&self, state: &str) {
        {
            let mut s = self.sessions.state.lock().unwrap();
            let Some(pane) = s.panes.iter_mut().find(|p| p.id == self.id) else {
                return;
            };
            if pane.agent.is_none() || pane.agent_state.as_deref() == Some(state) {
                return;
            }
            pane.agent_state = Some(state.to_string());
        }
        // A dedicated event (not `state_changed`): badges want low latency
        // without triggering the debounced full-snapshot refetch.
        self.sessions.bus.publish(
            "agent_state",
            serde_json::json!({ "pane_id": self.id, "state": state }),
        );
    }

    /// Record the aciddog-run session a freshly spawned agent pane ended up
    /// owning. `attach:` panes know theirs from the spec, but `aciddog-run
    /// run` forks — the session host is the PTY child's child — so the
    /// monitor resolves it and reports it back here. Clients need it to reach
    /// the session's chat log and to send it messages.
    pub fn set_agent_session_pid(&self, pid: u32) {
        {
            let mut s = self.sessions.state.lock().unwrap();
            let Some(pane) = s.panes.iter_mut().find(|p| p.id == self.id) else {
                return;
            };
            if pane.agent.is_none() || pane.agent_session_pid == Some(pid) {
                return;
            }
            pane.agent_session_pid = Some(pid);
        }
        self.sessions.emit_state_changed("agent_session_pid");
    }

    /// Record an agent pane's session metadata (model/subscription from the
    /// monitor's session.info fetch — once per connection). Publishes
    /// `state_changed` so clients refetch the snapshot the badges read from.
    pub fn set_agent_meta(&self, model: Option<String>, subscription: Option<String>) {
        {
            let mut s = self.sessions.state.lock().unwrap();
            let Some(pane) = s.panes.iter_mut().find(|p| p.id == self.id) else {
                return;
            };
            if pane.agent.is_none()
                || (pane.agent_model == model && pane.agent_subscription == subscription)
            {
                return;
            }
            pane.agent_model = model;
            pane.agent_subscription = subscription;
        }
        self.sessions.emit_state_changed("agent_meta");
    }

    /// Test-only: flag a pane as an agent pane without spawning aciddog-run.
    #[cfg(test)]
    pub fn mark_agent_for_test(&self) {
        let mut s = self.sessions.state.lock().unwrap();
        if let Some(p) = s.panes.iter_mut().find(|p| p.id == self.id) {
            p.agent = Some("claude".into());
            p.agent_state = Some("working".into());
        }
    }
}

fn default_title(kind: PaneKind, url: Option<&str>, shell: &str) -> String {
    match kind {
        PaneKind::Terminal => shell.rsplit('/').next().unwrap_or("shell").to_string(),
        PaneKind::Desktop => "desktop".into(),
        PaneKind::Files => "files".into(),
        PaneKind::Web => url.and_then(url_host).unwrap_or_else(|| "web".into()),
    }
}

/// Best-effort host extraction for tab/pane titles (no URL crate dependency).
fn url_host(url: &str) -> Option<String> {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next()?.trim();
    let host = host.split('@').next_back()?.split(':').next()?;
    (!host.is_empty()).then(|| host.to_string())
}

#[cfg(test)]
mod tests {
    use super::fakepty::FakePtyHost;
    use super::*;

    /// The binaries a pane really would run. Naming them here is safe — and
    /// is the assertion subject of `agent_panes_spawn_the_runner_…` — only
    /// because every fixture below spawns through [`FakePtyHost`], which
    /// forks nothing. Before the seam these had to be `/bin/true`, since PATH
    /// resolves a bare name to the real binary and one `agent:` pane then
    /// daemonised a `claude` that outlived the test binary and was reaped by
    /// nothing (t-baa63c101d9f). That convention needed a source-text grep in
    /// `config.rs` to hold; the seam holds itself.
    const RUN_BIN: &str = "aciddog-run";
    const SUBMAN_BIN: &str = "aciddog-subman";

    /// The store as every test here gets it: real logic, no child processes.
    /// `home` and `fs_root` are `/` unless a test needs confinement.
    fn fake_store(
        home: PathBuf,
        fs_root: PathBuf,
        gitcred_dir: PathBuf,
        workspace_base: Option<PathBuf>,
    ) -> (Arc<Sessions>, Arc<FakePtyHost>) {
        let host = Arc::new(FakePtyHost::default());
        let (sessions, _exit_rx) = Sessions::with_pty_host(
            host.clone(),
            "/bin/sh".into(),
            4096,
            home,
            fs_root,
            RUN_BIN.into(),
            SUBMAN_BIN.into(),
            gitcred_dir,
            EventBus::new(),
            workspace_base,
            false,
        );
        (sessions, host)
    }

    fn make() -> Arc<Sessions> {
        with_host().0
    }

    fn with_host() -> (Arc<Sessions>, Arc<FakePtyHost>) {
        fake_store(
            PathBuf::from("/"),
            PathBuf::from("/"),
            PathBuf::from("/nonexistent-gitcred"),
            None,
        )
    }

    fn make_with_gitcred(gitcred_dir: PathBuf) -> Arc<Sessions> {
        fake_store(PathBuf::from("/"), PathBuf::from("/"), gitcred_dir, None).0
    }

    /// The one fixture that forks, asked for by name. Only
    /// `terminal_panes_spawn_with_the_workspace_git_credentials` uses it:
    /// that the credential env reaches the process on the far side of a real
    /// PTY is precisely what a fake cannot show. It opens plain terminals
    /// only, so the harness binaries are absolute and nonexistent — a spawn
    /// path a unit test does reach must fail closed rather than run
    /// something, the same rule `Config::for_tests` holds to.
    fn real_store_with_gitcred(gitcred_dir: PathBuf) -> Arc<Sessions> {
        let (sessions, _exit_rx) = Sessions::new(
            "/bin/sh".into(),
            4096,
            PathBuf::from("/"),
            PathBuf::from("/"),
            "/nonexistent/aciddog-run".into(),
            "/nonexistent/aciddog-subman".into(),
            gitcred_dir,
            EventBus::new(),
        );
        sessions
    }

    fn web_pane(s: &Sessions, tab_id: &str) -> Pane {
        s.open_pane(OpenPane {
            tab_id: tab_id.into(),
            kind: PaneKind::Web,
            cwd: None,
            url: Some("http://example.com/x".into()),
            target: None,
            agent: None,
            agent_name: None,
            subman_login: None,
        })
        .unwrap()
    }

    #[test]
    fn bootstrap_creates_ws_tab_and_terminal() {
        let s = make();
        s.bootstrap_default();
        let snap = s.snapshot();
        assert_eq!(snap.workspaces.len(), 1);
        assert_eq!(snap.workspaces[0].number, 1);
        assert_eq!(snap.tabs.len(), 1);
        assert_eq!(snap.panes.len(), 1);
        assert_eq!(snap.panes[0].kind, PaneKind::Terminal);
        assert!(snap.layouts.contains_key(&snap.tabs[0].id));
        assert!(s.pty(&snap.panes[0].id).is_some());
    }

    #[test]
    fn persistent_workspaces_reload_identity_and_name() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("workspaces");
        let make_persistent = || {
            fake_store(
                temp.path().to_path_buf(),
                temp.path().to_path_buf(),
                temp.path().join("gitcred"),
                Some(base.clone()),
            )
            .0
        };
        let first = make_persistent();
        first.bootstrap_persistent();
        let id = first.snapshot().workspaces[0].id.clone();
        first.rename_workspace(&id, "Remembered".into()).unwrap();
        drop(first);

        let second = make_persistent();
        second.bootstrap_persistent();
        let workspace = second.snapshot().workspaces[0].clone();
        assert_eq!(workspace.id, id);
        assert_eq!(workspace.name, "Remembered");
        assert!(Path::new(&workspace.root).join("workspace.wcl").is_file());
    }

    /// The rename is persisted before it is believed. `write_identity`
    /// re-reads and rewrites the whole `workspace.wcl`, so it can fail — and
    /// when it does the caller is told, which makes an in-memory name that
    /// already changed a lie no later read can correct (the snapshot is the
    /// only copy the UI ever sees).
    #[test]
    fn a_failed_persist_leaves_the_workspace_name_alone() {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().join("workspaces");
        let sessions = fake_store(
            temp.path().to_path_buf(),
            temp.path().to_path_buf(),
            temp.path().join("gitcred"),
            Some(base.clone()),
        )
        .0;
        sessions.bootstrap_persistent();
        let workspace = sessions.snapshot().workspaces[0].clone();
        let before = workspace.name.clone();

        // The root is gone, so the identity rewrite cannot land.
        std::fs::remove_dir_all(&workspace.root).unwrap();

        assert!(sessions
            .rename_workspace(&workspace.id, "Renamed".into())
            .is_err());
        assert_eq!(
            sessions.snapshot().workspaces[0].name,
            before,
            "a refused rename must not survive in memory"
        );
    }

    #[test]
    fn workspace_numbers_reuse_the_smallest_free() {
        let s = make();
        let w1 = s.create_workspace(None, None).unwrap();
        let w2 = s.create_workspace(None, None).unwrap();
        let _w3 = s.create_workspace(None, None).unwrap();
        assert_eq!(s.workspace_number(&w2), Some(2));
        s.close_workspace(&w2).unwrap();
        let w4 = s.create_workspace(None, None).unwrap();
        assert_eq!(s.workspace_number(&w4), Some(2));
        assert_eq!(s.workspace_for_number(1), Some(w1));
    }

    #[test]
    fn closing_last_workspace_recreates_a_default() {
        let s = make();
        s.bootstrap_default();
        let ws = s.snapshot().workspaces[0].id.clone();
        s.close_workspace(&ws).unwrap();
        let snap = s.snapshot();
        assert_eq!(snap.workspaces.len(), 1);
        assert_ne!(snap.workspaces[0].id, ws);
        assert_eq!(snap.panes.len(), 1);
    }

    #[test]
    fn closing_last_tab_closes_the_workspace() {
        let s = make();
        let _keep = s.create_workspace(None, None).unwrap();
        let ws = s.create_workspace(None, None).unwrap();
        let tab = s
            .snapshot()
            .tabs
            .iter()
            .find(|t| t.workspace_id == ws)
            .unwrap()
            .id
            .clone();
        s.tab(&tab).close().unwrap();
        let snap = s.snapshot();
        assert!(!snap.workspaces.iter().any(|w| w.id == ws));
        assert_eq!(snap.workspaces.len(), 1);
    }

    #[test]
    fn open_and_close_panes_maintain_layout_and_focus() {
        let s = make();
        let ws = s.create_workspace(None, None).unwrap();
        let snap = s.snapshot();
        let tab = snap.tabs[0].id.clone();
        let p1 = snap.panes[0].id.clone();
        assert_eq!(snap.workspaces[0].id, ws);

        let p2 = web_pane(&s, &tab);
        let snap = s.snapshot();
        assert_eq!(
            snap.layouts[&tab].leaves(),
            vec![p1.as_str(), p2.id.as_str()]
        );
        assert_eq!(
            snap.tabs[0].focused_pane_id.as_deref(),
            Some(p2.id.as_str())
        );

        // Closing the focused pane hands focus to its layout neighbor.
        s.pane(&p2.id).close().unwrap();
        let snap = s.snapshot();
        assert_eq!(snap.layouts[&tab].leaves(), vec![p1.as_str()]);
        assert_eq!(snap.tabs[0].focused_pane_id.as_deref(), Some(p1.as_str()));

        // Closing the last pane leaves an empty tab (add-pane prompt in UI).
        s.pane(&p1).close().unwrap();
        let snap = s.snapshot();
        assert!(!snap.layouts.contains_key(&tab));
        assert_eq!(snap.tabs.len(), 1);
    }

    #[test]
    fn split_targets_are_honored() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let snap = s.snapshot();
        let tab = snap.tabs[0].id.clone();
        let p1 = snap.panes[0].id.clone();
        let p2 = web_pane(&s, &tab);
        let p3 = s
            .open_pane(OpenPane {
                tab_id: tab.clone(),
                kind: PaneKind::Files,
                cwd: None,
                url: None,
                target: Some(SplitTarget {
                    pane_id: p1.clone(),
                    dir: Direction::Col,
                    position: Position::Before,
                }),
                agent: None,
                agent_name: None,
                subman_login: None,
            })
            .unwrap();
        let snap = s.snapshot();
        assert_eq!(
            snap.layouts[&tab].leaves(),
            vec![p3.id.as_str(), p1.as_str(), p2.id.as_str()]
        );
    }

    #[test]
    fn move_pane_within_tab_reorders_leaves() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let snap = s.snapshot();
        let tab = snap.tabs[0].id.clone();
        let p1 = snap.panes[0].id.clone();
        let p2 = web_pane(&s, &tab);
        let p3 = web_pane(&s, &tab);

        // Move p1 below p3: [p1 | p2 | p3] → [p2 | [p3 / p1]].
        let dest = s
            .move_pane(
                &p1,
                Some(&tab),
                Some(SplitTarget {
                    pane_id: p3.id.clone(),
                    dir: Direction::Col,
                    position: Position::After,
                }),
            )
            .unwrap();
        assert_eq!(dest, tab);
        let snap = s.snapshot();
        assert_eq!(
            snap.layouts[&tab].leaves(),
            vec![p2.id.as_str(), p3.id.as_str(), p1.as_str()]
        );
        assert_eq!(snap.tabs[0].focused_pane_id.as_deref(), Some(p1.as_str()));
    }

    #[test]
    fn move_pane_to_other_tab_updates_model_and_keeps_pty() {
        let s = make();
        let ws = s.create_workspace(None, None).unwrap();
        let snap = s.snapshot();
        let tab_a = snap.tabs[0].id.clone();
        let p1 = snap.panes[0].id.clone(); // terminal with a live PTY
        let p2 = web_pane(&s, &tab_a);
        let tab_b = s.create_tab(&ws, None).unwrap();
        let p3 = web_pane(&s, &tab_b);

        let dest = s.move_pane(&p1, Some(&tab_b), None).unwrap();
        assert_eq!(dest, tab_b);
        let snap = s.snapshot();
        let pane = snap.panes.iter().find(|p| p.id == p1).unwrap();
        assert_eq!(pane.tab_id, tab_b);
        assert_eq!(snap.layouts[&tab_a].leaves(), vec![p2.id.as_str()]);
        assert_eq!(
            snap.layouts[&tab_b].leaves(),
            vec![p3.id.as_str(), p1.as_str()]
        );
        let tab = snap.tabs.iter().find(|t| t.id == tab_b).unwrap();
        assert_eq!(tab.focused_pane_id.as_deref(), Some(p1.as_str()));
        let src = snap.tabs.iter().find(|t| t.id == tab_a).unwrap();
        assert_eq!(src.focused_pane_id.as_deref(), Some(p2.id.as_str()));
        assert!(s.pty(&p1).is_some(), "the moved pane's PTY must survive");
    }

    #[test]
    fn moving_last_pane_out_closes_the_source_tab() {
        let s = make();
        let ws = s.create_workspace(None, None).unwrap();
        let snap = s.snapshot();
        let tab_a = snap.tabs[0].id.clone();
        let p1 = snap.panes[0].id.clone();
        let tab_b = s.create_tab(&ws, None).unwrap();

        s.move_pane(&p1, Some(&tab_b), None).unwrap();
        let snap = s.snapshot();
        assert!(!snap.tabs.iter().any(|t| t.id == tab_a));
        assert!(!snap.layouts.contains_key(&tab_a));
        assert!(snap.workspaces.iter().any(|w| w.id == ws));
        assert_eq!(snap.layouts[&tab_b].leaves(), vec![p1.as_str()]);
    }

    #[test]
    fn move_pane_to_new_tab_creates_root_leaf() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let snap = s.snapshot();
        let tab_a = snap.tabs[0].id.clone();
        let p1 = snap.panes[0].id.clone();
        let p2 = web_pane(&s, &tab_a);

        let dest = s.move_pane(&p2.id, None, None).unwrap();
        assert_ne!(dest, tab_a);
        let snap = s.snapshot();
        assert!(snap.tabs.iter().any(|t| t.id == dest));
        assert_eq!(snap.layouts[&dest].leaves(), vec![p2.id.as_str()]);
        assert_eq!(snap.layouts[&tab_a].leaves(), vec![p1.as_str()]);
    }

    #[test]
    fn move_with_vanished_target_falls_back_to_first_leaf() {
        let s = make();
        let ws = s.create_workspace(None, None).unwrap();
        let snap = s.snapshot();
        let p1 = snap.panes[0].id.clone();
        let tab_b = s.create_tab(&ws, None).unwrap();
        let p2 = web_pane(&s, &tab_b);

        let dest = s
            .move_pane(
                &p1,
                Some(&tab_b),
                Some(SplitTarget {
                    pane_id: "vanished".into(),
                    dir: Direction::Col,
                    position: Position::Before,
                }),
            )
            .unwrap();
        assert_eq!(dest, tab_b);
        let snap = s.snapshot();
        assert_eq!(
            snap.layouts[&tab_b].leaves(),
            vec![p2.id.as_str(), p1.as_str()]
        );
    }

    #[test]
    fn move_onto_itself_is_a_noop() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let snap = s.snapshot();
        let tab = snap.tabs[0].id.clone();
        let p1 = snap.panes[0].id.clone();
        let before = snap.layouts[&tab].clone();

        let dest = s
            .move_pane(
                &p1,
                Some(&tab),
                Some(SplitTarget {
                    pane_id: p1.clone(),
                    dir: Direction::Row,
                    position: Position::After,
                }),
            )
            .unwrap();
        assert_eq!(dest, tab);
        assert_eq!(s.snapshot().layouts[&tab], before);
    }

    #[test]
    fn move_pane_validates_pane_tab_and_workspace() {
        let s = make();
        let _ws_a = s.create_workspace(None, None).unwrap();
        let snap = s.snapshot();
        let p1 = snap.panes[0].id.clone();
        let _ws_b = s.create_workspace(None, None).unwrap();
        let other_ws_tab = s.snapshot().tabs.last().unwrap().id.clone();

        assert!(matches!(
            s.move_pane("nope", None, None),
            Err(SessionError::NotFound(_))
        ));
        assert!(matches!(
            s.move_pane(&p1, Some("nope"), None),
            Err(SessionError::NotFound(_))
        ));
        assert!(matches!(
            s.move_pane(&p1, Some(&other_ws_tab), None),
            Err(SessionError::BadRequest(_))
        ));
    }

    #[test]
    fn set_ratio_and_pane_url_validate_targets() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let snap = s.snapshot();
        let tab = snap.tabs[0].id.clone();
        let p2 = web_pane(&s, &tab);

        let snap2 = s.snapshot();
        let LayoutNode::Split { id: split_id, .. } = snap2.layouts[&tab] else {
            panic!("root should be a split after the second pane");
        };
        assert!(s.tab(&tab).set_ratio(split_id, 0.3).is_ok());
        assert!(s.tab(&tab).set_ratio(99, 0.3).is_err());
        assert!(s.tab("nope").set_ratio(1, 0.3).is_err());

        assert!(s.pane(&p2.id).set_url("http://x".into()).is_ok());
        let term = snap.panes[0].id.clone();
        assert!(s.pane(&term).set_url("http://x".into()).is_err());
    }

    #[test]
    fn open_or_focus_web_reuses_then_creates() {
        let s = make();
        let ws = s.create_workspace(None, None).unwrap();
        let (tab_a, pane_a) = s.open_or_focus_web(&ws, "http://one.test").unwrap();
        let (tab_b, pane_b) = s.open_or_focus_web(&ws, "http://two.test/page").unwrap();
        assert_eq!((tab_a, pane_a.clone()), (tab_b, pane_b));
        let snap = s.snapshot();
        let pane = snap.panes.iter().find(|p| p.id == pane_a).unwrap();
        assert_eq!(pane.url.as_deref(), Some("http://two.test/page"));
        // The reused pane's tab was named from the first URL's host.
        assert!(snap.tabs.iter().any(|t| t.name == "one.test"));
    }

    #[test]
    fn handle_pane_exit_is_idempotent() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let pane = s.snapshot().panes[0].id.clone();
        s.handle_pane_exit(&pane);
        assert!(s.snapshot().panes.is_empty());
        s.handle_pane_exit(&pane); // second exit report: no panic, no change
        assert!(s.snapshot().panes.is_empty());
    }

    #[test]
    fn workspace_root_is_stored_and_seeds_pane_cwd() {
        let s = make();
        let ws = s
            .create_workspace(None, Some(PathBuf::from("/tmp")))
            .unwrap();
        let snap = s.snapshot();
        let workspace = snap.workspaces.iter().find(|w| w.id == ws).unwrap();
        assert_eq!(workspace.root, "/tmp");
        assert_eq!(snap.panes[0].cwd.as_deref(), Some("/tmp"));

        // Panes opened later without a cwd inherit the workspace root too.
        let tab = snap.tabs[0].id.clone();
        let p = s
            .open_pane(OpenPane {
                tab_id: tab,
                kind: PaneKind::Files,
                cwd: None,
                url: None,
                target: None,
                agent: None,
                agent_name: None,
                subman_login: None,
            })
            .unwrap();
        assert_eq!(p.cwd.as_deref(), Some("/tmp"));
    }

    #[test]
    fn workspace_root_is_validated() {
        let s = make();
        // Nonexistent path.
        assert!(matches!(
            s.create_workspace(None, Some(PathBuf::from("/nonexistent-aciddog"))),
            Err(SessionError::BadRequest(_))
        ));
        // A file, not a directory.
        assert!(matches!(
            s.create_workspace(None, Some(PathBuf::from("/etc/hostname"))),
            Err(SessionError::BadRequest(_))
        ));
        // Outside fs_root.
        let (confined, _host) = fake_store(
            PathBuf::from("/tmp"),
            PathBuf::from("/tmp"),
            PathBuf::from("/nonexistent-gitcred"),
            None,
        );
        assert!(matches!(
            confined.create_workspace(None, Some(PathBuf::from("/etc"))),
            Err(SessionError::BadRequest(_))
        ));
    }

    #[test]
    fn agent_pane_sets_metadata_and_validates_harness() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let tab = s.snapshot().tabs[0].id.clone();

        assert!(matches!(
            s.open_pane(OpenPane {
                tab_id: tab.clone(),
                kind: PaneKind::Terminal,
                cwd: None,
                url: None,
                target: None,
                agent: Some("rm -rf /".into()),
                agent_name: None,
                subman_login: None,
            }),
            Err(SessionError::BadRequest(_))
        ));
        assert!(matches!(
            s.open_pane(OpenPane {
                tab_id: tab.clone(),
                kind: PaneKind::Web,
                cwd: None,
                url: None,
                target: None,
                agent: Some("claude".into()),
                agent_name: None,
                subman_login: None,
            }),
            Err(SessionError::BadRequest(_))
        ));

        // A valid harness: the pane opens and carries the agent metadata.
        // Asserted unconditionally — an `Err(Spawn)` arm here would pass
        // whether the pane spawned nothing, a stub, or a real agent, which is
        // exactly how the leak hid. What it actually spawned is the subject
        // of `agent_panes_spawn_the_runner_with_the_harness`.
        let p = s
            .open_pane(OpenPane {
                tab_id: tab,
                kind: PaneKind::Terminal,
                cwd: None,
                url: None,
                target: None,
                agent: Some("claude".into()),
                agent_name: None,
                subman_login: None,
            })
            .unwrap();
        assert_eq!(p.agent.as_deref(), Some("claude"));
        assert_eq!(p.agent_state.as_deref(), Some("working"));
        assert_eq!(p.title, "claude");
    }

    #[test]
    fn attached_agent_pane_is_titled_by_its_definition_name() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let tab = s.snapshot().tabs[0].id.clone();

        let p = s
            .open_pane(OpenPane {
                tab_id: tab,
                kind: PaneKind::Terminal,
                cwd: None,
                url: None,
                target: None,
                agent: Some("attach:4242:claude".into()),
                agent_name: Some("aciddog-worker".into()),
                subman_login: None,
            })
            .unwrap();
        // The definition name is the title; the harness and the session pid
        // stay on the pane as their own fields (header chips).
        assert_eq!(p.title, "aciddog-worker");
        assert_eq!(p.agent_name.as_deref(), Some("aciddog-worker"));
        assert_eq!(p.agent.as_deref(), Some("claude"));
        assert_eq!(p.agent_session_pid, Some(4242));
    }

    #[test]
    fn attached_agent_pane_without_a_name_falls_back_to_harness_and_pid() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let tab = s.snapshot().tabs[0].id.clone();

        // A hand-run, untagged session has no name to show, and the pid is
        // the only thing telling two panes on one harness apart.
        let p = s
            .open_pane(OpenPane {
                tab_id: tab,
                kind: PaneKind::Terminal,
                cwd: None,
                url: None,
                target: None,
                agent: Some("attach:4242:claude".into()),
                agent_name: None,
                subman_login: None,
            })
            .unwrap();
        assert_eq!(p.title, "claude · 4242");
        assert!(p.agent_name.is_none());
    }

    /// What a pane actually runs — the decision `open_pane` makes and the
    /// only thing the old fixtures could not check, because the observable
    /// was the returned `Pane` and a pane that spawned `/bin/true` looks
    /// exactly like one that spawned the harness.
    #[test]
    fn agent_panes_spawn_the_runner_with_the_harness() {
        let (s, host) = with_host();
        let _ws = s
            .create_workspace(None, Some(PathBuf::from("/tmp")))
            .unwrap();
        let tab = s.snapshot().tabs[0].id.clone();

        // The seed terminal is the plain shell in the workspace root, with no
        // chat log: an agent pane differs in all three.
        let seeded = host.last();
        assert_eq!(seeded.command(), ["/bin/sh"]);
        assert_eq!(seeded.cwd, Path::new("/tmp"));
        assert!(seeded.chat_log_dir.is_none());

        s.open_pane(OpenPane {
            tab_id: tab.clone(),
            kind: PaneKind::Terminal,
            cwd: None,
            url: None,
            target: None,
            agent: Some("claude".into()),
            agent_name: None,
            subman_login: None,
        })
        .unwrap();
        let run = host.last();
        assert_eq!(run.command(), [RUN_BIN, "run", "claude"]);
        assert_eq!(run.cwd, Path::new("/tmp"));
        assert_eq!(
            run.chat_log_dir.as_deref(),
            Some(Path::new("/tmp/.aciddog/chat-logs"))
        );
        // Per-workspace desktops are off in this fixture, so nothing forces a
        // DISPLAY on the child and the host's own wins.
        assert_eq!(run.display, None);

        // An attach pane joins an existing session instead of starting one.
        s.open_pane(OpenPane {
            tab_id: tab,
            kind: PaneKind::Terminal,
            cwd: None,
            url: None,
            target: None,
            agent: Some("attach:4242:claude".into()),
            agent_name: None,
            subman_login: None,
        })
        .unwrap();
        assert_eq!(
            host.last().command(),
            [RUN_BIN, "attach", "--session", "4242"]
        );
    }

    /// Subscription logins are interactive OAuth flows, so they get a real
    /// terminal running subman — and both of their arguments are argv
    /// elements, which is why the validation refuses before the spawn rather
    /// than sanitizing.
    #[test]
    fn subman_login_panes_spawn_the_interactive_flow() {
        let (s, host) = with_host();
        let _ws = s.create_workspace(None, None).unwrap();
        let tab = s.snapshot().tabs[0].id.clone();
        let login = |provider: &str, name: &str| OpenPane {
            tab_id: tab.clone(),
            kind: PaneKind::Terminal,
            cwd: None,
            url: None,
            target: None,
            agent: None,
            agent_name: None,
            subman_login: Some(SubmanLogin {
                provider: provider.into(),
                name: name.into(),
            }),
        };

        let p = s.open_pane(login("claude", "work")).unwrap();
        assert_eq!(p.title, "login: claude");
        assert_eq!(
            host.last().command(),
            [SUBMAN_BIN, "login", "claude", "--name", "work"]
        );

        let spawned = host.spawns().len();
        // zai's "login" is an API key handled over HTTP: no flow to host.
        assert!(matches!(
            s.open_pane(login("zai", "work")),
            Err(SessionError::BadRequest(_))
        ));
        assert!(matches!(
            s.open_pane(login("claude", "--oops")),
            Err(SessionError::BadRequest(_))
        ));
        assert_eq!(
            host.spawns().len(),
            spawned,
            "a refused login must not reach the spawn"
        );
    }

    #[test]
    fn write_to_pane_reaches_the_pane_process() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let pane = s.snapshot().panes[0].id.clone();

        s.write_to_pane(&pane, b"echo hi\n").unwrap();
        s.write_to_pane(&pane, b"exit\n").unwrap();
        assert_eq!(
            s.pty(&pane).unwrap().recorded_input(),
            b"echo hi\nexit\n".to_vec()
        );
        // A pane with no terminal behind it is not found, not a silent no-op.
        assert!(matches!(
            s.write_to_pane("p-gone", b"x"),
            Err(SessionError::NotFound(_))
        ));
    }

    /// A refused spawn leaves no pane, no layout leaf and no PTY — and does
    /// not take the workspace with it: the seed terminal is best-effort
    /// (`register_workspace` warns and carries on, so the user gets an empty
    /// tab with an add-pane prompt), while an explicit open is an error.
    #[test]
    fn a_refused_spawn_leaves_the_workspace_usable() {
        let (s, host) = with_host();
        host.fail_next("openpty: no ptys left");
        let ws = s.create_workspace(None, None).unwrap();

        let snap = s.snapshot();
        assert!(snap.workspaces.iter().any(|w| w.id == ws));
        assert_eq!(snap.tabs.len(), 1);
        assert!(snap.panes.is_empty());
        assert!(!snap.layouts.contains_key(&snap.tabs[0].id));
        // The attempt is still recorded: what the store *tried* to run is
        // exactly what a refusal is about.
        assert_eq!(host.last().command(), ["/bin/sh"]);

        host.fail_next("openpty: no ptys left");
        assert!(matches!(
            s.open_pane(OpenPane {
                tab_id: snap.tabs[0].id.clone(),
                kind: PaneKind::Terminal,
                cwd: None,
                url: None,
                target: None,
                agent: None,
                agent_name: None,
                subman_login: None,
            }),
            Err(SessionError::Spawn(_))
        ));
        assert!(s.snapshot().panes.is_empty());
    }

    #[test]
    fn set_agent_state_updates_and_tolerates_missing_panes() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let snap = s.snapshot();
        let term = snap.panes[0].id.clone();

        // Non-agent pane: ignored.
        s.pane(&term).set_agent_state("idle");
        assert!(s.snapshot().panes[0].agent_state.is_none());

        // Vanished pane: no panic.
        s.pane("p-gone").set_agent_state("idle");

        // Agent pane: state recorded (fake the agent metadata directly since
        // spawning aciddog-run isn't possible in unit tests).
        {
            let mut st = s.state.lock().unwrap();
            let pane = st.panes.iter_mut().find(|p| p.id == term).unwrap();
            pane.agent = Some("claude".into());
            pane.agent_state = Some("working".into());
        }
        s.pane(&term).set_agent_state("blocked");
        let snap = s.snapshot();
        assert_eq!(snap.panes[0].agent_state.as_deref(), Some("blocked"));
        // Idempotent on repeat.
        s.pane(&term).set_agent_state("blocked");
        assert_eq!(
            s.snapshot().panes[0].agent_state.as_deref(),
            Some("blocked")
        );
    }

    #[test]
    fn set_agent_session_pid_records_the_resolved_session() {
        let s = make();
        let _ws = s.create_workspace(None, None).unwrap();
        let term = s.snapshot().panes[0].id.clone();

        // Non-agent pane: ignored (nothing else may claim the field).
        s.pane(&term).set_agent_session_pid(4242);
        assert!(s.snapshot().panes[0].agent_session_pid.is_none());
        // Vanished pane: no panic.
        s.pane("p-gone").set_agent_session_pid(4242);

        {
            let mut st = s.state.lock().unwrap();
            st.panes.iter_mut().find(|p| p.id == term).unwrap().agent = Some("claude".into());
        }
        // The monitor reports the pid it resolved from the process tree.
        s.pane(&term).set_agent_session_pid(4242);
        assert_eq!(s.snapshot().panes[0].agent_session_pid, Some(4242));
        s.pane(&term).set_agent_session_pid(4242); // idempotent
        assert_eq!(s.snapshot().panes[0].agent_session_pid, Some(4242));
    }

    #[test]
    fn attached_agent_lookup_is_scoped_by_workspace_and_pid() {
        let s = make();
        let ws = s.create_workspace(None, None).unwrap();
        let pane_id = s.snapshot().panes[0].id.clone();
        {
            let mut state = s.state.lock().unwrap();
            let pane = state
                .panes
                .iter_mut()
                .find(|pane| pane.id == pane_id)
                .unwrap();
            pane.agent = Some("claude".into());
            pane.agent_session_pid = Some(4242);
        }
        assert_eq!(s.attached_agent_pane(&ws, 4242).unwrap().id, pane_id);
        assert!(s.attached_agent_pane(&ws, 9).is_none());
        assert!(s.attached_agent_pane("another-workspace", 4242).is_none());
    }

    /// A github-token credential in a gitcred store, written directly (the
    /// store's own writer is private to gitcred).
    fn write_gh_cred(base: &Path, name: &str, secret: &str) {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("meta.json"),
            serde_json::json!({
                "version": 1, "name": name, "kind": "github_token",
                "username": null, "label": null, "created_at": 1,
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("secret"), secret).unwrap();
    }

    /// The same, for an ssh-key credential.
    fn write_ssh_cred(base: &Path, name: &str) {
        let dir = base.join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("meta.json"),
            serde_json::json!({
                "version": 1, "name": name, "kind": "ssh_key",
                "username": null, "label": null, "created_at": 1,
            })
            .to_string(),
        )
        .unwrap();
        std::fs::write(dir.join("secret"), "PEMDATA\n").unwrap();
    }

    /// A workspace with one https and one ssh repo, each naming a stored
    /// credential, plus the tempdir keeping the store alive. `build` picks
    /// the PTY host: the env-building assertion needs no child, the
    /// end-of-the-path one needs a real PTY.
    fn workspace_with_credentialed_repo(
        secret: &str,
        build: fn(PathBuf) -> Arc<Sessions>,
    ) -> (tempfile::TempDir, Arc<Sessions>, String) {
        let temp = tempfile::tempdir().unwrap();
        let gitcred = temp.path().join("gitcred");
        write_gh_cred(&gitcred, "gh", secret);
        write_ssh_cred(&gitcred, "key");
        let s = build(gitcred);
        s.register_workspace(
            "ws-git".into(),
            "git".into(),
            temp.path().to_path_buf(),
            vec![
                crate::workspace_store::RepoDef {
                    name: "core".into(),
                    url: "https://github.com/you/core.git".into(),
                    credential: Some("gh".into()),
                },
                crate::workspace_store::RepoDef {
                    name: "internal".into(),
                    url: "git@gitlab.internal:o/internal.git".into(),
                    credential: Some("key".into()),
                },
            ],
            Vec::new(),
            Vec::new(),
            Vec::new(),
            Vec::new(),
        )
        .unwrap();
        let pane = s.snapshot().panes[0].id.clone();
        (temp, s, pane)
    }

    #[test]
    fn workspace_git_env_is_built_from_the_cached_repo_blocks() {
        let (temp, s, _pane) = workspace_with_credentialed_repo("tok-123", make_with_gitcred);
        let env = s.workspace_git_env("ws-git");
        let get = |k: &str| env.iter().find(|(key, _)| key == k).map(|(_, v)| v.clone());
        assert_eq!(get("GIT_CONFIG_COUNT").unwrap(), "2");
        assert_eq!(
            get("GIT_CONFIG_KEY_0").unwrap(),
            "credential.https://github.com/you/core.git.helper"
        );
        assert_eq!(get("ACIDDOG_WS_GIT_USER_0").unwrap(), "x-access-token");
        assert_eq!(get("ACIDDOG_WS_GIT_PASS_0").unwrap(), "tok-123");
        // The ssh repo is scoped through the workspace's generated config,
        // named after the workspace id, and coexists with the https helpers.
        let cfg = temp.path().join("gitcred/ssh/ws-git.config");
        assert_eq!(
            get("GIT_SSH_COMMAND").unwrap(),
            format!("ssh -F '{}'", cfg.display())
        );
        assert!(std::fs::read_to_string(&cfg)
            .unwrap()
            .contains("Host gitlab.internal"));
        // An unknown workspace injects nothing rather than failing a spawn.
        assert!(s.workspace_git_env("no-such-workspace").is_empty());
        // A workspace with no repos at all keeps ambient auth.
        let plain = make();
        let ws = plain.create_workspace(None, None).unwrap();
        assert!(plain.workspace_git_env(&ws).is_empty());
    }

    /// The end of the pane path, and the reason the real adapter keeps a
    /// store-level test at all: the credential env really does reach the
    /// process on the other side of the PTY (agent panes and plain terminals
    /// share this spawn). A recorded `PtySpawn` would only prove the store
    /// *asked* for those pairs — `PtySession::spawn` applies them, guards
    /// them against the inherited set and hands them to a child, and none of
    /// that is above the seam.
    #[tokio::test]
    async fn terminal_panes_spawn_with_the_workspace_git_credentials() {
        let (_temp, s, pane_id) =
            workspace_with_credentialed_repo("tok-secret", real_store_with_gitcred);
        let pty = s.pty(&pane_id).expect("seeded terminal");
        let (_snap, mut rx, client) = pty.attach();
        // The marker is assembled from a variable so the PTY's echo of the
        // command line can't be mistaken for the shell's answer.
        pty.write_input(
            b"m=gitenv; printf '%s count=[%s] user=[%s] pass=[%s] ssh=[%s]\\n' \"$m\" \"$GIT_CONFIG_COUNT\" \"$ACIDDOG_WS_GIT_USER_0\" \"${ACIDDOG_WS_GIT_PASS_0:+set}\" \"$GIT_SSH_COMMAND\"; exit\n",
        )
        .unwrap();

        let mut seen = Vec::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while !String::from_utf8_lossy(&seen).contains("gitenv count=") {
            match tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("timed out waiting for the shell's env")
            {
                Ok(b) => seen.extend_from_slice(&b),
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
        let out = String::from_utf8_lossy(&seen);
        assert!(out.contains("count=[2]"), "{out}");
        assert!(out.contains("user=[x-access-token]"), "{out}");
        assert!(out.contains("pass=[set]"), "{out}");
        // The ssh side reaches the pane too, pointed at the generated config
        // rather than at one global `-i <key>`.
        assert!(out.contains("ssh=[ssh -F '"), "{out}");
        assert!(out.contains("ws-git.config']"), "{out}");
        pty.detach(client);
    }

    #[test]
    fn url_host_extracts_names() {
        assert_eq!(url_host("http://a.test/x?y#z"), Some("a.test".into()));
        assert_eq!(url_host("https://u:p@h.test:8080/"), Some("h.test".into()));
        assert_eq!(url_host("localhost:3000"), Some("localhost".into()));
        assert_eq!(url_host("://"), None);
    }
}
