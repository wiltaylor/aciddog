//! Workspace benchmark runner: `benchmark` blocks in workspace.wcl test
//! local models (and provider subscriptions) by running one command per case,
//! **sequentially** — that's the "switch between model configurations"
//! semantic. A `model` case first deploys that configuration through the
//! aciddog-model daemon (`deploy.create`), waits until it is `running`, runs
//! the command with `ACIDDOG_BENCH_*` context exported, and always destroys
//! the deployment afterwards; a `subscription` case passes the account ref
//! through; a case with neither is a baseline.
//!
//! Like the test runner (`testrunner.rs`, whose execution machinery this
//! module shares), the command runs on the host in the repo's main checkout
//! or — with an `environment` block — inside a fresh ephemeral environment
//! per case under the reserved pseudo-agent `bench-runner`. Whatever the
//! command prints is the measurement channel: the bounded per-case output
//! tail is kept on the run record (this is how web data gathered from inside
//! the environment comes back), and any output line of the form
//! `ACIDDOG_BENCH_RESULT {json-object}` merges into the case's `metrics`.
//!
//! Live output streams on the event bus (`benchmark_output`, cursor-based,
//! tagged with the case) with `benchmark_changed` on status transitions; run
//! history persists as one JSON file per workspace under
//! `cfg.benchmark_runs_dir` and survives bridge restarts (a run in flight at
//! shutdown surfaces as `error`, and its recorded deployments/environments
//! are destroyed by the boot reconcile).

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::Json;
use forge_server::EventBus;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::auth::AuthUser;
use crate::config::Config;
use crate::error::ApiError;
use crate::routes::AppState;
use crate::testrunner::{
    ceil_char_boundary, create_env_and_wait, exec_script_in_machine, host_cwd, new_run_id,
    run_host_process, shell_quote, tail_chars, unix_now, EnvSetup, ExecEnd, RunStatus,
    MAX_LIVE_BUFFER, MAX_TAIL_CHARS, TRIMMED_LIVE_BUFFER,
};
use crate::workspace_store::{BenchCaseDef, BenchmarkDef};

/// The identity benchmark environment capabilities are issued under.
/// Reserved: agent definitions may not take this name.
pub const BENCH_RUNNER_AGENT: &str = "bench-runner";

/// Prefix every case deployment name carries (`bench-<runid>-<case>`).
const DEPLOY_NAME_PREFIX: &str = "bench";
/// How long a model deployment may take to reach `running` — weight pulls
/// can be very long, so this is generous and independent of the case timeout.
const DEPLOY_TIMEOUT: Duration = Duration::from_secs(4 * 3600);
const DEPLOY_POLL: Duration = Duration::from_secs(3);
/// Bounded output stored per case on the persisted run record.
const MAX_CASE_TAIL_CHARS: usize = 16_000;
/// History caps: per workspace and per benchmark definition (newest kept).
const MAX_RUNS_PER_WORKSPACE: usize = 100;
const MAX_RUNS_PER_BENCHMARK: usize = 20;

