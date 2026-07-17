//! Workspace test runner: long-running test suites (`test` blocks in
//! workspace.wcl — think e2e/UI runs) executed on demand, not tied to a task.
//!
//! Host mode runs `/bin/sh -c <command>` in the repo's main checkout (like a
//! developer running `just e2e`). Environment mode creates an ephemeral
//! environment from an aciddog-env template under the pseudo-agent identity
//! `test-runner`/`<run id>` and drives the command through the environment's
//! remote-control machine, destroying it afterwards.
//!
//! Live output streams on the event bus (`test_output`, cursor-based) with a
//! replayable buffer behind `GET /api/test/output`; run history persists as
//! one JSON file per workspace under `cfg.test_runs_dir` and survives bridge
//! restarts (a run in flight at shutdown surfaces as `error`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::extract::{Query, State};
use axum::Json;
use forge_server::EventBus;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::config::Config;
use crate::error::ApiError;
use crate::routes::AppState;
use crate::workspace_store::TestDef;

/// The identity test-run environment capabilities are issued under. Reserved:
/// agent definitions may not take this name (their stop path would revoke
/// in-flight test environments).
pub const TEST_RUNNER_AGENT: &str = "test-runner";

/// Live output ring kept per active run (tail wins).
pub(crate) const MAX_LIVE_BUFFER: usize = 256 * 1024;
pub(crate) const TRIMMED_LIVE_BUFFER: usize = 224 * 1024;
/// Bounded output stored on the persisted run record.
pub(crate) const MAX_TAIL_CHARS: usize = 32_000;
/// History caps: per workspace and per test definition (newest kept).
const MAX_RUNS_PER_WORKSPACE: usize = 100;
const MAX_RUNS_PER_TEST: usize = 20;
/// How long an environment may take to reach ready.
pub(crate) const ENV_CREATE_TIMEOUT: Duration = Duration::from_secs(300);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Passed,
    Failed,
    Error,
    Timeout,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestRun {
    pub id: String,
    pub workspace_id: String,
    pub test: String,
    pub status: RunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    /// Unix seconds.
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub output_tail: String,
    /// Ephemeral environment id (environment mode only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

struct ActiveRun {
    test: String,
    buffer: String,
    /// Byte cursor of the buffer's first byte (bytes trimmed off the front).
    base: u64,
    started: Instant,
    cancel: tokio::sync::watch::Sender<bool>,
}

#[derive(Default)]
struct WorkspaceRuns {
    /// Newest first.
    history: Vec<TestRun>,
    active: HashMap<String, ActiveRun>,
}

struct Inner {
    cfg: Arc<Config>,
    bus: EventBus,
    /// Std mutex, never held across an await (the sessions-store rule).
    state: Mutex<HashMap<String, WorkspaceRuns>>,
}

#[derive(Clone)]
pub struct TestRuns(Arc<Inner>);

pub(crate) fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// A time-ordered, collision-free run id with the given prefix (`tr` for
/// test runs, `br` for benchmark runs).
pub(crate) fn new_run_id(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let micros = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_micros() as u64)
        .unwrap_or(0);
    format!("{prefix}-{micros:x}{seq:02x}")
}

/// Last `max_chars` of a string, char-boundary safe.
pub(crate) fn tail_chars(s: &str, max_chars: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    chars[chars.len().saturating_sub(max_chars)..]
        .iter()
        .collect()
}

/// Nearest char boundary at or after `offset` (clamped to len).
pub(crate) fn ceil_char_boundary(s: &str, offset: usize) -> usize {
    let mut i = offset.min(s.len());
    while i < s.len() && !s.is_char_boundary(i) {
        i += 1;
    }
    i
}

impl TestRuns {
    pub fn new(cfg: Arc<Config>, bus: EventBus) -> Self {
        let runs = TestRuns(Arc::new(Inner {
            cfg,
            bus,
            state: Mutex::new(HashMap::new()),
        }));
        runs.load();
        runs
    }

