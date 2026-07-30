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
//!    cannot forget the guard or run it too early — and since #40 what comes
//!    back is a `gitcred::Sealed`, which has no `env` left to call at all, so
//!    "guard last" is a compile error to break rather than a rule to remember.
//!
//! [`ChildCommand`] is a trait and not a concrete `tokio::process::Command`
//! because the PTY spawn builds a `portable_pty::CommandBuilder` instead, has
//! no async, and answers "what environment will the child read?" in a
//! completely different way — a different type and a different reading of the
//! same eight concerns. Implementing the trait for it is all that spawn needs
//! from this module. That is no longer hypothetical: #25 moved the terminal
//! and agent pane spawn (`sessions::pty`) onto it, which is the sixth site and
//! the one the trait was shaped for. Since #40 the environment half of that
//! trait is `gitcred::GuardEnv`, taken here as a supertrait, so the two
//! builders describe their environment **once** for both this module and the
//! guard rather than once each.
//!
//! Sealing hands the PTY spawn a builder it runs itself; for everything the
//! bridge waits on there are **two** run methods on
//! [`Child<tokio::process::Command>`], and the difference between them is only
//! the shape of the output (#34):
//!
//! - [`Child::output`] collects stdout and stderr and hands back an `Output`.
//!   It is what the agent spawn, the two script sites and cron have always
//!   used, where the child prints one document and exits.
//! - [`Child::stream`] delivers output incrementally to a callback and takes a
//!   cancel channel. Only the test runner wants it — a cron script has nobody
//!   watching its build log a chunk at a time.
//!
//! What they *share* is the half a timeout is worthless without: **its own
//! process group**, so one signal reaches the whole recipe tree instead of the
//! `sh` that started it, and a [`GroupKill`] that fires on the deadline, on
//! cancellation and from `Drop`. `kill_on_drop` alone reaches the immediate
//! child and stops there, which is why a cron script that shelled out to a
//! build used to leave the build running when it timed out, and why a column
//! script could not be stopped at all. That behaviour existed once, in
//! `testrunner::run_host_process`, for the test run alone; consolidating the
//! five waited-on sites here is what let all of them have it. The sixth, the
//! pane, already had it from the other direction — `portable_pty` makes its
//! child a session leader, and the kernel hangs that session's foreground
//! group up when it dies — so `sessions::pty::kill` deliberately gained no
//! `killpg`; its header says why.
//!
//! The stdio settings go with the run methods rather than the callers, since a
//! method that reads the pipes has to own them. Three of the four collected
//! callers were setting the same three redirections plus `kill_on_drop` by
//! hand and the fourth was setting only `stdin`, which is the same drift the
//! PATH prepend had.
//!
//! What this module deliberately does **not** own: the *mechanism* of the
//! git-config guard (that is `aciddog_common::gitconfig`, and changing it is
//! its own work).

use std::path::{Path, PathBuf};
use std::time::Duration;

use aciddog_common::gitconfig;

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

/// A child-process builder this module can put a workspace environment onto:
/// [`GuardEnv`](crate::gitcred::GuardEnv) — an environment that can be read and
/// written — plus somewhere to run.
///
/// The two are one trait rather than two bounds because a builder that cannot
/// do both is of no use here, and the split is where the two halves come from:
/// the environment half is the guard's vocabulary and belongs to `gitcred`,
/// which owns the `GIT_CONFIG_*` rule for both of the bridge's builders, while
/// the working directory is this module's own concern and nothing the guard
/// has an opinion about.
///
/// It was three methods of its own before #40, and the third of them —
/// `guard_git_config` — was `GuardEnv` in miniature: the same "the two builders
/// answer *what will the child read* in completely different ways" observation,
/// solved twice. Taking `GuardEnv` as a supertrait is that reconciliation;
/// [`Child::finish`] then seals through `gitcred::seal`, which is generic over
/// it, and this trait is left with the one method the guard genuinely does not
/// care about.
pub(crate) trait ChildCommand: crate::gitcred::GuardEnv {
    fn set_cwd(&mut self, dir: &Path);
}

impl ChildCommand for tokio::process::Command {
    fn set_cwd(&mut self, dir: &Path) {
        self.current_dir(dir);
    }
}