/// The output-line prefix a benchmark command uses to report metrics.
const METRIC_PREFIX: &str = "ACIDDOG_BENCH_RESULT";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseStatus {
    Pending,
    Running,
    Passed,
    Failed,
    Error,
    Timeout,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchCaseResult {
    pub name: String,
    pub status: CaseStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default)]
    pub output_tail: String,
    /// Merged `ACIDDOG_BENCH_RESULT {…}` objects the command emitted.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub metrics: Map<String, Value>,
    /// aciddog-model deployment id (model cases only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deployment: Option<String>,
    /// Ephemeral environment id (environment mode only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub env_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl BenchCaseResult {
    fn pending(name: &str) -> Self {
        BenchCaseResult {
            name: name.to_string(),
            status: CaseStatus::Pending,
            exit_code: None,
            duration_ms: None,
            output_tail: String::new(),
            metrics: Map::new(),
            deployment: None,
            env_id: None,
            error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BenchRun {
    pub id: String,
    pub workspace_id: String,
    pub benchmark: String,
    pub status: RunStatus,
    /// Unix seconds.
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    pub cases: Vec<BenchCaseResult>,
    /// Whole-run output tail (all cases + lifecycle notes).
    #[serde(default)]
    pub output_tail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Overall status of a finished (or dying) run from its case statuses:
/// pending/running mean the run is still going; otherwise cancellation wins,
/// then error, then timeout; passed only when every case passed.
pub(crate) fn derive_status(cases: &[BenchCaseResult]) -> RunStatus {
    let any = |status: CaseStatus| cases.iter().any(|c| c.status == status);
    if any(CaseStatus::Pending) || any(CaseStatus::Running) {
        return RunStatus::Running;
    }
    if any(CaseStatus::Cancelled) {
        return RunStatus::Cancelled;
    }
    if any(CaseStatus::Error) {
        return RunStatus::Error;
    }
    if any(CaseStatus::Timeout) {
        return RunStatus::Timeout;
    }
    if !cases.is_empty() && cases.iter().all(|c| c.status == CaseStatus::Passed) {
        return RunStatus::Passed;
    }
    RunStatus::Failed
}

/// Parse one output line as a metric report: `ACIDDOG_BENCH_RESULT {json}`.
/// Returns the object's members; anything malformed is ignored (None).
pub(crate) fn parse_metric_line(line: &str) -> Option<Map<String, Value>> {
    let rest = line.trim().strip_prefix(METRIC_PREFIX)?;
    match serde_json::from_str::<Value>(rest.trim()) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

/// Mark runs that were `running` when the bridge died as terminal errors and
/// collect the deployment ids their unfinished cases had live (the boot
/// reconcile destroys them). Returns those deployment ids; `true` in the
/// tuple means something changed.
pub(crate) fn mark_orphans(runs: &mut [BenchRun]) -> (Vec<String>, bool) {
    let mut orphan_deployments = Vec::new();
    let mut dirty = false;
    for run in runs.iter_mut() {
        if run.status != RunStatus::Running {
            continue;
        }
        for case in &mut run.cases {
            if matches!(case.status, CaseStatus::Pending | CaseStatus::Running) {
                if case.status == CaseStatus::Running {
                    if let Some(deploy) = &case.deployment {
                        orphan_deployments.push(deploy.clone());
                    }
                }
                case.status = CaseStatus::Error;
                case.error = Some("bridge restarted while the benchmark was running".into());
            }
        }
        run.status = RunStatus::Error;
        run.error = Some("bridge restarted while the benchmark was running".into());
        run.finished_at = Some(unix_now());
        dirty = true;
    }
    (orphan_deployments, dirty)
}

/// Enforce the history caps (never dropping active runs): newest
/// [`MAX_RUNS_PER_BENCHMARK`] per definition, [`MAX_RUNS_PER_WORKSPACE`]
/// overall. `history` is newest-first.
pub(crate) fn enforce_caps(
    history: &mut Vec<BenchRun>,
    active: &std::collections::HashSet<String>,
) {
    let mut per_bench: HashMap<String, usize> = HashMap::new();
    let mut kept = 0usize;
    history.retain(|r| {
        if active.contains(&r.id) {
            return true;
        }
        let seen = per_bench.entry(r.benchmark.clone()).or_insert(0);
        *seen += 1;
        if *seen > MAX_RUNS_PER_BENCHMARK || kept >= MAX_RUNS_PER_WORKSPACE {
            return false;
        }
        kept += 1;
        true
    });
}

/// Output capture for the case currently executing.
struct CaseCapture {
    index: usize,
    name: String,
    started: Instant,
    /// Bounded tail of this case's output.
    tail: String,
    /// Partial-line buffer for metric scanning.
    linebuf: String,
    metrics: Map<String, Value>,
}

struct ActiveRun {
    benchmark: String,
    buffer: String,
    /// Byte cursor of the buffer's first byte (bytes trimmed off the front).
    base: u64,
    started: Instant,
    cancel: tokio::sync::watch::Sender<bool>,
    case: Option<CaseCapture>,
}

#[derive(Default)]
struct WorkspaceRuns {
    /// Newest first.
    history: Vec<BenchRun>,
    active: HashMap<String, ActiveRun>,
}

struct Inner {
    cfg: Arc<Config>,
    bus: EventBus,
    /// Std mutex, never held across an await (the sessions-store rule).
    state: Mutex<HashMap<String, WorkspaceRuns>>,
    /// Deployment ids recorded on runs orphaned by a bridge restart; drained
    /// by the boot reconcile.
    orphan_deployments: Mutex<Vec<String>>,
}

#[derive(Clone)]
pub struct BenchRuns(Arc<Inner>);

impl BenchRuns {
    pub fn new(cfg: Arc<Config>, bus: EventBus) -> Self {
        let runs = BenchRuns(Arc::new(Inner {
            cfg,
            bus,
            state: Mutex::new(HashMap::new()),
            orphan_deployments: Mutex::new(Vec::new()),
        }));
        runs.load();
        runs
    }

    /// Load persisted histories; a run that was `running` when the bridge
    /// died can never finish, so it becomes a terminal `error` (its
    /// deployments are remembered for the boot reconcile).
    fn load(&self) {
        let dir = &self.0.cfg.benchmark_runs_dir;
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(dir = %dir.display(), "read benchmark-run history: {e}");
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
            let mut runs: Vec<BenchRun> = match std::fs::read_to_string(&path)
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
                    tracing::warn!(path = %path.display(), "parse benchmark-run history: {e:#}");
                    continue;
                }
            };
            let (orphans, dirty) = mark_orphans(&mut runs);
            if !orphans.is_empty() {
                self.0.orphan_deployments.lock().unwrap().extend(orphans);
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
    fn persist(&self, workspace_id: &str, history: &[BenchRun]) {
        let dir = &self.0.cfg.benchmark_runs_dir;
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::warn!(dir = %dir.display(), "create benchmark-run dir: {e}");
            return;
        }
        let path = dir.join(format!("{workspace_id}.json"));
        let tmp = dir.join(format!(".{workspace_id}.json.tmp"));
        let body = json!({ "runs": history }).to_string();
        if let Err(e) = std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, &path)) {
            tracing::warn!(path = %path.display(), "persist benchmark runs: {e}");
        }
    }

    fn publish_changed(
        &self,
        workspace_id: &str,
        benchmark: &str,
        run_id: &str,
        status: RunStatus,
        case: Option<&str>,
    ) {
        self.0.bus.publish(
            "benchmark_changed",
            json!({
                "workspace_id": workspace_id,
                "benchmark": benchmark,
                "run_id": run_id,
                "status": status,
                "case": case,
            }),
        );
    }

    /// Runs for one workspace (newest first), including active ones.
    pub fn runs(&self, workspace_id: &str, benchmark: Option<&str>) -> Vec<BenchRun> {
        let state = self.0.state.lock().unwrap();
        state
            .get(workspace_id)
            .map(|ws| {
                ws.history
                    .iter()
                    .filter(|r| benchmark.is_none_or(|b| r.benchmark == b))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn is_benchmark_active(&self, workspace_id: &str, benchmark: &str) -> bool {
        let state = self.0.state.lock().unwrap();
        state
            .get(workspace_id)
            .is_some_and(|ws| ws.active.values().any(|a| a.benchmark == benchmark))
    }

    /// Start a run. One active run per benchmark definition; distinct
    /// definitions run concurrently.
    pub fn start(
        state: &AppState,
        workspace_id: &str,
        def: &BenchmarkDef,
    ) -> Result<BenchRun, ApiError> {
        let runs = state.benchmarks.clone();
        let (cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
        let run = {
            let mut s = runs.0.state.lock().unwrap();
            let ws = s.entry(workspace_id.to_string()).or_default();
            if ws.active.values().any(|a| a.benchmark == def.name) {
                return Err(ApiError::conflict(format!(
                    "benchmark \"{}\" is already running",
                    def.name
                )));
            }
            let run = BenchRun {
                id: new_run_id("br"),
                workspace_id: workspace_id.to_string(),
                benchmark: def.name.clone(),
                status: RunStatus::Running,
                started_at: unix_now(),
                finished_at: None,
                duration_ms: None,
                cases: def
                    .cases
                    .iter()
                    .map(|c| BenchCaseResult::pending(&c.name))
                    .collect(),
                output_tail: String::new(),
                error: None,
            };
            ws.active.insert(
                run.id.clone(),
                ActiveRun {
                    benchmark: def.name.clone(),
                    buffer: String::new(),
                    base: 0,
                    started: Instant::now(),
                    cancel: cancel_tx,
                    case: None,
                },
            );
            ws.history.insert(0, run.clone());
            let history = ws.history.clone();
            drop(s);
            runs.persist(workspace_id, &history);
            run
        };
        runs.publish_changed(workspace_id, &def.name, &run.id, RunStatus::Running, None);

        let state = state.clone();
        let def = def.clone();
        let run_id = run.id.clone();
        let workspace_id = workspace_id.to_string();
        tokio::spawn(async move {
            let runs = state.benchmarks.clone();
            runs.execute(&state, &workspace_id, &def, &run_id, &mut cancel_rx)
                .await;
        });
        Ok(run)
    }

    /// Signal cancellation; the run future observes it, cleans up the current
    /// case's deployment/environment and finalizes.
    pub fn cancel(&self, workspace_id: &str, run_id: &str) -> Result<BenchRun, ApiError> {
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

    /// Append output to the live run buffer (tagged with the current case),
    /// feed the case capture (tail + metric scanning) and publish a
    /// `benchmark_output` chunk.
    fn append_output(&self, workspace_id: &str, run_id: &str, data: &str) {
        if data.is_empty() {
            return;
        }
        let (cursor, case) = {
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
            let case = active.case.as_mut().map(|capture| {
                capture.tail.push_str(data);
                if capture.tail.len() > 2 * MAX_CASE_TAIL_CHARS {
                    capture.tail = tail_chars(&capture.tail, MAX_CASE_TAIL_CHARS);
                }
                capture.linebuf.push_str(data);
                while let Some(pos) = capture.linebuf.find('\n') {
                    let line: String = capture.linebuf.drain(..=pos).collect();
                    if let Some(metrics) = parse_metric_line(&line) {
                        capture.metrics.extend(metrics);
                    }
                }
                capture.name.clone()
            });
            (active.base + active.buffer.len() as u64, case)
        };
        self.0.bus.publish(
            "benchmark_output",
            json!({
                "workspace_id": workspace_id,
                "run_id": run_id,
                "case": case,
                "cursor": cursor,
                "data": data,
            }),
        );
    }

    /// A lifecycle line ("deploying model…") written into the run log.
    fn append_note(&self, workspace_id: &str, run_id: &str, note: &str) {
        self.append_output(workspace_id, run_id, &format!("[bench-runner] {note}\n"));
    }

    /// Mutate one case of an in-flight run's history record, persist and
    /// notify (the `benchmark_changed` event carries the run status).
    fn update_case(
        &self,
        workspace_id: &str,
        run_id: &str,
        case_index: usize,
        publish: bool,
        f: impl FnOnce(&mut BenchCaseResult),
    ) {
        let changed = {
            let mut state = self.0.state.lock().unwrap();
            let Some(ws) = state.get_mut(workspace_id) else {
                return;
            };
            let Some(run) = ws.history.iter_mut().find(|r| r.id == run_id) else {
                return;
            };
            let Some(case) = run.cases.get_mut(case_index) else {
                return;
            };
            f(case);
            let info = (run.benchmark.clone(), run.status, case.name.clone());
            let history = ws.history.clone();
            Some((info, history))
        };
        let Some(((benchmark, status, case_name), history)) = changed else {
            return;
        };
        self.persist(workspace_id, &history);
        if publish {
            self.publish_changed(workspace_id, &benchmark, run_id, status, Some(&case_name));
        }
    }

    /// Begin a case: reset the capture and mark the case running. The
    /// lifecycle note lands before the capture starts, so case tails carry
    /// only the command's own output.
    fn begin_case(&self, workspace_id: &str, run_id: &str, case_index: usize, name: &str) {
        self.append_note(workspace_id, run_id, &format!("case \"{name}\" starting"));
        {
            let mut state = self.0.state.lock().unwrap();
            if let Some(active) = state
                .get_mut(workspace_id)
                .and_then(|ws| ws.active.get_mut(run_id))
            {
                active.case = Some(CaseCapture {
                    index: case_index,
                    name: name.to_string(),
                    started: Instant::now(),
                    tail: String::new(),
                    linebuf: String::new(),
                    metrics: Map::new(),
                });
            }
        }
        self.update_case(workspace_id, run_id, case_index, true, |case| {
            case.status = CaseStatus::Running;
        });
    }

    /// Finish the current case: fold the capture (tail, metrics, duration)
    /// and the outcome into the run record.
    fn finish_case(&self, workspace_id: &str, run_id: &str, outcome: CaseOutcome) {
        let capture = {
            let mut state = self.0.state.lock().unwrap();
            state
                .get_mut(workspace_id)
                .and_then(|ws| ws.active.get_mut(run_id))
                .and_then(|active| active.case.take())
        };
        let Some(capture) = capture else {
            return;
        };
        self.append_note(
            workspace_id,
            run_id,
            &format!(
                "case \"{}\" finished: {}",
                capture.name,
                match outcome.status {
                    CaseStatus::Passed => "passed".to_string(),
                    CaseStatus::Failed => "failed".to_string(),
                    CaseStatus::Timeout => "timeout".to_string(),
                    CaseStatus::Cancelled => "cancelled".to_string(),
                    other => format!("{other:?}").to_lowercase(),
                }
            ),
        );
        self.update_case(workspace_id, run_id, capture.index, true, move |case| {
            case.status = outcome.status;
            case.exit_code = outcome.exit_code;
            case.duration_ms = Some(capture.started.elapsed().as_millis() as u64);
            case.output_tail = tail_chars(&capture.tail, MAX_CASE_TAIL_CHARS);
            case.metrics = capture.metrics;
            if outcome.deployment.is_some() {
                case.deployment = outcome.deployment;
            }
            if outcome.env_id.is_some() {
                case.env_id = outcome.env_id;
            }
            case.error = outcome.error;
        });
    }

    /// Move an active run to its terminal record, persist and notify.
    fn finalize(&self, workspace_id: &str, benchmark: &str, run_id: &str) {
        let (history, status) = {
            let mut state = self.0.state.lock().unwrap();
            let Some(ws) = state.get_mut(workspace_id) else {
                return;
            };
            let Some(active) = ws.active.remove(run_id) else {
                return;
            };
            let mut status = RunStatus::Error;
            if let Some(run) = ws.history.iter_mut().find(|r| r.id == run_id) {
                // Cases that never started were cancelled with the run.
                for case in &mut run.cases {
                    if matches!(case.status, CaseStatus::Pending | CaseStatus::Running) {
                        case.status = CaseStatus::Cancelled;
                    }
                }
                run.status = derive_status(&run.cases);
                run.finished_at = Some(unix_now());
                run.duration_ms = Some(active.started.elapsed().as_millis() as u64);
                run.output_tail = tail_chars(&active.buffer, MAX_TAIL_CHARS);
                status = run.status;
            }
            let active_ids: std::collections::HashSet<String> = ws.active.keys().cloned().collect();
            enforce_caps(&mut ws.history, &active_ids);
            (ws.history.clone(), status)
        };
        self.persist(workspace_id, &history);
        self.publish_changed(workspace_id, benchmark, run_id, status, None);
    }

    /// Live-buffer replay for reconnecting clients: bytes after `cursor`.
    /// Finished runs serve the persisted run tail with `done: true`.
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
        let run = ws.history.iter().find(|r| r.id == run_id)?;
        Some(json!({
            "data": run.output_tail,
            "cursor": run.output_tail.len() as u64,
            "done": true,
            "status": run.status,
        }))
    }

    /* ------------------------------ execution ----------------------------- */

    /// The run future: cases in definition order, strictly sequential.
    async fn execute(
        &self,
        state: &AppState,
        workspace_id: &str,
        def: &BenchmarkDef,
        run_id: &str,
        cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    ) {
        for (index, case) in def.cases.iter().enumerate() {
            if *cancel_rx.borrow() {
                // finalize() marks the untouched cases cancelled.
                break;
            }
            self.begin_case(workspace_id, run_id, index, &case.name);
            let outcome = self
                .run_case(state, workspace_id, def, case, run_id, cancel_rx)
                .await;
            let cancelled = outcome.status == CaseStatus::Cancelled;
            self.finish_case(workspace_id, run_id, outcome);
            if cancelled {
                break;
            }
        }
        self.finalize(workspace_id, &def.name, run_id);
    }

    /// One case: deploy the model configuration when present, run the
    /// command (host or ephemeral environment), always tear the deployment
    /// down again.
    async fn run_case(
        &self,
        state: &AppState,
        workspace_id: &str,
        def: &BenchmarkDef,
        case: &BenchCaseDef,
        run_id: &str,
        cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    ) -> CaseOutcome {
        let mut deployment: Option<String> = None;
        let mut api_port: Option<u64> = None;

        if let Some(model) = &case.model {
            let name = format!("{DEPLOY_NAME_PREFIX}-{run_id}-{}", case.name);
            self.append_note(
                workspace_id,
                run_id,
                &format!(
                    "deploying model {} ({} on {})…",
                    model.model, model.runner, model.target
                ),
            );
            let mut params = json!({
                "target": model.target,
                "model": model.model,
                "runner": model.runner,
                "name": name,
            });
            if let Some(port) = model.port {
                params["port"] = json!(port);
            }
            if !model.options.is_empty() {
                let mut options = Map::new();
                for pair in &model.options {
                    if let Some((key, value)) = pair.split_once('=') {
                        options.insert(key.to_string(), json!(value));
                    }
                }
                params["options"] = Value::Object(options);
            }
            if let Some(url) = crate::model_control::blob_base_url(&state.cfg).await {
                params["blob_base_url"] = json!(url);
            }
            let created =
                match crate::model_control::call(&state.cfg, "deploy.create", params).await {
                    Ok(created) => created,
                    Err(e) => {
                        return CaseOutcome::error(format!("model deploy: {e:#}"));
                    }
                };
            let Some(deploy_id) = created["deployment"]["id"].as_str().map(str::to_owned) else {
                return CaseOutcome::error("deploy.create returned no id".into());
            };
            api_port = created["deployment"]["api_port"].as_u64();
            deployment = Some(deploy_id.clone());
            // Record the deployment immediately so a bridge crash can still
            // find and destroy it at boot.
            if let Some(index) = self.case_index(workspace_id, run_id) {
                let recorded = deploy_id.clone();
                self.update_case(workspace_id, run_id, index, false, move |case| {
                    case.deployment = Some(recorded);
                });
            }

            if let Err(outcome) = self
                .wait_for_deploy(state, workspace_id, run_id, &deploy_id, cancel_rx)
                .await
            {
                self.destroy_deployment(state, workspace_id, run_id, &deploy_id)
                    .await;
                return outcome.with_deployment(&deploy_id);
            }
            self.append_note(workspace_id, run_id, "model deployment running");
        }

        let outcome = if def.environment.is_some() {
            self.run_case_env(state, workspace_id, def, case, run_id, cancel_rx, api_port)
                .await
        } else {
            self.run_case_host(state, workspace_id, def, case, run_id, cancel_rx, api_port)
                .await
        };

        let outcome = match &deployment {
            Some(deploy_id) => {
                self.destroy_deployment(state, workspace_id, run_id, deploy_id)
                    .await;
                outcome.with_deployment(deploy_id)
            }
            None => outcome,
        };
        outcome
    }

    /// Index of the currently capturing case (deployment bookkeeping).
    fn case_index(&self, workspace_id: &str, run_id: &str) -> Option<usize> {
        let state = self.0.state.lock().unwrap();
        state
            .get(workspace_id)
            .and_then(|ws| ws.active.get(run_id))
            .and_then(|active| active.case.as_ref())
            .map(|capture| capture.index)
    }

    /// Poll `deploy.status` until `running`; pulling states can take hours,
    /// so the ceiling is [`DEPLOY_TIMEOUT`], not the case timeout.
    async fn wait_for_deploy(
        &self,
        state: &AppState,
        workspace_id: &str,
        run_id: &str,
        deploy_id: &str,
        cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
    ) -> Result<(), CaseOutcome> {
        let deadline = tokio::time::Instant::now() + DEPLOY_TIMEOUT;
        let mut last_status = String::new();
        loop {
            tokio::select! {
                _ = tokio::time::sleep(DEPLOY_POLL) => {},
                _ = cancel_rx.changed() => return Err(CaseOutcome::cancelled()),
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(CaseOutcome::error(
                    "model deployment did not become running in time".into(),
                ));
            }
            let status = match crate::model_control::call(
                &state.cfg,
                "deploy.status",
                json!({"deploy": deploy_id}),
            )
            .await
            {
                Ok(status) => status,
                Err(e) => return Err(CaseOutcome::error(format!("deploy status: {e:#}"))),
            };
            let deploy = &status["deployment"];
            let phase = deploy["status"].as_str().unwrap_or("");
            if phase != last_status {
                last_status = phase.to_string();
                self.append_note(workspace_id, run_id, &format!("deployment {phase}"));
            }
            match phase {
                "running" => return Ok(()),
                "error" | "stopped" | "stopping" => {
                    return Err(CaseOutcome::error(format!(
                        "model deployment {phase}: {}",
                        deploy["error"].as_str().unwrap_or("no error detail")
                    )))
                }
                // pending | pulling | starting | unhealthy → keep waiting.
                _ => {}
            }
        }
    }

    async fn destroy_deployment(
        &self,
        state: &AppState,
        workspace_id: &str,
        run_id: &str,
        deploy_id: &str,
    ) {
        match crate::model_control::call(&state.cfg, "deploy.destroy", json!({"deploy": deploy_id}))
            .await
        {
            Ok(_) => self.append_note(workspace_id, run_id, "model deployment destroyed"),
            Err(e) => {
                tracing::warn!(
                    run = run_id,
                    deploy = deploy_id,
                    "bench deploy destroy: {e:#}"
                );
                self.append_note(
                    workspace_id,
                    run_id,
                    &format!("model deployment destroy failed: {e:#}"),
                );
            }
        }
    }

    /* ----------------------------- host mode ----------------------------- */

    #[allow(clippy::too_many_arguments)]
    async fn run_case_host(
        &self,
        state: &AppState,
        workspace_id: &str,
        def: &BenchmarkDef,
        case: &BenchCaseDef,
        run_id: &str,
        cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
        api_port: Option<u64>,
    ) -> CaseOutcome {
        let cwd = match host_cwd(state, workspace_id, def.repo.as_deref(), def.dir.as_deref()).await
        {
            Ok(cwd) => cwd,
            Err(message) => return CaseOutcome::error(message),
        };

        let mut command = tokio::process::Command::new("/bin/sh");
        command
            .arg("-c")
            .arg(&def.command)
            .current_dir(&cwd)
            .env("PATH", crate::taskman::script_path(state));
        for (key, value) in case_env_vars(workspace_id, def, case, run_id, api_port) {
            command.env(key, value);
        }
        for pair in def.env.iter().chain(&case.env) {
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
        CaseOutcome::from_exec(end, def.timeout_secs)
    }

    /* ------------------------- environment mode ------------------------- */

    #[allow(clippy::too_many_arguments)]
    async fn run_case_env(
        &self,
        state: &AppState,
        workspace_id: &str,
        def: &BenchmarkDef,
        case: &BenchCaseDef,
        run_id: &str,
        cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
        api_port: Option<u64>,
    ) -> CaseOutcome {
        let cfg = &state.cfg;
        let Some(env_ref) = &def.environment else {
            return CaseOutcome::error("benchmark has no environment block".into());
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
            BENCH_RUNNER_AGENT,
            run_id,
            &env_ref.template,
            ttl_minutes,
        )
        .await
        {
            Ok(token) => token,
            Err(e) => return CaseOutcome::error(format!("environment capability: {e:#}")),
        };

        let outcome = self
            .run_case_env_inner(
                state,
                workspace_id,
                def,
                case,
                run_id,
                cancel_rx,
                &env_token,
                api_port,
            )
            .await;

        // Always tear down: revoking the capability destroys every env it
        // owns (and their remote-control machines).
        if let Err(e) = crate::env_control::revoke(cfg, &env_token).await {
            tracing::warn!(run = run_id, "revoke bench env capability: {e:#}");
        }
        self.append_note(workspace_id, run_id, "environment destroyed");
        outcome
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_case_env_inner(
        &self,
        state: &AppState,
        workspace_id: &str,
        def: &BenchmarkDef,
        case: &BenchCaseDef,
        run_id: &str,
        cancel_rx: &mut tokio::sync::watch::Receiver<bool>,
        env_token: &str,
        api_port: Option<u64>,
    ) -> CaseOutcome {
        let cfg = &state.cfg;
        let env_ref = def.environment.as_ref().expect("checked by caller");
        let overall_deadline = tokio::time::Instant::now() + Duration::from_secs(def.timeout_secs);

        let (env_id, machine) = match create_env_and_wait(
            cfg,
            env_token,
            &env_ref.template,
            &format!("bench-{}-{}", def.name, case.name),
            cancel_rx,
        )
        .await
        {
            EnvSetup::Ready { env_id, machine } => (env_id, machine),
            EnvSetup::Cancelled { env_id } => return CaseOutcome::cancelled().with_env_opt(env_id),
            EnvSetup::Failed { env_id, message } => {
                return CaseOutcome::error(message).with_env_opt(env_id)
            }
        };
        self.append_note(
            workspace_id,
            run_id,
            &format!("environment ready (machine {machine})"),
        );

        let rc_token = match crate::remote_control::issue_machine_token(
            cfg,
            workspace_id,
            BENCH_RUNNER_AGENT,
            run_id,
            &machine,
        )
        .await
        {
            Ok(token) => token,
            Err(e) => {
                return CaseOutcome::error(format!("remote-control capability: {e:#}"))
                    .with_env_opt(Some(env_id))
            }
        };

        let script = env_script(state, workspace_id, def, case, run_id, api_port);
        let end = exec_script_in_machine(
            cfg,
            &rc_token,
            &machine,
            &script,
            overall_deadline,
            cancel_rx,
            |chunk| self.append_output(workspace_id, run_id, chunk),
        )
        .await;
        if let Err(e) = crate::remote_control::revoke(cfg, &rc_token).await {
            tracing::warn!(run = run_id, "revoke bench rc capability: {e:#}");
        }
        CaseOutcome::from_exec(end, def.timeout_secs).with_env_opt(Some(env_id))
    }
}

/// The `ACIDDOG_BENCH_*` context exported into every case command.
fn case_env_vars(
    workspace_id: &str,
    def: &BenchmarkDef,
    case: &BenchCaseDef,
    run_id: &str,
    api_port: Option<u64>,
) -> Vec<(String, String)> {
    let mut vars = vec![
        ("ACIDDOG_BENCH".into(), def.name.clone()),
        ("ACIDDOG_BENCH_WORKSPACE".into(), workspace_id.to_string()),
        ("ACIDDOG_BENCH_RUN".into(), run_id.to_string()),
        ("ACIDDOG_BENCH_CASE".into(), case.name.clone()),
    ];
    if let Some(model) = &case.model {
        vars.push(("ACIDDOG_BENCH_MODEL".into(), model.model.clone()));
        vars.push(("ACIDDOG_BENCH_MODEL_TARGET".into(), model.target.clone()));
        vars.push(("ACIDDOG_BENCH_MODEL_RUNNER".into(), model.runner.clone()));
        if let Some(port) = api_port.or(model.port.map(u64::from)) {
            vars.push(("ACIDDOG_BENCH_MODEL_PORT".into(), port.to_string()));
        }
    }
    if let Some(subscription) = &case.subscription {
        vars.push(("ACIDDOG_BENCH_SUBSCRIPTION".into(), subscription.clone()));
    }
    vars
}

/// The script run inside an ephemeral environment: exported bench context +
/// def/case env pairs (and the repo url so the command can clone), then the
/// benchmark command.
fn env_script(
    state: &AppState,
    workspace_id: &str,
    def: &BenchmarkDef,
    case: &BenchCaseDef,
    run_id: &str,
    api_port: Option<u64>,
) -> String {
    let mut exports: Vec<String> = case_env_vars(workspace_id, def, case, run_id, api_port)
        .into_iter()
        .map(|(key, value)| format!("export {key}={}", shell_quote(&value)))
        .collect();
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
                "export ACIDDOG_BENCH_REPO_URL={}",
                shell_quote(&url)
            ));
        }
    }
    for pair in def.env.iter().chain(&case.env) {
        if let Some((key, value)) = pair.split_once('=') {
            exports.push(format!("export {key}={}", shell_quote(value)));
        }
    }
    format!("{}; {}", exports.join("; "), def.command)
}

struct CaseOutcome {
    status: CaseStatus,
    exit_code: Option<i32>,
    deployment: Option<String>,
    env_id: Option<String>,
    error: Option<String>,
}

impl CaseOutcome {
    fn from_exec(end: ExecEnd, timeout_secs: u64) -> Self {
        match end {
            ExecEnd::Exit(code) => CaseOutcome {
                status: match code {
                    Some(0) => CaseStatus::Passed,
                    _ => CaseStatus::Failed,
                },
                exit_code: code,
                deployment: None,
                env_id: None,
                error: None,
            },
            ExecEnd::Timeout => CaseOutcome {
                status: CaseStatus::Timeout,
                exit_code: None,
                deployment: None,
                env_id: None,
                error: Some(format!("timed out after {timeout_secs}s")),
            },
            ExecEnd::Cancelled => CaseOutcome::cancelled(),
            ExecEnd::Error(message) => CaseOutcome::error(message),
        }
    }
    fn error(message: String) -> Self {
        CaseOutcome {
            status: CaseStatus::Error,
            exit_code: None,
            deployment: None,
            env_id: None,
            error: Some(message),
        }
    }
    fn cancelled() -> Self {
        CaseOutcome {
            status: CaseStatus::Cancelled,
            exit_code: None,
            deployment: None,
            env_id: None,
            error: None,
        }
    }
    fn with_deployment(mut self, deploy_id: &str) -> Self {
        self.deployment = Some(deploy_id.to_string());
        self
    }
    fn with_env_opt(mut self, env_id: Option<String>) -> Self {
        if env_id.is_some() {
            self.env_id = env_id;
        }
        self
    }
}

/// Boot reconcile: destroy ephemeral environments owned by `bench-runner`
/// from a previous bridge life, and the model deployments recorded on runs
/// that died with the bridge.
pub fn spawn_boot_reconcile(state: AppState) {
    tokio::spawn(async move {
        // Deployments recorded on orphaned runs (collected during load()).
        let orphans: Vec<String> =
            std::mem::take(&mut *state.benchmarks.0.orphan_deployments.lock().unwrap());
        for deploy_id in orphans {
            tracing::info!(deploy = %deploy_id, "destroying orphaned benchmark deployment");
            if let Err(e) = crate::model_control::call(
                &state.cfg,
                "deploy.destroy",
                json!({"deploy": deploy_id}),
            )
            .await
            {
                tracing::warn!(deploy = %deploy_id, "orphan deploy destroy failed: {e:#}");
            }
        }

        // Ephemeral environments owned by the bench-runner pseudo-agent.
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
            if !live || env["owner_agent"].as_str() != Some(BENCH_RUNNER_AGENT) {
                continue;
            }
            let Some(id) = env["id"].as_str() else {
                continue;
            };
            tracing::info!(env = id, "destroying orphaned bench-runner environment");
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
    benchmark: String,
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
        .benchmarks
        .iter()
        .find(|b| b.name == req.benchmark)
        .cloned()
        .ok_or_else(|| ApiError::not_found(format!("benchmark \"{}\"", req.benchmark)))?;
    let run = BenchRuns::start(&state, &req.workspace_id, &def)?;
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
    let run = state.benchmarks.cancel(&req.workspace_id, &req.run_id)?;
    Ok(Json(json!({ "run": run })))
}

#[derive(Deserialize)]
pub struct RunsQuery {
    workspace: String,
    #[serde(default)]
    benchmark: Option<String>,
}

pub async fn runs_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<RunsQuery>,
) -> Json<Value> {
    Json(json!({ "runs": state.benchmarks.runs(&q.workspace, q.benchmark.as_deref()) }))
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
        .benchmarks
        .read_output(&q.workspace, &q.run, q.cursor)
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("run {}", q.run)))
}

#[derive(Deserialize)]
pub struct BenchDefSaveReq {
    workspace_id: String,
    #[serde(flatten)]
    def: BenchmarkDef,
    #[serde(default)]
    prev_name: Option<String>,
}

const MAX_CASES: usize = 32;

pub async fn def_save_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<BenchDefSaveReq>,
) -> Result<Json<Value>, ApiError> {
    let mut def = req.def;
    if !crate::workspace_store::valid_slug(&def.name) {
        return Err(ApiError::bad_request(
            "benchmark name must be a kebab-case slug (lowercase letters, digits, hyphens)",
        ));
    }
    def.command = def.command.trim_end().to_string();
    if def.command.trim().is_empty() || def.command.len() > 4096 {
        return Err(ApiError::bad_request(
            "benchmark command must be 1-4096 characters",
        ));
    }
    if !(1..=86_400).contains(&def.timeout_secs) {
        return Err(ApiError::bad_request(
            "benchmark timeout_secs must be between 1 and 86400",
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
                "benchmark dir must be a relative path without ..",
            ));
        }
    }
    if def.cases.is_empty() {
        return Err(ApiError::bad_request("a benchmark needs at least one case"));
    }
    if def.cases.len() > MAX_CASES {
        return Err(ApiError::bad_request(format!(
            "a benchmark may have at most {MAX_CASES} cases"
        )));
    }
    for (index, case) in def.cases.iter().enumerate() {
        if !crate::workspace_store::valid_slug(&case.name) {
            return Err(ApiError::bad_request("case names must be kebab-case slugs"));
        }
        if def.cases[..index].iter().any(|c| c.name == case.name) {
            return Err(ApiError::bad_request(format!(
                "duplicate case name \"{}\"",
                case.name
            )));
        }
        if case.model.is_some() && case.subscription.is_some() {
            return Err(ApiError::bad_request(format!(
                "case \"{}\" may have a model or a subscription, not both",
                case.name
            )));
        }
        if let Some(model) = &case.model {
            if model.target.trim().is_empty()
                || model.model.trim().is_empty()
                || model.runner.trim().is_empty()
            {
                return Err(ApiError::bad_request(format!(
                    "case \"{}\": model requires target, model and runner",
                    case.name
                )));
            }
            for pair in &model.options {
                if !crate::workspace_store::valid_env_pair(pair) {
                    return Err(ApiError::bad_request(format!(
                        "case \"{}\": invalid model option {pair:?} (expected KEY=VALUE)",
                        case.name
                    )));
                }
            }
        }
        if case
            .subscription
            .as_deref()
            .is_some_and(|s| s.trim().is_empty())
        {
            return Err(ApiError::bad_request(format!(
                "case \"{}\": subscription must not be empty",
                case.name
            )));
        }
        for pair in &case.env {
            if !crate::workspace_store::valid_env_pair(pair) {
                return Err(ApiError::bad_request(format!(
                    "case \"{}\": invalid env entry {pair:?} (expected KEY=VALUE)",
                    case.name
                )));
            }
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
    let benchmarks = {
        let root = root.clone();
        tokio::task::spawn_blocking(move || {
            crate::workspace_store::upsert_benchmark(&root, def, prev_name.as_deref())?;
            Ok::<_, anyhow::Error>(crate::workspace_store::read(&root)?.benchmarks)
        })
        .await
        .map_err(|e| ApiError::internal(format!("save benchmark: {e}")))?
        .map_err(|e| ApiError::bad_request(format!("save benchmark: {e:#}")))?
    };
    state.sessions.refresh_workspace_benchmarks(&workspace_id);
    Ok(Json(json!({ "benchmarks": benchmarks })))
}

#[derive(Deserialize)]
pub struct BenchDefDeleteReq {
    workspace_id: String,
    name: String,
}

pub async fn def_delete_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<BenchDefDeleteReq>,
) -> Result<Json<Value>, ApiError> {
    if state
        .benchmarks
        .is_benchmark_active(&req.workspace_id, &req.name)
    {
        return Err(ApiError::bad_request(
            "benchmark has an active run — cancel it first",
        ));
    }
    let root = state
        .sessions
        .workspace_root(&req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?;
    let name = req.name;
    let benchmarks = tokio::task::spawn_blocking(move || {
        crate::workspace_store::delete_benchmark(&root, &name)?;
        Ok::<_, anyhow::Error>(crate::workspace_store::read(&root)?.benchmarks)
    })
    .await
    .map_err(|e| ApiError::internal(format!("delete benchmark: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("delete benchmark: {e:#}")))?;
    state
        .sessions
        .refresh_workspace_benchmarks(&req.workspace_id);
    Ok(Json(json!({ "benchmarks": benchmarks })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(name: &str, status: CaseStatus) -> BenchCaseResult {
        BenchCaseResult {
            status,
            ..BenchCaseResult::pending(name)
        }
    }

    fn run(id: &str, bench: &str, status: RunStatus, cases: Vec<BenchCaseResult>) -> BenchRun {
        BenchRun {
            id: id.into(),
            workspace_id: "ws".into(),
            benchmark: bench.into(),
            status,
            started_at: 0,
            finished_at: None,
            duration_ms: None,
            cases,
            output_tail: String::new(),
            error: None,
        }
    }

    #[test]
    fn metric_lines_parse_and_reject_noise() {
        let m = parse_metric_line("ACIDDOG_BENCH_RESULT {\"tps\": 42.5, \"ttfb_ms\": 120}")
            .expect("valid metric line");
        assert_eq!(m["tps"], json!(42.5));
        assert_eq!(m["ttfb_ms"], json!(120));
        // Leading whitespace is fine; PTY logs often indent.
        assert!(parse_metric_line("  ACIDDOG_BENCH_RESULT {\"a\":1}").is_some());
        // Not a metric line / malformed payloads are ignored.
        assert!(parse_metric_line("plain output").is_none());
        assert!(parse_metric_line("ACIDDOG_BENCH_RESULT not-json").is_none());
        assert!(parse_metric_line("ACIDDOG_BENCH_RESULT [1,2]").is_none());
        assert!(parse_metric_line("ACIDDOG_BENCH_RESULT").is_none());
    }

    #[test]
    fn overall_status_derivation_precedence() {
        use CaseStatus::*;
        let derive = |statuses: &[CaseStatus]| {
            derive_status(
                &statuses
                    .iter()
                    .enumerate()
                    .map(|(i, s)| case(&format!("c{i}"), *s))
                    .collect::<Vec<_>>(),
            )
        };
        assert_eq!(derive(&[Passed, Passed]), RunStatus::Passed);
        assert_eq!(derive(&[Passed, Failed]), RunStatus::Failed);
        assert_eq!(derive(&[Failed, Timeout]), RunStatus::Timeout);
        assert_eq!(derive(&[Timeout, Error]), RunStatus::Error);
        assert_eq!(derive(&[Error, Cancelled]), RunStatus::Cancelled);
        assert_eq!(derive(&[Passed, Running]), RunStatus::Running);
        assert_eq!(derive(&[Pending, Passed]), RunStatus::Running);
        assert_eq!(derive(&[]), RunStatus::Failed);
    }

    #[test]
    fn run_records_round_trip_through_json() {
        let mut passed = case("qwen", CaseStatus::Passed);
        passed.metrics.insert("tps".into(), json!(31.2));
        passed.deployment = Some("m1234".into());
        passed.exit_code = Some(0);
        let record = run("br-1", "models", RunStatus::Passed, vec![passed]);
        let text = json!({ "runs": [record] }).to_string();
        let parsed: Vec<BenchRun> = serde_json::from_str::<Value>(&text).unwrap()["runs"]
            .as_array()
            .cloned()
            .unwrap()
            .into_iter()
            .filter_map(|v| serde_json::from_value(v).ok())
            .collect();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].cases[0].metrics["tps"], json!(31.2));
        assert_eq!(parsed[0].cases[0].deployment.as_deref(), Some("m1234"));
        assert_eq!(parsed[0].status, RunStatus::Passed);
    }

    #[test]
    fn orphaned_running_runs_become_errors_and_yield_their_deployments() {
        let mut running_case = case("a", CaseStatus::Running);
        running_case.deployment = Some("m-live".into());
        let mut done_case = case("b", CaseStatus::Passed);
        done_case.deployment = Some("m-done".into());
        let mut runs = vec![
            run(
                "br-1",
                "models",
                RunStatus::Running,
                vec![done_case, running_case, case("c", CaseStatus::Pending)],
            ),
            run("br-2", "models", RunStatus::Passed, vec![]),
        ];
        let (orphans, dirty) = mark_orphans(&mut runs);
        assert!(dirty);
        // Only the deployment of the case that was mid-flight is orphaned.
        assert_eq!(orphans, vec!["m-live".to_string()]);
        assert_eq!(runs[0].status, RunStatus::Error);
        assert_eq!(runs[0].cases[0].status, CaseStatus::Passed);
        assert_eq!(runs[0].cases[1].status, CaseStatus::Error);
        assert_eq!(runs[0].cases[2].status, CaseStatus::Error);
        assert_eq!(runs[1].status, RunStatus::Passed);
        let (none, dirty) = mark_orphans(&mut runs);
        assert!(none.is_empty());
        assert!(!dirty);
    }

    #[test]
    fn history_caps_keep_newest_and_active_runs() {
        // 25 runs of one definition + 1 of another, newest first.
        let mut history: Vec<BenchRun> = (0..25)
            .map(|i| run(&format!("br-{i}"), "hot", RunStatus::Passed, vec![]))
            .collect();
        history.push(run("br-other", "cold", RunStatus::Failed, vec![]));
        // The oldest "hot" run is active (still running) and must survive.
        let active: std::collections::HashSet<String> = ["br-24".to_string()].into();
        enforce_caps(&mut history, &active);
        let hot = history.iter().filter(|r| r.benchmark == "hot").count();
        assert_eq!(hot, MAX_RUNS_PER_BENCHMARK + 1); // 20 newest + the active one
        assert!(history.iter().any(|r| r.id == "br-24"));
        assert!(history.iter().any(|r| r.id == "br-other"));

        // The workspace-wide cap holds too.
        let mut many: Vec<BenchRun> = (0..30)
            .flat_map(|i| {
                (0..5).map(move |j| {
                    run(
                        &format!("br-{i}-{j}"),
                        &format!("b{i}"),
                        RunStatus::Passed,
                        vec![],
                    )
                })
            })
            .collect();
        enforce_caps(&mut many, &Default::default());
        assert_eq!(many.len(), MAX_RUNS_PER_WORKSPACE);
    }

    #[test]
    fn case_env_vars_carry_model_and_subscription_context() {
        use crate::workspace_store::{BenchModelRef, TestEnvRef};
        let def = BenchmarkDef {
            name: "models".into(),
            command: "bench".into(),
            repo: None,
            dir: None,
            timeout_secs: 600,
            env: vec![],
            environment: Some(TestEnvRef {
                template: "t".into(),
                ttl_minutes: None,
            }),
            cases: vec![],
        };
        let model_case = BenchCaseDef {
            name: "local".into(),
            model: Some(BenchModelRef {
                target: "dgx".into(),
                model: "qwen".into(),
                runner: "vllm".into(),
                port: Some(8080),
                options: vec![],
            }),
            subscription: None,
            env: vec![],
        };
        let vars = case_env_vars("ws1", &def, &model_case, "br-1", Some(9000));
        let get = |key: &str| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        assert_eq!(get("ACIDDOG_BENCH"), Some("models"));
        assert_eq!(get("ACIDDOG_BENCH_CASE"), Some("local"));
        assert_eq!(get("ACIDDOG_BENCH_MODEL"), Some("qwen"));
        assert_eq!(get("ACIDDOG_BENCH_MODEL_TARGET"), Some("dgx"));
        assert_eq!(get("ACIDDOG_BENCH_MODEL_RUNNER"), Some("vllm"));
        // The deployment's actual api_port wins over the requested port.
        assert_eq!(get("ACIDDOG_BENCH_MODEL_PORT"), Some("9000"));
        assert_eq!(get("ACIDDOG_BENCH_SUBSCRIPTION"), None);

        let sub_case = BenchCaseDef {
            name: "cloud".into(),
            model: None,
            subscription: Some("claude/work".into()),
            env: vec![],
        };
        let vars = case_env_vars("ws1", &def, &sub_case, "br-1", None);
        let get = |key: &str| vars.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str());
        assert_eq!(get("ACIDDOG_BENCH_SUBSCRIPTION"), Some("claude/work"));
        assert_eq!(get("ACIDDOG_BENCH_MODEL"), None);
    }
}