    /// Load persisted histories; a run that was `running` when the bridge
    /// died can never finish, so it becomes a terminal `error`.
    fn load(&self) {
        let dir = &self.0.cfg.test_runs_dir;
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(dir = %dir.display(), "read test-run history: {e}");
                return;
            }
        };
        let mut state = self.0.state.lock().unwrap();
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(ws_id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else {
                continue;
            };
            let mut runs: Vec<TestRun> = match std::fs::read_to_string(&path)
                .map_err(anyhow::Error::from)
                .and_then(|text| {
                    Ok(serde_json::from_str::<Value>(&text)?["runs"]
                        .as_array()
                        .cloned()
                        .unwrap_or_default()
                        .into_iter()
                        .filter_map(|v| serde_json::from_value(v).ok())
                        .collect())
                }) {
                Ok(runs) => runs,
                Err(e) => {
                    tracing::warn!(path = %path.display(), "parse test-run history: {e:#}");
                    continue;
                }
            };
            let mut dirty = false;
            for run in &mut runs {
                if run.status == RunStatus::Running {
                    run.status = RunStatus::Error;
                    run.error = Some("bridge restarted while the test was running".into());
                    run.finished_at = Some(unix_now());
                    dirty = true;
                }
            }
            state.entry(ws_id.clone()).or_default().history = runs;
            if dirty {
                let history = state
                    .get(&ws_id)
                    .map(|w| w.history.clone())
                    .unwrap_or_default();
                self.persist(&ws_id, &history);
            }
        }
    }

    /// Atomic JSON write (tmp + rename), the bridge's persistence idiom.
    fn persist(&self, workspace_id: &str, history: &[TestRun]) {
        let dir = &self.0.cfg.test_runs_dir;
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::warn!(dir = %dir.display(), "create test-run dir: {e}");
            return;
        }
        let path = dir.join(format!("{workspace_id}.json"));
        let tmp = dir.join(format!(".{workspace_id}.json.tmp"));
        let body = json!({ "runs": history }).to_string();
        if let Err(e) = std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, &path)) {
            tracing::warn!(path = %path.display(), "persist test runs: {e}");
        }
    }

    fn publish_changed(&self, workspace_id: &str, test: &str, run_id: &str, status: RunStatus) {
        self.0.bus.publish(
            "test_changed",
            json!({
                "workspace_id": workspace_id,
                "test": test,
                "run_id": run_id,
                "status": status,
            }),
        );
    }

    /// Runs for one workspace (newest first), including active ones.
    pub fn runs(&self, workspace_id: &str, test: Option<&str>) -> Vec<TestRun> {
        let state = self.0.state.lock().unwrap();
        state
            .get(workspace_id)
            .map(|ws| {
                ws.history
                    .iter()
                    .filter(|r| test.is_none_or(|t| r.test == t))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn is_test_active(&self, workspace_id: &str, test: &str) -> bool {
        let state = self.0.state.lock().unwrap();
        state
            .get(workspace_id)
            .is_some_and(|ws| ws.active.values().any(|a| a.test == test))
    }

    /// Start a run. One active run per test definition; distinct tests run
    /// concurrently.
    pub fn start(state: &AppState, workspace_id: &str, def: &TestDef) -> Result<TestRun, ApiError> {
        let runs = state.tests.clone();
        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        let run = {
            let mut s = runs.0.state.lock().unwrap();
            let ws = s.entry(workspace_id.to_string()).or_default();
            if ws.active.values().any(|a| a.test == def.name) {
                return Err(ApiError::conflict(format!(
                    "test \"{}\" is already running",
                    def.name
                )));
            }
            let run = TestRun {
                id: new_run_id("tr"),
                workspace_id: workspace_id.to_string(),
                test: def.name.clone(),
                status: RunStatus::Running,
                exit_code: None,
                started_at: unix_now(),
                finished_at: None,
                duration_ms: None,
                output_tail: String::new(),
                env_id: None,
                error: None,
            };
            ws.active.insert(
                run.id.clone(),
                ActiveRun {
                    test: def.name.clone(),
                    buffer: String::new(),
                    base: 0,
                    started: Instant::now(),
                    cancel: cancel_tx,
                },
            );
            ws.history.insert(0, run.clone());
            let history = ws.history.clone();
            drop(s);
            runs.persist(workspace_id, &history);
            run
        };
        runs.publish_changed(workspace_id, &def.name, &run.id, RunStatus::Running);

        let state = state.clone();
        let def = def.clone();
        let run_id = run.id.clone();
        let workspace_id = workspace_id.to_string();
        tokio::spawn(async move {
            let runs = state.tests.clone();
            let outcome = if def.environment.is_some() {
                runs.run_env(&state, &workspace_id, &def, &run_id, &mut cancel_rx)
                    .await
            } else {
                runs.run_host(&state, &workspace_id, &def, &run_id, &mut cancel_rx)
                    .await
            };
            runs.finalize(&workspace_id, &def.name, &run_id, outcome);
        });
        Ok(run)
    }

    /// Signal cancellation; the run future observes it and finalizes.
    pub fn cancel(&self, workspace_id: &str, run_id: &str) -> Result<TestRun, ApiError> {
        let state = self.0.state.lock().unwrap();
        let ws = state
            .get(workspace_id)
            .ok_or_else(|| ApiError::not_found(format!("workspace {workspace_id}")))?;
        let active = ws
            .active
            .get(run_id)
            .ok_or_else(|| ApiError::not_found(format!("no active run {run_id}")))?;
        let _ = active.cancel.send(true);
        ws.history
            .iter()
            .find(|r| r.id == run_id)
            .cloned()
            .ok_or_else(|| ApiError::not_found(format!("run {run_id}")))
    }

    /// Append output to a live run's buffer and publish a `test_output` chunk.
    fn append_output(&self, workspace_id: &str, run_id: &str, data: &str) {
        if data.is_empty() {
            return;
        }
        let cursor = {
            let mut state = self.0.state.lock().unwrap();
            let Some(active) = state
                .get_mut(workspace_id)
                .and_then(|ws| ws.active.get_mut(run_id))
            else {
                return;
            };
            active.buffer.push_str(data);
            if active.buffer.len() > MAX_LIVE_BUFFER {
                let cut =
                    ceil_char_boundary(&active.buffer, active.buffer.len() - TRIMMED_LIVE_BUFFER);
                active.buffer.drain(..cut);
                active.base += cut as u64;
            }
            active.base + active.buffer.len() as u64
        };
        self.0.bus.publish(
            "test_output",
            json!({
                "workspace_id": workspace_id,
                "run_id": run_id,
                "cursor": cursor,
                "data": data,
            }),
        );
    }

    /// A lifecycle line ("creating environment…") written into the run log.
    fn append_note(&self, workspace_id: &str, run_id: &str, note: &str) {
        self.append_output(workspace_id, run_id, &format!("[test-runner] {note}\n"));
    }

    /// Move an active run to its terminal record, persist and notify.
    fn finalize(&self, workspace_id: &str, test: &str, run_id: &str, outcome: RunOutcome) {
        let history = {
            let mut state = self.0.state.lock().unwrap();
            let Some(ws) = state.get_mut(workspace_id) else {
                return;
            };
            let Some(active) = ws.active.remove(run_id) else {
                return;
            };
            if let Some(run) = ws.history.iter_mut().find(|r| r.id == run_id) {
                run.status = outcome.status;
                run.exit_code = outcome.exit_code;
                run.env_id = outcome.env_id;
                run.error = outcome.error;
                run.finished_at = Some(unix_now());
                run.duration_ms = Some(active.started.elapsed().as_millis() as u64);
                run.output_tail = tail_chars(&active.buffer, MAX_TAIL_CHARS);
            }
            // Enforce the history caps (never dropping active runs).
            let mut per_test: HashMap<String, usize> = HashMap::new();
            let active_ids: std::collections::HashSet<String> = ws.active.keys().cloned().collect();
            let mut kept = 0usize;
            ws.history.retain(|r| {
                if active_ids.contains(&r.id) {
                    return true;
                }
                let seen = per_test.entry(r.test.clone()).or_insert(0);
                *seen += 1;
                if *seen > MAX_RUNS_PER_TEST || kept >= MAX_RUNS_PER_WORKSPACE {
                    return false;
                }
                kept += 1;
                true
            });
            ws.history.clone()
        };
        self.persist(workspace_id, &history);
        self.publish_changed(workspace_id, test, run_id, outcome.status);
    }

    /// Live-buffer replay for reconnecting clients: bytes after `cursor`.
    /// Finished runs serve the persisted tail with `done: true`.
    fn read_output(&self, workspace_id: &str, run_id: &str, cursor: u64) -> Option<Value> {
        let state = self.0.state.lock().unwrap();
        let ws = state.get(workspace_id)?;
        if let Some(active) = ws.active.get(run_id) {
            let end = active.base + active.buffer.len() as u64;
            let from = cursor.max(active.base).min(end);
            let offset = ceil_char_boundary(&active.buffer, (from - active.base) as usize);
            return Some(json!({
                "data": &active.buffer[offset..],
                "cursor": end,
                "done": false,
                "status": RunStatus::Running,
            }));
        }
        // Finished: the whole persisted tail, regardless of the caller's live
        // cursor — live cursors count the full stream, not tail offsets, and
        // clients replace their buffer on `done` anyway.
        let run = ws.history.iter().find(|r| r.id == run_id)?;
        Some(json!({
            "data": run.output_tail,
            "cursor": run.output_tail.len() as u64,
            "done": true,
            "status": run.status,
        }))
    }

    /* ----------------------------- host mode ----------------------------- */

    async fn run_host(
        &self,
        state: &AppState,
        workspace_id: &str,
        def: &TestDef,
        run_id: &str,
        cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    ) -> RunOutcome {
        let cwd = match host_cwd(state, workspace_id, def.repo.as_deref(), def.dir.as_deref()).await
        {
            Ok(cwd) => cwd,
            Err(message) => return RunOutcome::error(message),
        };

        let mut command = tokio::process::Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(&def.command)
            .current_dir(&cwd)
            .env("ACIDDOG_TEST_WORKSPACE", workspace_id)
            .env("ACIDDOG_TEST_NAME", &def.name)
            .env("ACIDDOG_TEST_RUN", run_id)
            .env("PATH", crate::taskman::script_path(state));
        for pair in &def.env {
            if let Some((key, value)) = pair.split_once('=') {
                command.env(key, value);
            }
        }

        let end = run_host_process(
            command,
            Duration::from_secs(def.timeout_secs),
            cancel_rx,
            |chunk| self.append_output(workspace_id, run_id, chunk),
        )
        .await;
        match end {
            ExecEnd::Exit(code) => RunOutcome::exit(code),
            ExecEnd::Timeout => RunOutcome::timeout(def.timeout_secs),
            ExecEnd::Cancelled => RunOutcome::cancelled(),
            ExecEnd::Error(message) => RunOutcome::error(message),
        }
    }

    /* ------------------------- environment mode ------------------------- */

    async fn run_env(
        &self,
        state: &AppState,
        workspace_id: &str,
        def: &TestDef,
        run_id: &str,
        cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    ) -> RunOutcome {
        let cfg = &state.cfg;
        let Some(env_ref) = &def.environment else {
            return RunOutcome::error("test has no environment block".into());
        };
        let ttl_minutes = env_ref
            .ttl_minutes
            .unwrap_or(def.timeout_secs.div_ceil(60) + 15);

        self.append_note(
            workspace_id,
            run_id,
            &format!(
                "creating environment from template \"{}\"…",
                env_ref.template
            ),
        );
        let env_token = match crate::env_control::issue_runner_capability(
            cfg,
            workspace_id,
            TEST_RUNNER_AGENT,
            run_id,
            &env_ref.template,
            ttl_minutes,
        )
        .await
        {
            Ok(token) => token,
            Err(e) => return RunOutcome::error(format!("environment capability: {e:#}")),
        };

        let outcome = self
            .run_env_inner(state, workspace_id, def, run_id, cancel_rx, &env_token)
            .await;

        // Always tear down: revoking the capability destroys every env it
        // owns (and their remote-control machines).
        if let Err(e) = crate::env_control::revoke(cfg, &env_token).await {
            tracing::warn!(run = run_id, "revoke test env capability: {e:#}");
        }
        self.append_note(workspace_id, run_id, "environment destroyed");
        outcome
    }

    async fn run_env_inner(
        &self,
        state: &AppState,
        workspace_id: &str,
        def: &TestDef,
        run_id: &str,
        cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
        env_token: &str,
    ) -> RunOutcome {
        let cfg = &state.cfg;
        let env_ref = def.environment.as_ref().expect("checked by caller");

        // Create + wait for ready.
        let overall_deadline = tokio::time::Instant::now() + Duration::from_secs(def.timeout_secs);
        let (env_id, machine) = match create_env_and_wait(
            cfg,
            env_token,
            &env_ref.template,
            &format!("test-{}", def.name),
            cancel_rx,
        )
        .await
        {
            EnvSetup::Ready { env_id, machine } => (env_id, machine),
            EnvSetup::Cancelled { env_id } => {
                let mut outcome = RunOutcome::cancelled();
                if let Some(env_id) = env_id {
                    outcome = outcome.with_env(&env_id);
                }
                return outcome;
            }
            EnvSetup::Failed { env_id, message } => {
                let mut outcome = RunOutcome::error(message);
                if let Some(env_id) = env_id {
                    outcome = outcome.with_env(&env_id);
                }
                return outcome;
            }
        };
        self.append_note(
            workspace_id,
            run_id,
            &format!("environment ready (machine {machine})"),
        );

        // Self-issue a remote-control capability for the env's machine.
        let rc_token = match crate::remote_control::issue_machine_token(
            cfg,
            workspace_id,
            TEST_RUNNER_AGENT,
            run_id,
            &machine,
        )
        .await
        {
            Ok(token) => token,
            Err(e) => {
                return RunOutcome::error(format!("remote-control capability: {e:#}"))
                    .with_env(&env_id)
            }
        };
        let outcome = self
            .exec_in_machine(
                state,
                workspace_id,
                def,
                run_id,
                cancel_rx,
                &rc_token,
                &machine,
                overall_deadline,
            )
            .await;
        if let Err(e) = crate::remote_control::revoke(cfg, &rc_token).await {
            tracing::warn!(run = run_id, "revoke test rc capability: {e:#}");
        }
        outcome.with_env(&env_id)
    }

    /// Drive the command through the machine's PTY shell (shared machinery in
    /// [`exec_script_in_machine`]).
    #[allow(clippy::too_many_arguments)]
    async fn exec_in_machine(
        &self,
        state: &AppState,
        workspace_id: &str,
        def: &TestDef,
        run_id: &str,
        cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
        rc_token: &str,
        machine: &str,
        deadline: tokio::time::Instant,
    ) -> RunOutcome {
        let script = env_script(state, workspace_id, def, run_id);
        let end = exec_script_in_machine(
            &state.cfg,
            rc_token,
            machine,
            &script,
            deadline,
            cancel_rx,
            |chunk| self.append_output(workspace_id, run_id, chunk),
        )
        .await;
        match end {
            ExecEnd::Exit(code) => RunOutcome::exit(code),
            ExecEnd::Timeout => RunOutcome::timeout(def.timeout_secs),
            ExecEnd::Cancelled => RunOutcome::cancelled(),
            ExecEnd::Error(message) => RunOutcome::error(message),
        }
    }
}

/* ------------------ shared execution machinery (tests + benchmarks) ------- */

/// How a generic command execution ended. Shared by the test runner and the
/// benchmark runner, which map it onto their own outcome types.
pub(crate) enum ExecEnd {
    Exit(Option<i32>),
    Timeout,
    Cancelled,
    Error(String),
}

/// Spawn `command` on the host (stdio piped, own process group) and stream
/// its merged output to `on_output` until exit/timeout/cancel. Timeout and
/// cancellation SIGKILL the whole process group.
pub(crate) async fn run_host_process(
    mut command: tokio::process::Command,
    timeout: Duration,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    mut on_output: impl FnMut(&str),
) -> ExecEnd {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        // Own process group so cancellation kills the whole recipe tree,
        // not just the `sh`.
        .process_group(0);

    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => return ExecEnd::Error(format!("could not start: {e}")),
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
                    // Drain window elapsed — the child already exited.
                    break ExecEnd::Exit(code);
                }
                kill_group(&mut child).await;
                break ExecEnd::Timeout;
            },
            _ = cancel_rx.changed() => {
                kill_group(&mut child).await;
                break ExecEnd::Cancelled;
            },
        }
    };
    if !pending.is_empty() {
        on_output(&pending);
    }
    end
}