/// The PTY form (#25). A pane's child is not waited on and gets a terminal
/// rather than pipes; its half of the guard's vocabulary lives with the other
/// builder's, in `gitcred`.
impl ChildCommand for portable_pty::CommandBuilder {
    fn set_cwd(&mut self, dir: &Path) {
        self.cwd(dir);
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
        let label = purpose.describe(&self.id);
        command.set_cwd(&cwd);
        // Registers the child with the task daemon as belonging to this
        // workspace; every site sets it and every site sets it to this.
        command.set_env("ACIDDOG_TASK_WORKSPACE", &self.id);
        // GUI apps the child launches (headed browsers, xterm, …) must land on
        // the workspace's isolated X display. None outside the container.
        if let Some(n) = self.display {
            command.set_env("DISPLAY", &format!(":{n}"));
        }
        command.set_env("PATH", &self.path);
        for (key, value) in &self.git_env {
            command.set_env(key, value);
        }
        // One debug line naming the set this spawn injects, plus a warning when
        // it lands on a longer inherited one, whose entries then stop being read
        // — a recurrence with no log line correlating a child to its set is why
        // t-51e53d5a3f64 went so long without a root cause.
        //
        // Here, where the pairs are applied, rather than threaded on to the
        // guard as a second argument. The guard's subject is the *effective*
        // set and never the applied vector, so carrying that vector as far as
        // the seal was a log-only parameter in every signature between the two
        // (#40).
        gitconfig::log_injection(&label, &self.git_env);
        Ok(Child {
            label,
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
    ///
    /// Since #40 that ordering is the type's to enforce rather than this
    /// comment's: what comes back is a [`Sealed`](crate::gitcred::Sealed)
    /// command with no `env` left to call, readable through `Deref` and
    /// spawnable exactly once.
    pub(crate) fn finish(self) -> crate::gitcred::Sealed<C> {
        crate::gitcred::seal(self.command, &self.label)
    }
}

impl Child<tokio::process::Command> {
    /// Run to completion, collecting stdout and stderr, and kill the whole
    /// process group if `timeout` passes first.
    ///
    /// This is the collected-output form — the shape the agent spawn, the
    /// column and mailbox scripts and cron all use, where the child prints one
    /// document and exits. [`Child::stream`] is the other one; they differ
    /// only in how output is delivered.
    ///
    /// Stdio is set **here** rather than by each caller: three of them set the
    /// same three redirections plus `kill_on_drop` by hand and the fourth set
    /// only `stdin`, and the settings are not the caller's business anyway —
    /// this method has to own the pipes it reads. A caller that redirected
    /// stdout itself would get a `None` back from `Output` and no error, which
    /// is why there is no way to opt out.
    ///
    /// Note what a *normal* exit does not do: nothing kills the group, so a
    /// script that backgrounds a daemon with its output redirected
    /// (`daemon >/dev/null 2>&1 &`, the idiom that lets the pipes close) still
    /// leaves the daemon running. One that leaves the daemon holding stdout
    /// keeps this call waiting until the deadline — as it always did — and now
    /// the deadline takes the daemon with it.
    pub(crate) async fn output(self, timeout: Duration) -> Result<std::process::Output, RunError> {
        // Inside the seal's spawn closure, which is where a guarded command is
        // allowed to be a builder again — and the last of it, since it dies
        // with the closure. Stdio is not environment, so nothing here can undo
        // the guard.
        let (mut child, mut group) = self.finish().spawn_with(|mut command| {
            command
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped());
            spawn_group(&mut command)
        })?;
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        // All three concurrently: waiting on the child before draining the
        // pipes deadlocks as soon as the child outgrows a pipe buffer.
        let collect = async {
            let (status, stdout, stderr) =
                tokio::join!(child.wait(), read_pipe(stdout), read_pipe(stderr));
            status.map(|status| std::process::Output {
                status,
                stdout,
                stderr,
            })
        };
        let result = tokio::select! {
            collected = collect => {
                collected.map_err(|error| RunError::Failed(format!("wait failed: {error}")))
            }
            // Kill from *this* arm, with the child still held and therefore
            // still unreaped: the group id is the leader's pid, so signalling
            // after the drop would race a recycled one.
            _ = tokio::time::sleep(timeout) => {
                group.kill();
                Err(RunError::TimedOut(timeout))
            }
        };
        if result.is_ok() {
            // Reaped, and every pipe closed with it — there is nothing of this
            // run left in the group, and the pgid is free to be recycled.
            group.disarm();
        }
        result
    }

    /// Run to completion, streaming merged output to `on_output` and stopping
    /// early when `cancel_rx` says so. The second run method, and the one the
    /// test runner uses: same process group and same group kill as
    /// [`Child::output`], different delivery.
    pub(crate) async fn stream(
        self,
        timeout: Duration,
        cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
        on_output: impl FnMut(&str),
    ) -> ExecEnd {
        // No `spawn_with` here since #41: `run_process` takes the sealed
        // command itself and opens it at its own spawn, so the builder is never
        // in scope on this side of the call.
        run_process(self.finish(), timeout, cancel_rx, on_output).await
    }
}

/// SIGKILL for a whole spawn, armed until the child has exited on its own.
///
/// `kill_on_drop` on the command reaches the immediate child and nothing else,
/// and that is the difference between stopping a `just` recipe and stopping
/// the shell that launched it. `killpg` needs no handle — only the group id,
/// which is the leader's pid — so it works from `Drop`, and that is what makes
/// *cancellation* terminate descendants: dropping the run's future is the only
/// cancel mechanism [`Child::output`] has, and the sites that use it (a cron
/// script, a column script) have no cancel channel to offer one (#34).
struct GroupKill(Option<libc::pid_t>);

impl GroupKill {
    /// SIGKILL every member of the group, at most once.
    fn kill(&mut self) {
        if let Some(pgid) = self.0.take() {
            // SAFETY: a signal send. A group that no longer exists is ESRCH,
            // which is the ordinary case when the tree already died.
            unsafe {
                libc::killpg(pgid, libc::SIGKILL);
            }
        }
    }

    /// The child exited on its own and has been reaped, so nothing this run
    /// put in the group is left to kill — and the pgid, being the reaped
    /// leader's pid, is free to be recycled. Signalling it from here on could
    /// reach something else entirely.
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for GroupKill {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Spawn `command` into a process group of its own, and hand back that group's
/// kill switch alongside the child. Every workspace spawn the bridge waits on
/// goes through here, which is the point: the process group is not something a
/// caller can forget, because a caller never gets to spawn.
fn spawn_group(
    command: &mut tokio::process::Command,
) -> Result<(tokio::process::Child, GroupKill), RunError> {
    command
        // The immediate child dies with the future either way; `GroupKill`
        // extends that to the rest of the tree.
        .kill_on_drop(true)
        // Its own group, so one `killpg` reaches every descendant that has not
        // deliberately left it (a daemon that calls `setsid` has, which is the
        // documented way to survive one).
        .process_group(0);
    let child = command
        .spawn()
        .map_err(|error| RunError::Failed(format!("could not start: {error}")))?;
    // The group id is the leader's own pid, since `process_group(0)` asks for
    // exactly that.
    let group = GroupKill(child.id().map(|id| id as libc::pid_t));
    Ok((child, group))
}

/// Drain one of the child's pipes to end-of-file. A read error is the same
/// outcome as EOF here: whatever arrived before it is what the caller gets.
async fn read_pipe(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> Vec<u8> {
    use tokio::io::AsyncReadExt;
    let mut buf = Vec::new();
    if let Some(mut pipe) = pipe {
        let _ = pipe.read_to_end(&mut buf).await;
    }
    buf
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

/// How a streamed run ended. The streamed form's answer to [`RunError`]: it
/// has a cancellation outcome, and an exit is not an error because the caller
/// has already been handed everything the child printed.
pub(crate) enum ExecEnd {
    Exit(Option<i32>),
    Timeout,
    Cancelled,
    Error(String),
}

/// Spawn `command` in a group of its own and stream its merged output to
/// `on_output` until exit, timeout or cancellation; the last two SIGKILL the
/// whole group.
///
/// Free-standing rather than only a method because `selfupdate::binaries` runs
/// its build steps through it, and those are not workspace children at all —
/// they run in a checkout with no workspace environment to apply. That is why
/// it takes no workspace: [`Child::stream`] is the workspace-shaped entry, this
/// is the bare one, and `testrunner::run_host_process` is the name the
/// self-update path already calls it by.
///
/// It takes a [`Sealed`](crate::gitcred::Sealed) rather than a builder, and
/// that is the streamed path's whole share of #41's "a new spawn site cannot be
/// written that spawns without sealing". Both callers *did* already seal —
/// [`Child::stream`] via [`Child::finish`], `selfupdate::binaries` via
/// `selfupdate::shell` — but with a bare `Command` in the signature that was a
/// convention, and a third caller could have built one from scratch and been
/// compiled. Now the only way to obtain the argument is to have gone through a
/// seal, and the `spawn_with` that unwraps it is *here*, one line above the
/// `spawn`, where nothing can be applied to the command in between.
pub(crate) async fn run_process(
    command: crate::gitcred::Sealed<tokio::process::Command>,
    timeout: Duration,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    mut on_output: impl FnMut(&str),
) -> ExecEnd {
    // Inside the seal's spawn closure, which is where a guarded command is
    // allowed to be a builder again — and the last of it, since it dies with
    // the closure. Stdio is not environment, so nothing here can undo the
    // guard.
    let spawned = command.spawn_with(|mut command| {
        command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        spawn_group(&mut command)
    });
    let (mut child, mut group) = match spawned {
        Ok(spawned) => spawned,
        Err(error) => return ExecEnd::Error(error.to_string()),
    };
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Vec<u8>>(64);
    if let Some(stdout) = child.stdout.take() {
        tokio::spawn(pump(stdout, tx.clone()));
    }
    if let Some(stderr) = child.stderr.take() {
        tokio::spawn(pump(stderr, tx.clone()));
    }
    drop(tx);

    let deadline = tokio::time::Instant::now() + timeout;
    // Once the child exits, grandchildren may still hold the pipes open;
    // bound the drain instead of hanging until the timeout.
    let mut drain_deadline: Option<tokio::time::Instant> = None;
    let mut exit_code: Option<Option<i32>> = None;
    let mut pending = String::new();
    let mut flush = tokio::time::interval(Duration::from_millis(100));
    flush.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

    let end = loop {
        let effective_deadline = drain_deadline.unwrap_or(deadline);
        tokio::select! {
            chunk = rx.recv() => match chunk {
                Some(data) => {
                    pending.push_str(&String::from_utf8_lossy(&data));
                    if pending.len() >= 4096 {
                        on_output(&pending);
                        pending.clear();
                    }
                }
                None => {
                    let code = match exit_code {
                        Some(code) => code,
                        None => match child.wait().await {
                            Ok(status) => status.code(),
                            Err(e) => break ExecEnd::Error(format!("wait failed: {e}")),
                        },
                    };
                    // Exited of its own accord with the pipes closed behind
                    // it: nothing of this run is left in the group.
                    group.disarm();
                    break ExecEnd::Exit(code);
                }
            },
            status = child.wait(), if exit_code.is_none() => {
                match status {
                    Ok(status) => {
                        exit_code = Some(status.code());
                        drain_deadline =
                            Some(tokio::time::Instant::now() + Duration::from_secs(2));
                    }
                    Err(e) => break ExecEnd::Error(format!("wait failed: {e}")),
                }
            },
            _ = flush.tick() => {
                if !pending.is_empty() {
                    on_output(&pending);
                    pending.clear();
                }
            },
            _ = tokio::time::sleep_until(effective_deadline) => {
                if let Some(code) = exit_code {
                    // Drain window elapsed — the child already exited. Whatever
                    // still holds the pipes is a survivor the run did not ask
                    // to stop, so the group is left alone, exactly as it is on
                    // a clean exit.
                    group.disarm();
                    break ExecEnd::Exit(code);
                }
                kill_tree(&mut child, &mut group).await;
                break ExecEnd::Timeout;
            },
            _ = cancel_rx.changed() => {
                kill_tree(&mut child, &mut group).await;
                break ExecEnd::Cancelled;
            },
        }
    };
    if !pending.is_empty() {
        on_output(&pending);
    }
    end
}

async fn pump(
    mut reader: impl tokio::io::AsyncRead + Unpin,
    tx: tokio::sync::mpsc::Sender<Vec<u8>>,
) {
    use tokio::io::AsyncReadExt;
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if tx.send(buf[..n].to_vec()).await.is_err() {
                    break;
                }
            }
        }
    }
}

/// SIGKILL the child's whole process group, then reap the child itself so it
/// does not linger as a zombie. The group goes first: the pgid is the child's
/// pid, so reaping it before signalling would open a window on a recycled one.
async fn kill_tree(child: &mut tokio::process::Child, group: &mut GroupKill) {
    group.kill();
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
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

/// Whether `pid` is still a live process. A zombie counts as **gone**: it has
/// been killed, and whoever inherited it simply has not reaped it yet — the
/// pids these tests ask about are grandchildren no process here has a handle
/// to.
///
/// Test-only, and here rather than inside this module's `tests` because
/// `sessions::pty` asks the same question of a pane's tree (#34): two spawn
/// sites, one witness.
#[cfg(test)]
pub(crate) fn process_is_alive(pid: i32) -> bool {
    let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    // `pid (comm) state …`, and `comm` may contain spaces and brackets, so
    // the state is the field after the *last* `)`.
    let Some((_, rest)) = stat.rsplit_once(')') else {
        return false;
    };
    !rest.trim_start().starts_with('Z')
}

/// Give SIGKILL, and the reparenting that follows it, a moment to land before
/// believing a pid is still alive.
#[cfg(test)]
pub(crate) async fn wait_until_gone(pid: i32) -> bool {
    for _ in 0..100 {
        if !process_is_alive(pid) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

/// A shell fragment that starts a grandchild the shell does not wait for and
/// records its pid at `pidfile`, written through a rename so a reader never
/// sees a half-written one. Killing only the shell leaves that grandchild
/// running with nothing holding a handle to it, which is the failure #34 is
/// about: a stop that reaches the `sh` but not the work.
#[cfg(test)]
pub(crate) fn record_grandchild(pidfile: &Path, redirect: &str) -> String {
    let path = pidfile.display();
    format!("sleep 120 {redirect} & echo $! > {path}.tmp && mv {path}.tmp {path}")
}

/// Read the pid `record_grandchild` wrote, insisting the shell got that far —
/// "the file is not there" must never read as "the grandchild is gone".
#[cfg(test)]
pub(crate) fn recorded_pid(pidfile: &Path) -> i32 {
    let text = std::fs::read_to_string(pidfile)
        .unwrap_or_else(|e| panic!("the shell never recorded a grandchild pid: {e}"));
    text.trim().parse().expect("grandchild pid")
}

/// Block until `record_grandchild`'s rename has landed.
#[cfg(test)]
pub(crate) async fn await_grandchild(pidfile: &Path) -> i32 {
    for _ in 0..200 {
        if pidfile.exists() {
            return recorded_pid(pidfile);
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the shell never recorded a grandchild pid");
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

    /// A workspace whose `PATH` is the one this test binary itself can reach,
    /// so the shells below find `sleep`. `env_for`'s fixed PATH is the right
    /// fixture for asserting *what lands on the command*; it is the wrong one
    /// for a test that actually forks.
    fn runnable_env(root: &Path) -> WorkspaceEnv {
        WorkspaceEnv::new(
            "aciddog",
            root.to_path_buf(),
            None,
            Vec::new(),
            child_path(None),
        )
    }

    /// A `/bin/sh -c` child in `root` running `script`, which is every one of
    /// the four sites `Child::output` serves in miniature.
    fn shell(root: &Path, script: String) -> Child<tokio::process::Command> {
        let mut child = runnable_env(root)
            .child(
                tokio::process::Command::new("/bin/sh"),
                root,
                Purpose::new("cron job", None),
            )
            .unwrap();
        child.command().arg("-c").arg(script);
        child
    }

    /// The witness for #34 on the collected form: a deadline has to stop the
    /// *work*, not just the shell that started it. Before this the child ran
    /// in the bridge's own process group and only the immediate `sh` was
    /// killed, so a cron script that shelled out to a build left the build
    /// running for as long as it liked.
    #[tokio::test]
    async fn a_timeout_kills_the_whole_tree() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let pidfile = root.join("grandchild.pid");
        // `wait` keeps the shell alive past the deadline, so the run really
        // does time out rather than exiting first.
        let script = format!("{}; wait", record_grandchild(&pidfile, ""));

        let error = shell(&root, script).output(Duration::from_secs(2)).await;
        assert!(matches!(error, Err(RunError::TimedOut(_))), "{error:?}");
        let pid = recorded_pid(&pidfile);
        assert!(
            wait_until_gone(pid).await,
            "grandchild {pid} outlived the deadline that killed its parent"
        );
    }

    /// Cancellation, for the sites that have no cancel channel to be told
    /// through. A cron script and a column script are awaited inside a task;
    /// cancelling one is dropping that task's future, and `GroupKill`'s `Drop`
    /// is what turns that into a stop for the whole tree rather than for the
    /// `sh` alone — the acceptance criterion #34 states for exactly these two.
    #[tokio::test]
    async fn dropping_a_run_kills_the_whole_tree() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let pidfile = root.join("grandchild.pid");
        let script = format!("{}; wait", record_grandchild(&pidfile, ""));
        // A deadline far past the end of the test: the kill under witness is
        // the cancellation, never a timeout that happened to arrive.
        let run = tokio::spawn(shell(&root, script).output(Duration::from_secs(600)));

        let pid = await_grandchild(&pidfile).await;
        run.abort();
        let _ = run.await;
        assert!(
            wait_until_gone(pid).await,
            "grandchild {pid} outlived the cancellation of the run that started it"
        );
    }

    /// The streamed form's cancel channel — the test run's existing behaviour,
    /// now reached through the same engine as everything else.
    #[tokio::test]
    async fn cancelling_a_streamed_run_kills_the_whole_tree() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let pidfile = root.join("grandchild.pid");
        // Printing keeps the streamed path honest: the run has to deliver
        // output *and* still be interruptible.
        let script = format!("echo started; {}; wait", record_grandchild(&pidfile, ""));
        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        let watched = pidfile.clone();
        tokio::spawn(async move {
            await_grandchild(&watched).await;
            let _ = cancel_tx.send(true);
        });

        let mut seen = String::new();
        let end = shell(&root, script)
            .stream(Duration::from_secs(600), &mut cancel_rx, |chunk| {
                seen.push_str(chunk)
            })
            .await;
        assert!(matches!(end, ExecEnd::Cancelled));
        assert!(seen.contains("started"), "{seen:?}");
        let pid = recorded_pid(&pidfile);
        assert!(
            wait_until_gone(pid).await,
            "grandchild {pid} outlived the cancellation of the run that started it"
        );
    }

    /// The other half of the rule, and the reason `GroupKill` disarms: a run
    /// that ends by the child exiting kills nothing. `>/dev/null 2>&1 &` is
    /// the idiom that lets the pipes close so the shell's exit is observed at
    /// all, and a script that uses it deliberately outlives its own run — a
    /// process group is a way to stop work on demand, not a rule that a spawn
    /// may leave nothing behind.
    #[tokio::test]
    async fn a_clean_exit_leaves_what_the_child_detached_alone() {
        let temp = tempfile::tempdir().unwrap();
        let (root, _) = workspace(temp.path());
        let pidfile = root.join("grandchild.pid");
        let script = record_grandchild(&pidfile, ">/dev/null 2>&1");

        let output = shell(&root, script)
            .output(Duration::from_secs(30))
            .await
            .expect("the shell exits as soon as its pipes are free");
        assert!(output.status.success());
        let pid = recorded_pid(&pidfile);
        let alive = process_is_alive(pid);
        // Tidy up before asserting: a failed assertion must not leave a
        // 120-second `sleep` behind for the rest of the suite.
        unsafe {
            libc::kill(pid, libc::SIGKILL);
        }
        assert!(alive, "the backgrounded grandchild {pid} was killed anyway");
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
