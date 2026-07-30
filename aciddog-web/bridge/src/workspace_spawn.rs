//! One way to run something inside a workspace.
//!
//! Six sites start children into a workspace — the headless agent, mailbox
//! scripts, column scripts, cron scripts, test runs and a terminal or agent
//! **pane** — and each needs the same eight things: a working directory
//! confined to the workspace root, the
//! workspace's X display (started if it is not up), the workspace's repo
//! credential environment, the `~/.local/bin` PATH prepend, the `ACIDDOG_*`
//! task variables, a timeout, and the git-config guard applied **last**.
//! Before this module every site assembled that list by hand and no two got
//! the same subset right: only the agent spawn confined its directory, only
//! the agent spawn ensured the desktop, and the PATH prepend had *four*
//! different answers (now one: [`child_path`]). Worse, three of them had
//! independently split a builder function
//! out of their spawn purely so a test could read the env back without
//! starting a process — each citing a different one of the others as
//! precedent. That trick is stated once here instead: [`WorkspaceEnv::new`] is
//! the constructor that takes resolved values and [`WorkspaceEnv::resolve`] is
//! the one that reads `AppState`, so every caller's env is assertable through
//! the same seam. `new` is not test-only: the session store is synchronous and
//! holds no `AppState` — that is what structurally guarantees its std mutexes
//! are never held across an await — so the pane spawn passes the same five
//! values in by hand rather than resolving them (#25). The pane is also the
//! one site with no timeout: it outlives the request that opened it.
//!
//! The shape is a two-step build rather than a one-shot `run(command)`:
//!
//! 1. [`WorkspaceEnv::child`] applies the workspace's own environment and
//!    hands back a [`Child`]. Applying **first** is deliberate — whatever the
//!    caller sets afterwards wins, which is the rule `testrunner::host_child`
//!    already documents for a test definition's own `env` pairs.
//! 2. [`Child::finish`] seals it, and that is where the git-config guard goes
//!    on. A caller cannot get the built command out any other way, so it
//!    cannot forget the guard or run it too early.
//!
//! [`ChildCommand`] is a trait and not a concrete `tokio::process::Command`
//! because the PTY spawn builds a `portable_pty::CommandBuilder` instead, has
//! no async, and needs `gitcred::guard_pty_env` rather than
//! `guard_command_env` — a different type and a different guard call for the
//! same eight concerns. Implementing the trait for it is all that spawn needs
//! from this module. That is no longer hypothetical: #25 moved the terminal
//! and agent pane spawn (`sessions::pty`) onto it, which is the sixth site and
//! the one the trait was shaped for.
//!
//! What this module deliberately does **not** own: the *mechanism* of the
//! git-config guard (that is `aciddog_common::gitconfig`, and changing it is
//! its own work), and the streamed-output/process-group/cancellation execution
//! model that `testrunner::run_host_process` already has. [`Child::output`] is
//! the collected-output form the agent spawn has always used; giving every
//! caller the streamed one is a later step.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::error::ApiError;
use crate::routes::AppState;

/// What a child is being run for. It names the site in the git-config guard's
/// log lines, which is the only place a spawn's identity survives into a
/// warning about an environment repair — a recurrence with no log line naming
/// the workspace is exactly why t-51e53d5a3f64 had no root cause for so long.
///
/// `kind` reads as a noun phrase (`agent`, `cron job`, `test`), `name` is the
/// definition it instantiates, and `task` is the card it was started for.
///
/// The card is a third field rather than something folded into `name` because
/// the two answer different questions and a site can have both: the column
/// script's guard label named only its task (`column script (task t-…,
/// workspace …)`), which says which card wedged but not which definition to go
/// read, while every other site named only its definition. One definition
/// running two cards is two children with one label otherwise — and telling
/// those apart is the entire job of this string.
pub(crate) struct Purpose<'a> {
    kind: &'a str,
    name: Option<&'a str>,
    task: Option<&'a str>,
}