/// The result of creating an ephemeral environment and waiting for ready.
pub(crate) enum EnvSetup {
    Ready {
        env_id: String,
        machine: String,
    },
    Cancelled {
        env_id: Option<String>,
    },
    Failed {
        env_id: Option<String>,
        message: String,
    },
}

/// `env.create` from a template under an issued capability token, then poll
/// `env.status` until the environment is ready (bounded by
/// [`ENV_CREATE_TIMEOUT`]).
pub(crate) async fn create_env_and_wait(
    cfg: &Config,
    env_token: &str,
    template: &str,
    name: &str,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> EnvSetup {
    let created = match crate::env_control::call_token(
        cfg,
        env_token,
        "env.create",
        json!({"template": template, "name": name}),
    )
    .await
    {
        Ok(created) => created,
        Err(e) => {
            return EnvSetup::Failed {
                env_id: None,
                message: format!("environment create: {e:#}"),
            }
        }
    };
    let Some(env_id) = created["environment"]["id"].as_str().map(str::to_owned) else {
        return EnvSetup::Failed {
            env_id: None,
            message: "environment create returned no id".into(),
        };
    };
    let create_deadline = tokio::time::Instant::now() + ENV_CREATE_TIMEOUT;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(2)) => {},
            _ = cancel_rx.changed() => return EnvSetup::Cancelled { env_id: Some(env_id) },
        }
        if tokio::time::Instant::now() >= create_deadline {
            return EnvSetup::Failed {
                env_id: Some(env_id),
                message: "environment did not become ready in time".into(),
            };
        }
        let status = match crate::env_control::call_token(
            cfg,
            env_token,
            "env.status",
            json!({"env": env_id}),
        )
        .await
        {
            Ok(status) => status,
            Err(e) => {
                return EnvSetup::Failed {
                    env_id: Some(env_id),
                    message: format!("environment status: {e:#}"),
                }
            }
        };
        let env = &status["environment"];
        match env["status"].as_str().unwrap_or("") {
            "ready" => match env["machine"].as_str() {
                Some(machine) => {
                    return EnvSetup::Ready {
                        env_id,
                        machine: machine.to_owned(),
                    }
                }
                None => {
                    return EnvSetup::Failed {
                        env_id: Some(env_id),
                        message: "ready environment has no machine".into(),
                    }
                }
            },
            "error" => {
                return EnvSetup::Failed {
                    env_id: Some(env_id),
                    message: format!(
                        "environment failed: {}",
                        env["error"].as_str().unwrap_or("unknown error")
                    ),
                }
            }
            _ => {}
        }
    }
}

/// Drive a script through a machine's PTY shell: one `shell.exec` with
/// `close: true` (the daemon appends an exit marker), polled via cursor-based
/// `shell.read`. The `[aciddog-exit:N]` marker line is filtered out of the
/// streamed output.
pub(crate) async fn exec_script_in_machine(
    cfg: &Config,
    rc_token: &str,
    machine: &str,
    script: &str,
    deadline: tokio::time::Instant,
    cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    mut on_output: impl FnMut(&str),
) -> ExecEnd {
    use base64::prelude::*;
    let shell = match crate::remote_control::call_token(
        cfg,
        rc_token,
        "shell.open",
        json!({"machine": machine}),
    )
    .await
    {
        Ok(v) => match v["shell"]["id"].as_str().map(str::to_owned) {
            Some(shell) => shell,
            None => return ExecEnd::Error("shell.open returned no id".into()),
        },
        Err(e) => return ExecEnd::Error(format!("shell open: {e:#}")),
    };

    if let Err(e) = crate::remote_control::call_token(
        cfg,
        rc_token,
        "shell.exec",
        json!({"shell": shell, "command": script, "close": true}),
    )
    .await
    {
        return ExecEnd::Error(format!("shell exec: {e:#}"));
    }

    // PTY output is merged and line-ish; buffer partial lines so the
    // daemon's `[aciddog-exit:N]` marker can be filtered out of the log.
    let mut cursor = 0u64;
    let mut linebuf = String::new();
    loop {
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(300)) => {},
            _ = cancel_rx.changed() => {
                let _ = crate::remote_control::call_token(
                    cfg, rc_token, "shell.close", json!({"shell": shell})).await;
                return ExecEnd::Cancelled;
            },
        }
        if tokio::time::Instant::now() >= deadline {
            let _ = crate::remote_control::call_token(
                cfg,
                rc_token,
                "shell.close",
                json!({"shell": shell}),
            )
            .await;
            return ExecEnd::Timeout;
        }
        let v = match crate::remote_control::call_token(
            cfg,
            rc_token,
            "shell.read",
            json!({"shell": shell, "cursor": cursor}),
        )
        .await
        {
            Ok(v) => v,
            Err(e) => return ExecEnd::Error(format!("shell read: {e:#}")),
        };
        if let Ok(data) = BASE64_STANDARD.decode(v["data"].as_str().unwrap_or("")) {
            linebuf.push_str(&String::from_utf8_lossy(&data));
            let mut out = String::new();
            while let Some(pos) = linebuf.find('\n') {
                let line: String = linebuf.drain(..=pos).collect();
                if !line.contains("[aciddog-exit:") {
                    out.push_str(&line);
                }
            }
            on_output(&out);
        }
        cursor = v["cursor"].as_u64().unwrap_or(cursor);
        if v["shell"]["exited"].as_bool().unwrap_or(false) {
            if !linebuf.is_empty() && !linebuf.contains("[aciddog-exit:") {
                let remainder = std::mem::take(&mut linebuf);
                on_output(&remainder);
            }
            let code = v["shell"]["exit_code"].as_i64().map(|c| c as i32);
            return ExecEnd::Exit(code);
        }
    }
}