impl<'a> Purpose<'a> {
    pub(crate) fn new(kind: &'a str, name: Option<&'a str>) -> Self {
        Self {
            kind,
            name,
            task: None,
        }
    }

    /// Name the card this child is running for. Separate from [`Self::new`] so
    /// that the sites with no card — the agent spawn, cron, test runs — keep a
    /// two-argument constructor instead of every one of them passing `None`.
    pub(crate) fn on_task(mut self, task: &'a str) -> Self {
        self.task = Some(task);
        self
    }

    /// `agent 'worker' (workspace aciddog)` — the string the guard logs under.
    fn describe(&self, workspace_id: &str) -> String {
        let name = self.name.map(|n| format!(" '{n}'")).unwrap_or_default();
        let task = self.task.map(|t| format!("task {t}, ")).unwrap_or_default();
        format!("{}{name} ({task}workspace {workspace_id})", self.kind)
    }
}

/// A child-process builder this module can put a workspace environment onto.
///
/// The three methods are the whole surface because they are all the two
/// concrete builders share: `tokio::process::Command` for anything the bridge
/// waits on, and `portable_pty::CommandBuilder` for a spawn that hands the
/// child a terminal. Note that `guard_git_config` is on the trait rather than
/// done generically through `set_env`: the guard has to read the *effective*
/// child environment, and the two builders answer that question in completely
/// different ways (an overlay on `std::env::vars` versus
/// `iter_full_env_as_str`).
pub(crate) trait ChildCommand {
    fn set_cwd(&mut self, dir: &Path);
    fn set_env(&mut self, key: &str, value: &OsStr);
    /// Repair the effective `GIT_CONFIG_*` set if it is one git would refuse.
    /// `child` names the target in the log; `applied` is the pair vector this
    /// spawn injected, for the debug line only.
    fn guard_git_config(&mut self, child: &str, applied: &[(String, String)]);
}

impl ChildCommand for tokio::process::Command {
    fn set_cwd(&mut self, dir: &Path) {
        self.current_dir(dir);
    }

    fn set_env(&mut self, key: &str, value: &OsStr) {
        self.env(key, value);
    }

    fn guard_git_config(&mut self, child: &str, applied: &[(String, String)]) {
        crate::gitcred::guard_command_env(self, child, applied);
    }
}

/// The PTY form (#25). A pane's child is not waited on, gets a terminal
/// rather than pipes, and reads its effective environment straight off the
/// builder — `CommandBuilder` seeds itself from `environ` and `as_command`
/// re-applies the lot, so `iter_full_env_as_str` **is** what the child will
/// see and the guard needs no overlay.
impl ChildCommand for portable_pty::CommandBuilder {
    fn set_cwd(&mut self, dir: &Path) {
        self.cwd(dir);
    }

    fn set_env(&mut self, key: &str, value: &OsStr) {
        self.env(key, value);
    }

    fn guard_git_config(&mut self, child: &str, applied: &[(String, String)]) {
        crate::gitcred::guard_pty_env(self, child, applied);
    }
}

/// Everything about a workspace that a child running inside it needs, read off
/// `AppState` exactly once.
///
/// Held as resolved values rather than a borrowed `&AppState` so that the
/// interesting half — which variables land on the command — is exercisable
/// from a test with no bridge, no sessions store and no filesystem beyond a
/// tempdir. That is the seam three separate callers each invented for
/// themselves.
pub(crate) struct WorkspaceEnv {
    id: String,
    /// Canonical, so the confinement check below compares like with like.
    root: PathBuf,
    display: Option<u32>,
    git_env: Vec<(String, String)>,
    path: String,
}

impl WorkspaceEnv {
    /// The AppState-free constructor.
    pub(crate) fn new(
        id: impl Into<String>,
        root: PathBuf,
        display: Option<u32>,
        git_env: Vec<(String, String)>,
        path: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            root,
            display,
            git_env,
            path: path.into(),
        }
    }

    /// Resolve a workspace, **starting its desktop** if it has one. Ensuring
    /// the display and reading its number are separate operations on purpose:
    /// the number is what the child's env needs, and `display_number` returns
    /// `None` outside the container, where the host's own DISPLAY must win and
    /// there is nothing to start.
    pub(crate) async fn resolve(state: &AppState, workspace_id: &str) -> Result<Self, ApiError> {
        let root = state
            .sessions
            .workspace_root(workspace_id)
            .ok_or_else(|| ApiError::not_found(format!("workspace '{workspace_id}'")))?;
        let root = std::fs::canonicalize(&root)
            .map_err(|e| ApiError::internal(format!("canonicalize workspace root: {e}")))?;
        let display = state.sessions.display_number(workspace_id);
        if display.is_some() {
            crate::desktop::ensure_for_workspace(&state.desktops, &state.sessions, workspace_id)
                .await;
        }
        Ok(Self::new(
            workspace_id,
            root,
            display,
            // The workspace's repo credentials, so the child's own `git fetch/
            // pull/push` authenticate the way the bridge's clone/fetch already
            // do. Built from the repo blocks cached on the snapshot; a repo
            // with no credential contributes nothing.
            state.sessions.workspace_git_env(workspace_id),
            // Harness CLIs and `aciddog-task` install outside the minimal
            // system PATH the bridge itself runs under supervisord, so every
            // workspace child gets the same prepend — which used to be two
            // different answers, the scripts' and the agent's.
            child_path(Path::new(&state.cfg.aciddog_task_bin).parent()),
        ))
    }

    /// The workspace this environment belongs to.
    ///
    /// Two kinds of caller want it, and both should read it back off the
    /// resolved value rather than carry a second copy alongside it: those
    /// labelling a child with a workspace variable of their own — the pane's
    /// `HERDR_WORKSPACE_ID` (legacy name, load-bearing: the container bashrc
    /// and the `webui` CLI both key on it) and the test runner's
    /// `ACIDDOG_TEST_WORKSPACE` — and those naming the workspace in a message.
    /// `ACIDDOG_TASK_WORKSPACE` is already set from it by `child`.
    pub(crate) fn id(&self) -> &str {
        &self.id
    }

    /// The canonical workspace root. Callers that derive paths from it (chat
    /// log directories, repo checkouts) want this one, not the snapshot's
    /// string, so that everything downstream agrees on one spelling.
    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    /// Start a child in `cwd`, with the workspace's environment already on it.
    ///
    /// `cwd` is confined to the workspace root here rather than trusted: the
    /// bridge runs with cwd `/` under supervisord, so a directory that
    /// silently failed to resolve is inherited straight into the child, and a
    /// harness that comes up in `/` stops on its first-run folder-trust gate
    /// while holding the card it was spawned for (t-5fc2a90076df). Failing the
    /// spawn loudly beats landing in `/`.
    pub(crate) fn child<C: ChildCommand>(
        &self,
        mut command: C,
        cwd: &Path,
        purpose: Purpose<'_>,
    ) -> Result<Child<C>, String> {
        let cwd = confine(&self.root, cwd)?;
        command.set_cwd(&cwd);
        // Registers the child with the task daemon as belonging to this
        // workspace; every site sets it and every site sets it to this.
        command.set_env("ACIDDOG_TASK_WORKSPACE", OsStr::new(&self.id));
        // GUI apps the child launches (headed browsers, xterm, …) must land on
        // the workspace's isolated X display. None outside the container.
        if let Some(n) = self.display {
            command.set_env("DISPLAY", OsStr::new(&format!(":{n}")));
        }
        command.set_env("PATH", OsStr::new(&self.path));
        for (key, value) in &self.git_env {
            command.set_env(key, OsStr::new(value));
        }
        Ok(Child {
            label: purpose.describe(&self.id),
            git_env: self.git_env.clone(),
            cwd,
            command,
        })
    }
}