/// Resolve a host run's working directory: the repo's main checkout (or the
/// workspace root), with `dir` joined and confined below it.
pub(crate) async fn host_cwd(
    state: &AppState,
    workspace_id: &str,
    repo: Option<&str>,
    dir: Option<&str>,
) -> Result<PathBuf, String> {
    let root = state
        .sessions
        .workspace_root(workspace_id)
        .ok_or_else(|| format!("workspace {workspace_id} has no directory"))?;
    let root =
        std::fs::canonicalize(&root).map_err(|e| format!("could not resolve workspace: {e}"))?;
    let base = crate::gitrepo::resolve_spawn_dir(state, &root, repo, None, None)
        .await
        .map_err(|e| format!("could not resolve repo checkout: {e:?}"))?;
    let Some(dir) = dir else {
        return Ok(base);
    };
    let rel = Path::new(dir);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("dir must be a relative path without ..".into());
    }
    let joined = base.join(rel);
    let canon =
        std::fs::canonicalize(&joined).map_err(|e| format!("dir {}: {e}", joined.display()))?;
    if !canon.starts_with(&base) {
        return Err("dir escapes the checkout".into());
    }
    Ok(canon)
}

/// The script run inside an ephemeral environment: exported env pairs +
/// `ACIDDOG_TEST_*` context (including the repo url so the command can
/// clone), then the test command.
fn env_script(state: &AppState, workspace_id: &str, def: &TestDef, run_id: &str) -> String {
    let mut exports = vec![
        format!(
            "export ACIDDOG_TEST_WORKSPACE={}",
            shell_quote(workspace_id)
        ),
        format!("export ACIDDOG_TEST_NAME={}", shell_quote(&def.name)),
        format!("export ACIDDOG_TEST_RUN={}", shell_quote(run_id)),
    ];
    if let Some(repo) = &def.repo {
        let url = state
            .sessions
            .snapshot()
            .workspaces
            .iter()
            .find(|w| w.id == workspace_id)
            .and_then(|w| {
                w.repos
                    .iter()
                    .find(|r| &r.name == repo)
                    .map(|r| r.url.clone())
            });
        if let Some(url) = url {
            exports.push(format!(
                "export ACIDDOG_TEST_REPO_URL={}",
                shell_quote(&url)
            ));
        }
    }
    for pair in &def.env {
        if let Some((key, value)) = pair.split_once('=') {
            exports.push(format!("export {key}={}", shell_quote(value)));
        }
    }
    format!("{}; {}", exports.join("; "), def.command)
}