/// A child mid-assembly: the workspace's environment is on it and the caller's
/// own program-specific arguments and variables are not yet. Sealed by
/// [`Child::finish`].
pub(crate) struct Child<C: ChildCommand> {
    /// The rendered [`Purpose`], for the guard's log lines.
    label: String,
    /// Kept so the guard can report what this spawn injected, distinctly from
    /// what it inherited — which is the distinction the whole guard exists for.
    git_env: Vec<(String, String)>,
    cwd: PathBuf,
    command: C,
}

impl<C: ChildCommand> Child<C> {
    /// The confined directory the child will run in. Worth logging: a session
    /// in the wrong directory used to be invisible until someone read `/proc`.
    pub(crate) fn cwd(&self) -> &Path {
        &self.cwd
    }

    /// The builder, for whatever the caller alone knows about — its program's
    /// arguments, its own `ACIDDOG_*` variables, its stdio. Anything set here
    /// overrides the workspace environment, which is why that went on first.
    pub(crate) fn command(&mut self) -> &mut C {
        &mut self.command
    }

    /// Seal the child and apply the git-config guard.
    ///
    /// The guard has to run here — last, over the *effective* environment —
    /// and not over the pair vector the credential builder returned, because
    /// that vector is provably atomic and it was an **inherited** fragment
    /// that cost one session every git command it tried to run
    /// (t-51e53d5a3f64). git refuses every invocation, before doing any work,
    /// when `GIT_CONFIG_COUNT` names a pair that is not there, so a child that
    /// built no set of its own is just as exposed as one that did. Callers may
    /// also set `GIT_CONFIG_*` themselves — a test definition's `env` block
    /// can — which is the other reason this cannot happen any earlier.
    pub(crate) fn finish(mut self) -> C {
        self.command.guard_git_config(&self.label, &self.git_env);
        self.command
    }
}

impl Child<tokio::process::Command> {
    /// Run to completion, collecting stdout and stderr, and kill the child if
    /// `timeout` passes first. Dropping the `output()` future is what kills it,
    /// which `tokio::process` handles for us.
    ///
    /// This is the collected-output form — the shape the agent spawn has
    /// always used, where the child prints one JSON document and exits.
    /// `testrunner::run_host_process` is the other form (streamed output, own
    /// process group, drain-after-exit, cancellation); giving every caller
    /// that is a later step, and when it lands it lands behind this same
    /// interface rather than beside it.
    pub(crate) async fn output(self, timeout: Duration) -> Result<std::process::Output, RunError> {
        let mut command = self.finish();
        match tokio::time::timeout(timeout, command.output()).await {
            Ok(Ok(output)) => Ok(output),
            Ok(Err(error)) => Err(RunError::Failed(format!("could not start: {error}"))),
            Err(_) => Err(RunError::TimedOut(timeout)),
        }
    }
}