pub(crate) fn shell_quote(value: &str) -> String {
    if !value.is_empty()
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:=@".contains(&b))
    {
        value.into()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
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

/// SIGKILL the child's whole process group (it was spawned with
/// `process_group(0)`), then reap it.
async fn kill_group(child: &mut tokio::process::Child) {
    if let Some(pid) = child.id() {
        unsafe {
            libc::killpg(pid as libc::pid_t, libc::SIGKILL);
        }
    }
    let _ = child.kill().await;
    let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
}

struct RunOutcome {
    status: RunStatus,
    exit_code: Option<i32>,
    env_id: Option<String>,
    error: Option<String>,
}

impl RunOutcome {
    fn exit(code: Option<i32>) -> Self {
        RunOutcome {
            status: match code {
                Some(0) => RunStatus::Passed,
                _ => RunStatus::Failed,
            },
            exit_code: code,
            env_id: None,
            error: None,
        }
    }
    fn error(message: String) -> Self {
        RunOutcome {
            status: RunStatus::Error,
            exit_code: None,
            env_id: None,
            error: Some(message),
        }
    }
    fn timeout(secs: u64) -> Self {
        RunOutcome {
            status: RunStatus::Timeout,
            exit_code: None,
            env_id: None,
            error: Some(format!("timed out after {secs}s")),
        }
    }
    fn cancelled() -> Self {
        RunOutcome {
            status: RunStatus::Cancelled,
            exit_code: None,
            env_id: None,
            error: None,
        }
    }
    fn with_env(mut self, env_id: &str) -> Self {
        self.env_id = Some(env_id.to_string());
        self
    }
}

/// Destroy leftover test-runner environments from a previous bridge life.
/// Active runs die with the bridge, so anything owned by `test-runner` is an
/// orphan; the env daemon's TTL reaper is the backstop if this fails too.
pub fn spawn_boot_reconcile(state: AppState) {
    tokio::spawn(async move {
        let envs = match crate::env_control::call(&state.cfg, "env.list", json!({})).await {
            Ok(v) => v["environments"].as_array().cloned().unwrap_or_default(),
            // The env daemon not running is normal — nothing to clean.
            Err(_) => return,
        };
        for env in envs {
            let live = matches!(
                env["status"].as_str().unwrap_or(""),
                "creating" | "ready" | "error"
            );
            if !live || env["owner_agent"].as_str() != Some(TEST_RUNNER_AGENT) {
                continue;
            }
            let Some(id) = env["id"].as_str() else {
                continue;
            };
            tracing::info!(env = id, "destroying orphaned test-runner environment");
            if let Err(e) =
                crate::env_control::call(&state.cfg, "env.destroy", json!({"env": id})).await
            {
                tracing::warn!(env = id, "orphan env destroy failed: {e:#}");
            }
        }
    });
}

/* -------------------------------- handlers ------------------------------- */

#[derive(Deserialize)]
pub struct RunReq {
    workspace_id: String,
    test: String,
}

pub async fn run_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RunReq>,
) -> Result<Json<Value>, ApiError> {
    let def = state
        .sessions
        .snapshot()
        .workspaces
        .iter()
        .find(|w| w.id == req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?
        .tests
        .iter()
        .find(|t| t.name == req.test)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("test \"{}\"", req.test)))?;
    let run = TestRuns::start(&state, &req.workspace_id, &def)?;
    Ok(Json(json!({ "run": run })))
}