/// Why a child produced no output at all. A child that ran and *failed* is a
/// successful `Ok(Output)` with a non-zero status — only the caller knows what
/// its exit codes mean.
#[derive(Debug)]
pub(crate) enum RunError {
    TimedOut(Duration),
    Failed(String),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TimedOut(after) => write!(f, "timed out after {}s", after.as_secs()),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

/// The `PATH` a workspace child runs under: `~/.local/bin` first (the npm and
/// harness prefix on the persistent volume), then `extra_bin_dir`, then the
/// bridge's own PATH, deduplicated in that order.
///
/// Free-standing and `AppState`-free because two callers cannot reach one:
/// [`WorkspaceEnv::resolve`] passes the directory holding `aciddog-task`, which
/// only a caller holding the config knows, and `sessions::pty` — the store, by
/// construction synchronous and stateless about the bridge — passes `None`.
/// The bridge itself runs under supervisord's minimal system PATH, so a child
/// that inherits it silently cannot find `claude`, `just` or `aciddog-task`;
/// the pane spawn was the fourth site to write this prepend out by hand, each
/// with a slightly different answer (#25).
///
/// This is now the only PATH rule for workspace children. `taskman::script_path`
/// was the same rule spelled a second time for the script sites; once #23, #24
/// and #25 had moved all of its callers onto this module it had none left, and
/// it was deleted at integration rather than left to rot.
pub(crate) fn child_path(extra_bin_dir: Option<&Path>) -> String {
    let mut dirs = Vec::new();
    if let Ok(home) = std::env::var("HOME") {
        dirs.push(format!("{home}/.local/bin"));
    }
    // A bare binary name has an empty parent, which would prepend the process's
    // cwd — `/` under supervisord.
    if let Some(dir) = extra_bin_dir.filter(|dir| !dir.as_os_str().is_empty()) {
        dirs.push(dir.display().to_string());
    }
    let inherited = std::env::var("PATH").unwrap_or_default();
    dirs.extend(
        inherited
            .split(':')
            .filter(|part| !part.is_empty())
            .map(str::to_string),
    );
    let mut seen = std::collections::HashSet::new();
    dirs.retain(|dir| seen.insert(dir.clone()));
    dirs.join(":")
}

/// A working directory, proven to be an existing directory inside
/// `workspace_root`. Free-standing because the confinement question is asked
/// of paths that resolvers produced long before any command exists.
pub(crate) fn confine(workspace_root: &Path, cwd: &Path) -> Result<PathBuf, String> {
    let root = std::fs::canonicalize(workspace_root).map_err(|e| {
        format!(
            "workspace root {} does not resolve: {e}",
            workspace_root.display()
        )
    })?;
    let dir = std::fs::canonicalize(cwd)
        .map_err(|e| format!("{} does not resolve: {e}", cwd.display()))?;
    if !dir.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    if !dir.starts_with(&root) {
        return Err(format!(
            "{} is outside the workspace root {}",
            dir.display(),
            root.display()
        ));
    }
    Ok(dir)
}

#[cfg(test)]
mod tests {
    use aciddog_common::gitconfig;

    use super::*;

    /// A workspace root with a repo checkout under it.
    fn workspace(temp: &Path) -> (PathBuf, PathBuf) {
        let checkout = temp.join("workspaces/aciddog/aciddog");
        std::fs::create_dir_all(&checkout).unwrap();
        (
            std::fs::canonicalize(temp.join("workspaces/aciddog")).unwrap(),
            std::fs::canonicalize(checkout).unwrap(),
        )
    }

    fn env_of(command: &tokio::process::Command) -> std::collections::HashMap<String, String> {
        command
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .collect()
    }