#[derive(Deserialize)]
pub struct CancelReq {
    workspace_id: String,
    run_id: String,
}

pub async fn cancel_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CancelReq>,
) -> Result<Json<Value>, ApiError> {
    let run = state.tests.cancel(&req.workspace_id, &req.run_id)?;
    Ok(Json(json!({ "run": run })))
}

#[derive(Deserialize)]
pub struct RunsQuery {
    workspace: String,
    #[serde(default)]
    test: Option<String>,
}

pub async fn runs_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<RunsQuery>,
) -> Json<Value> {
    Json(json!({ "runs": state.tests.runs(&q.workspace, q.test.as_deref()) }))
}

#[derive(Deserialize)]
pub struct OutputQuery {
    workspace: String,
    run: String,
    #[serde(default)]
    cursor: u64,
}

pub async fn output_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<OutputQuery>,
) -> Result<Json<Value>, ApiError> {
    state
        .tests
        .read_output(&q.workspace, &q.run, q.cursor)
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("run {}", q.run)))
}

#[derive(Deserialize)]
pub struct TestDefSaveReq {
    workspace_id: String,
    #[serde(flatten)]
    def: TestDef,
    #[serde(default)]
    prev_name: Option<String>,
}

pub async fn def_save_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TestDefSaveReq>,
) -> Result<Json<Value>, ApiError> {
    let mut def = req.def;
    if !crate::workspace_store::valid_slug(&def.name) {
        return Err(ApiError::bad_request(
            "test name must be a kebab-case slug (lowercase letters, digits, hyphens)",
        ));
    }
    def.command = def.command.trim_end().to_string();
    if def.command.trim().is_empty() || def.command.len() > 4096 {
        return Err(ApiError::bad_request(
            "test command must be 1-4096 characters",
        ));
    }
    if !(1..=86_400).contains(&def.timeout_secs) {
        return Err(ApiError::bad_request(
            "test timeout_secs must be between 1 and 86400",
        ));
    }
    for pair in &def.env {
        if !crate::workspace_store::valid_env_pair(pair) {
            return Err(ApiError::bad_request(format!(
                "invalid env entry {pair:?} (expected KEY=VALUE)"
            )));
        }
    }
    if let Some(dir) = &def.dir {
        let rel = Path::new(dir);
        if rel.is_absolute()
            || rel
                .components()
                .any(|c| matches!(c, std::path::Component::ParentDir))
        {
            return Err(ApiError::bad_request(
                "test dir must be a relative path without ..",
            ));
        }
    }
    let root = state
        .sessions
        .workspace_root(&req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?;
    if let Some(repo) = &def.repo {
        let ws = crate::workspace_store::read(&root)
            .map_err(|e| ApiError::internal(format!("read workspace: {e:#}")))?;
        if !ws.repos.iter().any(|r| &r.name == repo) {
            return Err(ApiError::bad_request(format!(
                "no repo named \"{repo}\" in this workspace"
            )));
        }
    }
    if let Some(env_ref) = &def.environment {
        if env_ref.template.trim().is_empty() {
            return Err(ApiError::bad_request("environment template is required"));
        }
        crate::env_control::validate_template(&state.cfg, &env_ref.template)
            .await
            .map_err(|e| ApiError::bad_request(format!("{e:#}")))?;
    }
    let prev_name = req.prev_name;
    let workspace_id = req.workspace_id.clone();
    let tests = {
        let root = root.clone();
        tokio::task::spawn_blocking(move || {
            crate::workspace_store::upsert_test(&root, def, prev_name.as_deref())?;
            Ok::<_, anyhow::Error>(crate::workspace_store::read(&root)?.tests)
        })
        .await
        .map_err(|e| ApiError::internal(format!("save test: {e}")))?
        .map_err(|e| ApiError::bad_request(format!("save test: {e:#}")))?
    };
    state.sessions.refresh_workspace_tests(&workspace_id);
    Ok(Json(json!({ "tests": tests })))
}

#[derive(Deserialize)]
pub struct TestDefDeleteReq {
    workspace_id: String,
    name: String,
}

pub async fn def_delete_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<TestDefDeleteReq>,
) -> Result<Json<Value>, ApiError> {
    if state.tests.is_test_active(&req.workspace_id, &req.name) {
        return Err(ApiError::bad_request(
            "test has an active run — cancel it first",
        ));
    }
    let root = state
        .sessions
        .workspace_root(&req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?;
    let name = req.name;
    let tests = tokio::task::spawn_blocking(move || {
        crate::workspace_store::delete_test(&root, &name)?;
        Ok::<_, anyhow::Error>(crate::workspace_store::read(&root)?.tests)
    })
    .await
    .map_err(|e| ApiError::internal(format!("delete test: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("delete test: {e:#}")))?;
    state.sessions.refresh_workspace_tests(&req.workspace_id);
    Ok(Json(json!({ "tests": tests })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tail_and_boundary_helpers_are_char_safe() {
        assert_eq!(tail_chars("héllo wörld", 5), "wörld");
        assert_eq!(tail_chars("abc", 10), "abc");
        let s = "aé"; // 'é' spans bytes 1..3
        assert_eq!(ceil_char_boundary(s, 2), 3);
        assert_eq!(ceil_char_boundary(s, 5), 3);
    }

    #[test]
    fn shell_quote_escapes_awkward_values() {
        assert_eq!(shell_quote("simple-1.0"), "simple-1.0");
        assert_eq!(shell_quote("with space"), "'with space'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
    }

    #[test]
    fn run_outcome_maps_exit_codes() {
        assert_eq!(RunOutcome::exit(Some(0)).status, RunStatus::Passed);
        assert_eq!(RunOutcome::exit(Some(3)).status, RunStatus::Failed);
        assert_eq!(RunOutcome::exit(None).status, RunStatus::Failed);
    }
}