    /// The PTY builder's answer to the same question. It carries the *whole*
    /// child environment rather than an overlay, so this is a superset of the
    /// tokio one — the assertions below name their keys for that reason.
    fn pty_env_of(
        command: &portable_pty::CommandBuilder,
    ) -> std::collections::HashMap<String, String> {
        command
            .iter_full_env_as_str()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn env_for(root: &Path) -> WorkspaceEnv {
        WorkspaceEnv::new(
            "aciddog",
            root.to_path_buf(),
            Some(7),
            vec![("GIT_SSH_COMMAND".into(), "ssh -F /store/ws.config".into())],
            "/home/overseer/.local/bin:/usr/bin",
        )
    }

    /// The whole point of the module in one assertion: a caller that says
    /// nothing but "this workspace, this directory" still gets the display,
    /// the PATH prepend, the repo credentials and the workspace registration —
    /// the four concerns the five spawn sites used to each remember or forget
    /// on their own.
    #[test]
    fn a_child_carries_the_whole_workspace_environment() {
        let temp = tempfile::tempdir().unwrap();
        let (root, checkout) = workspace(temp.path());
        let child = env_for(&root)
            .child(
                tokio::process::Command::new("/bin/true"),
                &checkout,
                Purpose::new("agent", Some("worker")),
            )
            .unwrap();
        assert_eq!(child.cwd(), checkout.as_path());

        let command = child.finish();
        assert_eq!(command.as_std().get_current_dir(), Some(checkout.as_path()));
        let env = env_of(&command);
        assert_eq!(
            env.get("ACIDDOG_TASK_WORKSPACE").map(String::as_str),
            Some("aciddog")
        );
        assert_eq!(env.get("DISPLAY").map(String::as_str), Some(":7"));
        assert_eq!(
            env.get("PATH").map(String::as_str),
            Some("/home/overseer/.local/bin:/usr/bin")
        );
        assert_eq!(
            env.get("GIT_SSH_COMMAND").map(String::as_str),
            Some("ssh -F /store/ws.config")
        );
    }

    /// Outside the container there is no per-workspace X server, and the
    /// host's own DISPLAY must reach the child untouched — so the variable is
    /// absent rather than set to something empty or wrong.
    #[test]
    fn no_workspace_display_leaves_the_inherited_one_alone() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let command = WorkspaceEnv::new("aciddog", root.clone(), None, Vec::new(), "/usr/bin")
            .child(
                tokio::process::Command::new("/bin/true"),
                &root,
                Purpose::new("agent", Some("worker")),
            )
            .unwrap()
            .finish();
        assert!(!command.as_std().get_envs().any(|(k, _)| k == "DISPLAY"));
    }

    /// The workspace environment goes on first precisely so the caller's own
    /// pairs win — a test definition's `env` block names PATH sometimes, and a
    /// module that clobbered it would be a regression disguised as a cleanup.
    #[test]
    fn what_the_caller_sets_afterwards_wins() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let mut child = env_for(&root)
            .child(
                tokio::process::Command::new("/bin/true"),
                &root,
                Purpose::new("test", Some("e2e")),
            )
            .unwrap();
        child.command().env("PATH", "/opt/bin").arg("--flag");
        let command = child.finish();
        assert_eq!(
            env_of(&command).get("PATH").map(String::as_str),
            Some("/opt/bin")
        );
    }

    /// `/` is what the bridge itself runs in under supervisord, so an
    /// unvalidated cwd used to be inherited straight into the child, which
    /// then stopped on its folder-trust gate for `/` (t-5fc2a90076df). A
    /// sibling directory that merely shares the root's textual prefix is the
    /// other trap.
    #[test]
    fn a_directory_outside_the_workspace_is_refused() {
        let temp = tempfile::tempdir().unwrap();
        let (root, checkout) = workspace(temp.path());
        let env = env_for(&root);
        let start = |dir: &Path| {
            env.child(
                tokio::process::Command::new("/bin/true"),
                dir,
                Purpose::new("agent", Some("worker")),
            )
            .map(|child| child.cwd().to_path_buf())
        };

        assert_eq!(start(&checkout).unwrap(), checkout);
        assert_eq!(start(&root).unwrap(), root);

        assert!(start(Path::new("/")).is_err());
        assert!(start(&root.join("gone")).is_err());
        let sibling = temp.path().join("workspaces/aciddog-copy");
        std::fs::create_dir_all(&sibling).unwrap();
        assert!(start(&sibling).is_err());
        let file = root.join("workspace.wcl");
        std::fs::write(&file, "").unwrap();
        assert!(start(&file).is_err());
    }

    /// A child inherits the bridge's own `GIT_CONFIG_*` variables as well as
    /// the pairs above, and a count that outruns its pairs costs it every git
    /// command it would run — `status`, `diff`, `commit`, all of them
    /// (t-51e53d5a3f64). Sealing is the only way to get the command out, so no
    /// caller can spawn past the repair. The assertion is the invariant rather
    /// than a number: what the contiguous prefix comes to depends on the
    /// environment this test itself runs under.
    #[test]
    fn sealing_a_child_repairs_a_truncated_git_config_set() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        // An over-count with no pairs of its own: fatal to git as it stands.
        let env = WorkspaceEnv::new(
            "aciddog",
            root.clone(),
            None,
            vec![(gitconfig::COUNT.to_string(), "20".to_string())],
            "/usr/bin",
        );
        let command = env
            .child(
                tokio::process::Command::new("/bin/true"),
                &root,
                Purpose::new("agent", Some("worker")),
            )
            .unwrap()
            .finish();
        let effective = crate::gitcred::effective_git_config(&command);
        assert_ne!(
            effective.get(gitconfig::COUNT).map(String::as_str),
            Some("20"),
            "the declared count survived: {effective:?}"
        );
        assert_eq!(
            gitconfig::inspect(&effective),
            None,
            "the child's set still needs repairing: {effective:?}"
        );
    }

    /// The same assertion as `a_child_carries_the_whole_workspace_environment`
    /// against the other builder — the pane spawn's
    /// `portable_pty::CommandBuilder`, which is a different type, a different
    /// notion of "the child's environment" and a different guard call (#25).
    /// One env-application rule for two builders is the whole reason
    /// [`ChildCommand`] is a trait.
    #[test]
    fn a_pty_child_carries_the_same_workspace_environment() {
        let temp = tempfile::tempdir().unwrap();
        let (root, checkout) = workspace(temp.path());
        let mut child = env_for(&root)
            .child(
                portable_pty::CommandBuilder::new("/bin/true"),
                &checkout,
                Purpose::new("pane", Some("p3")),
            )
            .unwrap();
        // The caller's own program-specific pairs go on afterwards, exactly as
        // `sessions::pty` puts TERM and HERDR_WORKSPACE_ID on.
        child.command().env("TERM", "xterm-256color");
        let command = child.finish();

        assert_eq!(
            command.get_cwd().map(std::path::Path::new),
            Some(checkout.as_path())
        );
        let env = pty_env_of(&command);
        assert_eq!(
            env.get("ACIDDOG_TASK_WORKSPACE").map(String::as_str),
            Some("aciddog")
        );
        assert_eq!(env.get("DISPLAY").map(String::as_str), Some(":7"));
        assert_eq!(
            env.get("PATH").map(String::as_str),
            Some("/home/overseer/.local/bin:/usr/bin")
        );
        assert_eq!(
            env.get("GIT_SSH_COMMAND").map(String::as_str),
            Some("ssh -F /store/ws.config")
        );
        assert_eq!(env.get("TERM").map(String::as_str), Some("xterm-256color"));
    }

    /// The PTY builder's guard is a different function over a different notion
    /// of the effective env (`iter_full_env_as_str` **is** it, where a tokio
    /// `Command` carries only deltas), and it is reached the same way: through
    /// sealing, which is the only way to get a command out (t-51e53d5a3f64).
    #[test]
    fn sealing_a_pty_child_repairs_a_truncated_git_config_set() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let command = WorkspaceEnv::new(
            "aciddog",
            root.clone(),
            None,
            vec![(gitconfig::COUNT.to_string(), "20".to_string())],
            "/usr/bin",
        )
        .child(
            portable_pty::CommandBuilder::new("/bin/true"),
            &root,
            Purpose::new("pane", Some("p3")),
        )
        .unwrap()
        .finish();

        let effective = gitconfig::protocol_vars(
            command
                .iter_full_env_as_str()
                .map(|(k, v)| (k.to_string(), v.to_string())),
        );
        assert_ne!(
            effective.get(gitconfig::COUNT).map(String::as_str),
            Some("20"),
            "the declared count survived: {effective:?}"
        );
        assert_eq!(
            gitconfig::inspect(&effective),
            None,
            "the pane's set still needs repairing: {effective:?}"
        );
    }

    /// The prepend the pane spawn was the fourth site to write by hand. The
    /// bridge's own PATH under supervisord has neither the harness prefix nor
    /// `aciddog-task` on it, and a directory already inherited must move to the
    /// front rather than appear twice — a duplicate is how two of the four
    /// hand-written answers differed.
    /// PATH is read rather than set here: `std::env::set_var` is
    /// process-global and this suite runs threaded, so the assertions are the
    /// invariants over whatever this test itself inherited.
    #[test]
    fn the_child_path_leads_with_the_local_prefixes() {
        let path = child_path(Some(Path::new("/opt/aciddog/bin")));
        let dirs: Vec<&str> = path.split(':').collect();

        if let Ok(home) = std::env::var("HOME") {
            assert_eq!(dirs.first(), Some(&format!("{home}/.local/bin").as_str()));
            assert_eq!(dirs.get(1), Some(&"/opt/aciddog/bin"));
        }
        // Nothing the bridge itself can reach is lost — the prepend adds, it
        // does not replace.
        let inherited = std::env::var("PATH").unwrap_or_default();
        for dir in inherited.split(':').filter(|part| !part.is_empty()) {
            assert!(dirs.contains(&dir), "{dir} fell off {path}");
        }
        // A duplicate is not harmless: it is how two of the four hand-written
        // answers differed, and it makes the effective prefix unreadable.
        let mut seen = std::collections::HashSet::new();
        assert!(dirs.iter().all(|dir| seen.insert(*dir)), "{path}");
        assert!(!dirs.contains(&""), "{path}");

        // A bare binary name has an empty parent: prepending it would put the
        // bridge's own cwd — `/` under supervisord — on every child's PATH.
        let bare = child_path(Path::new("aciddog-task").parent());
        assert!(!bare.split(':').any(str::is_empty), "{bare}");
    }

    /// The guard's log line is the only trace a spawn leaves in a warning
    /// about an environment repair, so it has to name the site and the
    /// workspace both — and, for the sites that run one card at a time, the
    /// card, which is the only thing that tells two runs of one definition
    /// apart.
    #[test]
    fn a_purpose_names_the_site_and_the_workspace() {
        assert_eq!(
            Purpose::new("agent", Some("worker")).describe("aciddog"),
            "agent 'worker' (workspace aciddog)"
        );
        assert_eq!(
            Purpose::new("mailbox script", Some("triage")).describe("aciddog"),
            "mailbox script 'triage' (workspace aciddog)"
        );
        assert_eq!(
            Purpose::new("cron job", None).describe("aciddog"),
            "cron job (workspace aciddog)"
        );
        assert_eq!(
            Purpose::new("column script", Some("deploy"))
                .on_task("t-5fc2a90076df")
                .describe("aciddog"),
            "column script 'deploy' (task t-5fc2a90076df, workspace aciddog)"
        );
    }

    /// A child that ran and failed is a successful run with a non-zero status:
    /// only the caller knows what its exit codes mean. Not starting at all,
    /// and outliving the deadline, are the two the module answers for.
    #[tokio::test]
    async fn a_failing_child_is_a_run_and_a_missing_one_is_not() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let env = env_for(&root);
        let run = |program: &str| {
            env.child(
                tokio::process::Command::new(program),
                &root,
                Purpose::new("test", Some("e2e")),
            )
            .unwrap()
            .output(Duration::from_secs(30))
        };

        let output = run("/bin/false").await.unwrap();
        assert!(!output.status.success());
        assert!(matches!(
            run("/nonexistent/binary").await,
            Err(RunError::Failed(_))
        ));

        let mut timed_out = env
            .child(
                tokio::process::Command::new("/bin/sleep"),
                &root,
                Purpose::new("test", Some("e2e")),
            )
            .unwrap();
        timed_out.command().arg("30");
        let error = timed_out.output(Duration::from_millis(50)).await;
        assert!(matches!(error, Err(RunError::TimedOut(_))), "{error:?}");
        assert_eq!(
            RunError::TimedOut(Duration::from_secs(30)).to_string(),
            "timed out after 30s"
        );
    }
}
