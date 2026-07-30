//! Self-update: aciddog updating the aciddog it is running as.
//!
//! Two mechanisms, one run model and one audit trail.
//!
//! **Phase 1 — binary hot-swap** ([`binaries`]). Build the aciddog binaries
//! from a clean source checkout, install them into a volume-backed shadow bin
//! dir that shadows `/usr/local/bin` on `PATH`, and restart the bridge + task
//! daemon in place. No host changes, no container restart; running
//! `aciddog-run` sessions keep their already-loaded daemons until they end.
//! Covers the common case — aciddog's own code changed — and nothing else:
//! OS/toolchain changes need a new image, which is Phase 2.
//!
//! **Phase 2 — full container swap** ([`updater`]). A candidate image is
//! preflighted in the inner docker daemon, staged with the host-side
//! `aciddog-updater` sidecar, and swapped in by recreating the container on
//! the same volumes. The new bridge self-verifies on boot and confirms; if it
//! never does, the updater restores the previous pin unattended.
//!
//! Three invariants hold the whole thing together:
//!
//! * **The bridge cannot restart itself inside a request.** `supervisorctl
//!   restart bridge` kills the process serving the call, so every restart is
//!   handed to a detached helper (`docker/selfupdate-helper.sh`, shipped by
//!   the image and never hot-swapped) with a run record on disk. The next
//!   bridge picks that record up and reports the outcome.
//! * **Every path back is owned by something that is not being replaced.**
//!   The Phase 1 helper flips the symlink back on a health-deadline miss; the
//!   Phase 2 updater restores the previous image pin on a confirm-deadline
//!   miss. `autorestart=true` turns a bad binary into a crash-loop with no UI
//!   left to fix it from, so this is not optional in either phase.
//! * **Every action is attributed.** A run records who asked (a logged-in
//!   user or a Global-scoped agent capability), what went in (source commit
//!   and/or image digests) and how it ended, and mails the summary to the
//!   user inbox — so the paper trail exists regardless of who initiated it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::Json;
use forge_server::EventBus;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::auth::{AuthUser, Caller};
use crate::config::{Config, UpdateConfig};
use crate::error::ApiError;
use crate::routes::AppState;
use crate::testrunner::{ceil_char_boundary, new_run_id, tail_chars, unix_now};

pub(crate) mod binaries;
pub(crate) mod updater;

/// Live output ring kept for the active run.
const MAX_LIVE_BUFFER: usize = 512 * 1024;
const TRIMMED_LIVE_BUFFER: usize = 448 * 1024;
/// Bounded output stored on the persisted run record.
const MAX_TAIL_CHARS: usize = 64_000;
/// How many finished runs are kept.
const MAX_HISTORY: usize = 50;

/* ------------------------------- run model ------------------------------- */

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateKind {
    /// Phase 1: rebuild and hot-swap the binary set.
    Binaries,
    /// Phase 2: swap the whole container onto a new image.
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateStatus {
    Running,
    Succeeded,
    Failed,
    /// The update was applied and then automatically reverted — the previous
    /// binaries/image are running again.
    RolledBack,
}

impl UpdateStatus {
    fn is_terminal(self) -> bool {
        !matches!(self, UpdateStatus::Running)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorKind {
    User,
    Agent,
}

/// Who asked for an update. Recorded on the run and repeated in the audit
/// mail: the ticket requires the paper trail regardless of whether a human or
/// a Global-scoped agent drove it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub kind: ActorKind,
    /// A user (there is one login identity) or an agent definition name.
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
}

impl Actor {
    pub fn from_caller(caller: &Caller) -> Actor {
        match caller {
            Caller::User => Actor {
                kind: ActorKind::User,
                id: "user".into(),
                workspace: None,
                instance: None,
            },
            Caller::Agent(session) => Actor {
                kind: ActorKind::Agent,
                id: session.agent.clone(),
                workspace: Some(session.workspace.clone()),
                instance: Some(session.instance.clone()),
            },
        }
    }

    /// One-line attribution for the audit trail.
    pub fn label(&self) -> String {
        match self.kind {
            ActorKind::User => "user".into(),
            ActorKind::Agent => match (&self.workspace, &self.instance) {
                (Some(ws), Some(instance)) => format!("agent {} ({ws}, {instance})", self.id),
                _ => format!("agent {}", self.id),
            },
        }
    }

    /// An actor with no request behind it.
    #[cfg(test)]
    fn system() -> Actor {
        Actor {
            kind: ActorKind::User,
            id: "system".into(),
            workspace: None,
            instance: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateRun {
    pub id: String,
    pub kind: UpdateKind,
    /// A deliberate revert rather than a forward update.
    #[serde(default)]
    pub rollback: bool,
    pub status: UpdateStatus,
    /// Human-readable current step (`build`, `install`, `restart`, …).
    pub phase: String,
    pub actor: Actor,
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// Phase 1: the source commit built, and its subject line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_subject: Option<String>,
    /// Phase 2: the image references swapped between.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub output_tail: String,
}

impl UpdateRun {
    fn new(kind: UpdateKind, rollback: bool, actor: Actor) -> UpdateRun {
        UpdateRun {
            id: new_run_id("up"),
            kind,
            rollback,
            status: UpdateStatus::Running,
            phase: "starting".into(),
            actor,
            started_at: unix_now(),
            finished_at: None,
            duration_ms: None,
            commit: None,
            commit_subject: None,
            from_ref: None,
            to_ref: None,
            error: None,
            output_tail: String::new(),
        }
    }

    fn summary(&self) -> String {
        let what = match (self.kind, self.rollback) {
            (UpdateKind::Binaries, false) => "binary hot-swap",
            (UpdateKind::Binaries, true) => "binary rollback",
            (UpdateKind::Image, false) => "container swap",
            (UpdateKind::Image, true) => "container rollback",
        };
        let status = match self.status {
            UpdateStatus::Running => "still running",
            UpdateStatus::Succeeded => "succeeded",
            UpdateStatus::Failed => "FAILED",
            UpdateStatus::RolledBack => "ROLLED BACK",
        };
        let mut lines = vec![
            format!("aciddog self-update {status}: {what} ({})", self.id),
            format!("requested by: {}", self.actor.label()),
        ];
        if let Some(commit) = &self.commit {
            let subject = self.commit_subject.clone().unwrap_or_default();
            lines.push(
                format!("source commit: {commit} {subject}")
                    .trim_end()
                    .into(),
            );
        }
        if self.from_ref.is_some() || self.to_ref.is_some() {
            lines.push(format!(
                "image: {} -> {}",
                self.from_ref.as_deref().unwrap_or("(unknown)"),
                self.to_ref.as_deref().unwrap_or("(unknown)")
            ));
        }
        if let Some(error) = &self.error {
            lines.push(format!("error: {error}"));
        }
        lines.join("\n")
    }
}

/* --------------------------- the handoff record -------------------------- */

/// What the bridge leaves on disk before it hands itself to the restart
/// helper. Without it the run record would be indistinguishable, after the
/// restart, from a run the bridge died in the middle of.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Handoff {
    run: String,
    /// Unix seconds by which the helper must have reported an outcome.
    deadline: u64,
}

/// What the helper writes back. `outcome` is `ok` | `rolled_back` | `error`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct HelperResult {
    #[serde(default)]
    run: String,
    outcome: String,
    #[serde(default)]
    detail: String,
}

impl HelperResult {
    fn into_outcome(self) -> (UpdateStatus, Option<String>) {
        match self.outcome.as_str() {
            "ok" => (UpdateStatus::Succeeded, None),
            "rolled_back" => (
                UpdateStatus::RolledBack,
                Some(if self.detail.is_empty() {
                    "the new binaries were rolled back".into()
                } else {
                    self.detail
                }),
            ),
            _ => (
                UpdateStatus::Failed,
                Some(if self.detail.is_empty() {
                    "the restart helper reported a failure".into()
                } else {
                    self.detail
                }),
            ),
        }
    }
}

/* ---------------------------------- store -------------------------------- */

struct ActiveRun {
    buffer: String,
    /// Byte cursor of the buffer's first byte (bytes trimmed off the front).
    base: u64,
    started: Instant,
}

struct Inner {
    cfg: Arc<Config>,
    bus: EventBus,
    /// Std mutex, never held across an await (the sessions-store rule).
    state: Mutex<Store>,
    /// One update at a time, installation-wide.
    running: AtomicBool,
    /// Ticket pickup is paused while a container swap drains.
    draining: AtomicBool,
}

#[derive(Default)]
struct Store {
    /// Newest first, active run included.
    history: Vec<UpdateRun>,
    active: HashMap<String, ActiveRun>,
}

#[derive(Clone)]
pub struct UpdateRuns(Arc<Inner>);

impl UpdateRuns {
    pub fn new(cfg: Arc<Config>, bus: EventBus) -> UpdateRuns {
        let runs = UpdateRuns(Arc::new(Inner {
            cfg,
            bus,
            state: Mutex::new(Store::default()),
            running: AtomicBool::new(false),
            draining: AtomicBool::new(false),
        }));
        runs.load();
        runs
    }

    fn update_cfg(&self) -> &UpdateConfig {
        &self.0.cfg.update
    }

    fn runs_file(&self) -> PathBuf {
        self.update_cfg().dir.join("runs.json")
    }

    fn handoff_file(&self) -> PathBuf {
        self.update_cfg().dir.join("pending.json")
    }

    fn result_file(&self, run_id: &str) -> PathBuf {
        self.update_cfg().dir.join(format!("result-{run_id}.json"))
    }

    /// Load the persisted history. A `Running` record is normal here — the
    /// bridge restarting mid-run is the *designed* path — but only for the run
    /// named by the handoff file. Anything else that claims to be running died
    /// with the process that owned it.
    fn load(&self) {
        let path = self.runs_file();
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return,
            Err(e) => {
                tracing::warn!(path = %path.display(), "read update history: {e}");
                return;
            }
        };
        let mut runs: Vec<UpdateRun> = match serde_json::from_str::<Value>(&text) {
            Ok(v) => v["runs"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .into_iter()
                .filter_map(|v| serde_json::from_value(v).ok())
                .collect(),
            Err(e) => {
                tracing::warn!(path = %path.display(), "parse update history: {e}");
                return;
            }
        };
        let handed_off = self.read_handoff().map(|h| h.run);
        let mut dirty = false;
        for run in &mut runs {
            if run.status == UpdateStatus::Running && Some(&run.id) != handed_off.as_ref() {
                run.status = UpdateStatus::Failed;
                run.error = Some("the bridge restarted while this update was running".into());
                run.finished_at = Some(unix_now());
                dirty = true;
            }
        }
        {
            let mut state = self.0.state.lock().unwrap();
            state.history = runs;
        }
        if handed_off.is_some() {
            self.0.running.store(true, Ordering::SeqCst);
        }
        if dirty {
            self.persist();
        }
    }

    /// Atomic JSON write (tmp + rename), the bridge's persistence idiom.
    fn persist(&self) {
        let dir = &self.update_cfg().dir;
        if let Err(e) = std::fs::create_dir_all(dir) {
            tracing::warn!(dir = %dir.display(), "create update dir: {e}");
            return;
        }
        let history = {
            let state = self.0.state.lock().unwrap();
            state.history.clone()
        };
        let path = self.runs_file();
        let tmp = dir.join(".runs.json.tmp");
        let body = json!({ "runs": history }).to_string();
        if let Err(e) = std::fs::write(&tmp, body).and_then(|()| std::fs::rename(&tmp, &path)) {
            tracing::warn!(path = %path.display(), "persist update runs: {e}");
        }
    }

    fn publish(&self, run: &UpdateRun) {
        self.0.bus.publish(
            "update_changed",
            json!({
                "run_id": run.id,
                "kind": run.kind,
                "status": run.status,
                "phase": run.phase,
            }),
        );
    }

    pub fn history(&self) -> Vec<UpdateRun> {
        self.0.state.lock().unwrap().history.clone()
    }

    pub fn active(&self) -> Option<UpdateRun> {
        let state = self.0.state.lock().unwrap();
        state
            .history
            .iter()
            .find(|r| r.status == UpdateStatus::Running)
            .cloned()
    }

    pub fn get(&self, run_id: &str) -> Option<UpdateRun> {
        let state = self.0.state.lock().unwrap();
        state.history.iter().find(|r| r.id == run_id).cloned()
    }

    /// Ticket pickup is paused during a container swap's drain window.
    pub fn is_draining(&self) -> bool {
        self.0.draining.load(Ordering::SeqCst)
    }

    /// Crate-visible so the tests of the machinery that *observes* the drain
    /// window (the orphan-worktree sweeper) can open it; production only ever
    /// flips it from the container-swap path in `updater.rs`.
    pub(crate) fn set_draining(&self, draining: bool) {
        self.0.draining.store(draining, Ordering::SeqCst);
        self.0
            .bus
            .publish("update_drain", json!({ "draining": draining }));
    }

    /// Claim the single update slot and open a run record. One update at a
    /// time, installation-wide: two concurrent binary installs would race on
    /// the `current` symlink, and two swaps on the deploy `.env`.
    fn begin(&self, kind: UpdateKind, rollback: bool, actor: Actor) -> Result<UpdateRun, ApiError> {
        if self.0.running.swap(true, Ordering::SeqCst) {
            return Err(ApiError::conflict(
                "an update is already running — wait for it to finish or roll it back",
            ));
        }
        let run = UpdateRun::new(kind, rollback, actor);
        {
            let mut state = self.0.state.lock().unwrap();
            state.history.insert(0, run.clone());
            state.active.insert(
                run.id.clone(),
                ActiveRun {
                    buffer: String::new(),
                    base: 0,
                    started: Instant::now(),
                },
            );
        }
        self.persist();
        self.publish(&run);
        Ok(run)
    }

    fn set_phase(&self, run_id: &str, phase: &str) {
        let run = {
            let mut state = self.0.state.lock().unwrap();
            let Some(run) = state.history.iter_mut().find(|r| r.id == run_id) else {
                return;
            };
            run.phase = phase.to_string();
            run.clone()
        };
        self.persist();
        self.publish(&run);
    }

    /// Record what a run is acting on, as soon as it is known, so a run that
    /// dies mid-restart still names its inputs in the audit trail.
    fn set_details(&self, run_id: &str, mutate: impl FnOnce(&mut UpdateRun)) {
        {
            let mut state = self.0.state.lock().unwrap();
            let Some(run) = state.history.iter_mut().find(|r| r.id == run_id) else {
                return;
            };
            mutate(run);
        }
        self.persist();
    }

    fn append_output(&self, run_id: &str, data: &str) {
        if data.is_empty() {
            return;
        }
        let cursor = {
            let mut state = self.0.state.lock().unwrap();
            let Some(active) = state.active.get_mut(run_id) else {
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
            "update_output",
            json!({ "run_id": run_id, "cursor": cursor, "data": data }),
        );
    }

    fn finalize(&self, run_id: &str, status: UpdateStatus, error: Option<String>) {
        let run = {
            let mut state = self.0.state.lock().unwrap();
            let active = state.active.remove(run_id);
            let Some(run) = state.history.iter_mut().find(|r| r.id == run_id) else {
                return;
            };
            if run.status.is_terminal() {
                return;
            }
            run.status = status;
            run.phase = "done".into();
            run.error = error;
            run.finished_at = Some(unix_now());
            if let Some(active) = active {
                run.duration_ms = Some(active.started.elapsed().as_millis() as u64);
                run.output_tail = tail_chars(&active.buffer, MAX_TAIL_CHARS);
            }
            let run = run.clone();
            // Newest-first, so truncation drops the oldest.
            state.history.truncate(MAX_HISTORY);
            run
        };
        self.0.running.store(false, Ordering::SeqCst);
        self.set_draining(false);
        let _ = std::fs::remove_file(self.handoff_file());
        let _ = std::fs::remove_file(self.result_file(run_id));
        self.persist();
        self.publish(&run);
        tracing::info!(
            run = %run.id,
            status = ?run.status,
            actor = %run.actor.label(),
            "self-update finished"
        );
        audit(self.0.cfg.clone(), run);
    }

    /// Live-buffer replay for reconnecting clients (byte cursor). A finished
    /// run serves its persisted tail with `done: true`.
    fn read_output(&self, run_id: &str, cursor: u64) -> Option<Value> {
        let state = self.0.state.lock().unwrap();
        let run = state.history.iter().find(|r| r.id == run_id)?;
        if let Some(active) = state.active.get(run_id) {
            let end = active.base + active.buffer.len() as u64;
            let from = cursor.max(active.base).min(end);
            let offset = ceil_char_boundary(&active.buffer, (from - active.base) as usize);
            return Some(json!({
                "data": &active.buffer[offset..],
                "cursor": end,
                "done": false,
                "status": run.status,
                "phase": run.phase,
            }));
        }
        Some(json!({
            "data": run.output_tail,
            "cursor": run.output_tail.len() as u64,
            "done": true,
            "status": run.status,
            "phase": run.phase,
        }))
    }

    /* ------------------------- the restart handoff ------------------------ */

    fn read_handoff(&self) -> Option<Handoff> {
        let text = std::fs::read_to_string(self.handoff_file()).ok()?;
        serde_json::from_str(&text).ok()
    }

    fn write_handoff(&self, run_id: &str, deadline_secs: u64) -> Result<Handoff, String> {
        let dir = &self.update_cfg().dir;
        std::fs::create_dir_all(dir).map_err(|e| format!("create {}: {e}", dir.display()))?;
        let handoff = Handoff {
            run: run_id.to_string(),
            deadline: unix_now() + deadline_secs,
        };
        let body = serde_json::to_string(&handoff).map_err(|e| e.to_string())?;
        let tmp = dir.join(".pending.json.tmp");
        std::fs::write(&tmp, body)
            .and_then(|()| std::fs::rename(&tmp, self.handoff_file()))
            .map_err(|e| format!("write handoff record: {e}"))?;
        Ok(handoff)
    }

    fn read_result(&self, run_id: &str) -> Option<HelperResult> {
        let text = std::fs::read_to_string(self.result_file(run_id)).ok()?;
        serde_json::from_str(&text).ok()
    }

    /// Poll for the helper's verdict until the deadline. Runs in *both* the
    /// bridge that started the update (which usually dies partway through this
    /// and never finishes it) and the one that boots afterwards — whichever
    /// survives to see the result file finalizes the run. A rollback leaves
    /// the *old* bridge alive, so the first case is real, not theoretical.
    fn watch_handoff(&self, run_id: String, deadline: u64) {
        let runs = self.clone();
        tokio::spawn(async move {
            loop {
                if let Some(result) = runs.read_result(&run_id) {
                    let (status, error) = result.into_outcome();
                    runs.finalize(&run_id, status, error);
                    return;
                }
                if unix_now() > deadline {
                    // Both reporters own a shorter deadline of their own and
                    // always write a result, so reaching this means the
                    // reporter itself died — a killed helper, or a container
                    // swap whose replacement never came up at all.
                    runs.finalize(
                        &run_id,
                        UpdateStatus::Failed,
                        Some(
                            "nothing ever reported this update's outcome — check the \
                             update dir's helper log, `supervisorctl status`, and the \
                             updater sidecar's own log"
                                .into(),
                        ),
                    );
                    return;
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
        });
    }
}

/// Write the outcome file the restart helper would have written. Used by the
/// Phase 2 self-verify, which reaches the same conclusion from inside the new
/// container instead of from a helper process — so both phases finish a run
/// through exactly one code path ([`UpdateRuns::watch_handoff`]).
pub(crate) fn write_result(cfg: &UpdateConfig, run_id: &str, outcome: &str, detail: &str) {
    let result = HelperResult {
        run: run_id.to_string(),
        outcome: outcome.to_string(),
        detail: detail.to_string(),
    };
    let path = cfg.dir.join(format!("result-{run_id}.json"));
    let tmp = cfg.dir.join(format!(".result-{run_id}.json.tmp"));
    let body = match serde_json::to_string(&result) {
        Ok(body) => body,
        Err(e) => {
            tracing::warn!("serialize update result: {e}");
            return;
        }
    };
    if let Err(e) = std::fs::create_dir_all(&cfg.dir)
        .and_then(|()| std::fs::write(&tmp, body))
        .and_then(|()| std::fs::rename(&tmp, &path))
    {
        tracing::warn!(path = %path.display(), "write update result: {e}");
    }
}

/* ---------------------------------- audit -------------------------------- */

/// Mail the run summary to the user inbox, detached. Best-effort by design:
/// the task daemon is restarted by Phase 1 and replaced outright by Phase 2,
/// so a delivery failure here must never mask the update's own outcome — the
/// run record and the tracing line are the durable trail.
fn audit(cfg: Arc<Config>, run: UpdateRun) {
    tokio::spawn(async move {
        let body = run.summary();
        if let Err(e) = crate::webhook::send_system_mail(&cfg.taskd_sock, "", "user", &body).await {
            tracing::warn!(run = %run.id, "self-update audit mail not delivered: {}", e.message());
        }
    });
}

/* ------------------------------ boot recovery ---------------------------- */

/// Pick up where the previous bridge left off: finish a handed-off Phase 1
/// run, and confirm (or let the updater revert) a Phase 2 container swap.
/// Called once from `main`.
pub fn resume_on_boot(state: &AppState) {
    let runs = state.updates.clone();
    if let Some(handoff) = runs.read_handoff() {
        match runs.get(&handoff.run) {
            Some(run) if run.status == UpdateStatus::Running => {
                tracing::info!(run = %handoff.run, "resuming a handed-off self-update");
                // The helper's own deadline may already have passed while this
                // bridge was starting; give it a short grace either way.
                runs.watch_handoff(handoff.run, handoff.deadline.max(unix_now() + 30));
            }
            _ => {
                let _ = std::fs::remove_file(runs.handoff_file());
                runs.0.running.store(false, Ordering::SeqCst);
            }
        }
    }
    updater::confirm_on_boot(state.clone());
}

/* ---------------------------- drained dispatches ------------------------- */

fn deferred_file(cfg: &UpdateConfig) -> PathBuf {
    cfg.dir.join("deferred.json")
}

/// Park a ticket dispatch that arrived during a drain. Without this, a card
/// that moved into an agent column inside the swap window would be dropped on
/// the floor: the daemon emits the event once, and the process that would have
/// acted on it is about to be replaced.
pub fn defer_dispatch(state: &AppState, request: &crate::taskman::DispatchRequest) {
    let cfg = &state.cfg.update;
    let mut parked = read_deferred(cfg);
    parked.push(request.clone());
    let body = match serde_json::to_string(&json!({ "deferred": parked })) {
        Ok(body) => body,
        Err(e) => {
            tracing::warn!("serialize deferred dispatch: {e}");
            return;
        }
    };
    let tmp = cfg.dir.join(".deferred.json.tmp");
    if let Err(e) = std::fs::create_dir_all(&cfg.dir)
        .and_then(|()| std::fs::write(&tmp, body))
        .and_then(|()| std::fs::rename(&tmp, deferred_file(cfg)))
    {
        tracing::warn!("park deferred dispatch: {e}");
    }
}

fn read_deferred(cfg: &UpdateConfig) -> Vec<crate::taskman::DispatchRequest> {
    std::fs::read_to_string(deferred_file(cfg))
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|v| v["deferred"].as_array().cloned())
        .unwrap_or_default()
        .into_iter()
        .filter_map(|v| serde_json::from_value(v).ok())
        .collect()
}

/// Replay what the drain parked, once, at boot.
pub fn replay_deferred(
    state: &AppState,
    dispatch: &tokio::sync::mpsc::UnboundedSender<crate::taskman::DispatchRequest>,
) {
    let cfg = &state.cfg.update;
    let parked = read_deferred(cfg);
    if parked.is_empty() {
        return;
    }
    let _ = std::fs::remove_file(deferred_file(cfg));
    tracing::info!(
        count = parked.len(),
        "replaying dispatches parked by a drain"
    );
    for request in parked {
        let _ = dispatch.send(request);
    }
}

/* -------------------------------- handlers ------------------------------- */

#[derive(Deserialize)]
pub struct RunReq {
    /// `binaries` (Phase 1) or `image` (Phase 2).
    kind: UpdateKind,
    /// Phase 2 only: the candidate image reference to stage and swap to.
    /// Defaults to whatever is already staged.
    #[serde(default)]
    image_ref: Option<String>,
}

/// Start an update. Responds 202 with the run id: a Phase 1 run kills this
/// process partway through, and a Phase 2 run replaces the container, so the
/// caller polls the run instead of waiting on the request.
pub async fn run_handler(
    AuthUser(caller): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RunReq>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    let actor = Actor::from_caller(&caller);
    let run = match req.kind {
        UpdateKind::Binaries => binaries::start(&state, actor)?,
        UpdateKind::Image => updater::start_swap(&state, actor, req.image_ref).await?,
    };
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(json!({ "run": run })),
    ))
}

#[derive(Deserialize)]
pub struct RollbackReq {
    kind: UpdateKind,
}

pub async fn rollback_handler(
    AuthUser(caller): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<RollbackReq>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    let actor = Actor::from_caller(&caller);
    let run = match req.kind {
        UpdateKind::Binaries => binaries::start_rollback(&state, actor)?,
        UpdateKind::Image => updater::start_rollback(&state, actor).await?,
    };
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(json!({ "run": run })),
    ))
}

#[derive(Deserialize)]
pub struct StageReq {
    /// Candidate image reference. Must match the updater's repository
    /// allowlist; the bridge preflights it before the updater will take it.
    image_ref: String,
}

/// Also 202 with a run id: a preflight pulls a multi-gigabyte image and boots
/// it, which is minutes no HTTP client — or fronting tunnel — should be asked
/// to hold a connection open for.
pub async fn stage_handler(
    AuthUser(caller): AuthUser,
    State(state): State<AppState>,
    Json(req): Json<StageReq>,
) -> Result<(axum::http::StatusCode, Json<Value>), ApiError> {
    let actor = Actor::from_caller(&caller);
    let run = updater::start_stage(&state, actor, &req.image_ref).await?;
    Ok((
        axum::http::StatusCode::ACCEPTED,
        Json(json!({ "run": run })),
    ))
}

/// Confirm the running image by hand. The new bridge does this itself on boot
/// (see [`updater::confirm_on_boot`]); the route exists so a human can settle
/// a swap the self-verify could not.
pub async fn confirm_handler(
    AuthUser(caller): AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let actor = Actor::from_caller(&caller);
    updater::confirm(&state, actor).await.map(Json)
}

pub async fn status_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Value>, ApiError> {
    let installed = binaries::installed_set(&state.cfg.update);
    Ok(Json(json!({
        "binaries": installed,
        "source": binaries::source_status(&state.cfg.update).await,
        "updater": updater::status(&state).await,
        "draining": state.updates.is_draining(),
        "active": state.updates.active(),
        "runs": state.updates.history(),
    })))
}

pub async fn runs_handler(_auth: AuthUser, State(state): State<AppState>) -> Json<Value> {
    Json(json!({ "runs": state.updates.history() }))
}

#[derive(Deserialize)]
pub struct OutputQuery {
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
        .updates
        .read_output(&q.run, q.cursor)
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("update run {}", q.run)))
}

/* -------------------------------- helpers -------------------------------- */

/// `cmd` under `/bin/sh -c` in `cwd`. Every build/install step goes through
/// this so its output streams to the UI under one cursor. `git` must never
/// stop for input here — an update run has no terminal to prompt on.
pub(crate) fn shell(cwd: &Path, cmd: &str) -> crate::gitcred::Sealed<tokio::process::Command> {
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(cmd)
        .current_dir(cwd)
        .env("GIT_TERMINAL_PROMPT", "0");
    // Last, over the effective env, like every other spawner. These steps run
    // `just forge-sync` and `just forge-check`, which fetch, and a
    // `GIT_CONFIG_COUNT` that outruns its pairs makes git refuse *every*
    // invocation before doing any work (t-51e53d5a3f64). Nothing here injects
    // pairs of its own, so the hazard is purely what the bridge inherited —
    // which is the half that ticket was actually about, and the half a build
    // that "just stopped authenticating" gives no other trace of.
    //
    // Sealing is what makes "last" structural rather than positional (#40):
    // this function hands back a command with no `env` left, so a build step
    // that wanted one more variable would have to ask for it above this line.
    crate::gitcred::seal(command, &format!("selfupdate shell ({cmd})"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_runs() -> (UpdateRuns, tempfile::TempDir) {
        let temp = tempfile::tempdir().unwrap();
        let cfg = Arc::new(Config::for_tests(temp.path(), None));
        let runs = UpdateRuns::new(cfg, EventBus::new());
        (runs, temp)
    }

    /// Every build/install step of an update run is spawned through `shell`,
    /// and `just forge-sync`/`just forge-check` fetch — so a
    /// `GIT_CONFIG_COUNT` that outruns its pairs makes git refuse every
    /// invocation before it does any work (t-51e53d5a3f64).
    ///
    /// `shell` injects no pairs of its own, so the only source is what the
    /// bridge *inherited* — which makes this the one guard site whose hazard
    /// cannot be staged on the command. Asserting in-process would pass
    /// vacuously on any clean machine (it did), and poisoning this process's
    /// env would redden every other test that reads it, so the check re-runs
    /// this one test as a child under a deliberately truncated set.
    #[test]
    fn shell_repairs_a_truncated_git_config_set() {
        use aciddog_common::gitconfig;

        const MARKER: &str = "ACIDDOG_TEST_POISONED_GIT_CONFIG";
        const DECLARED: &str = "9";

        if std::env::var(MARKER).is_err() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "selfupdate::tests::shell_repairs_a_truncated_git_config_set",
                    "--exact",
                    "--nocapture",
                ])
                .env(MARKER, "1")
                // Declares nine pairs and supplies none: the shape git refuses.
                .env(gitconfig::COUNT, DECLARED)
                .status()
                .unwrap();
            assert!(
                status.success(),
                "an inherited truncated set reached the build step unrepaired"
            );
            return;
        }

        let command = shell(Path::new("/tmp"), "just forge-sync");
        let effective = crate::gitcred::effective_git_config(&command);
        assert_ne!(
            effective.get(gitconfig::COUNT).map(String::as_str),
            Some(DECLARED),
            "the inherited count survived: {effective:?}"
        );
        assert_eq!(
            gitconfig::inspect(&effective),
            None,
            "the build step's set still needs repairing: {effective:?}"
        );
    }

    #[tokio::test]
    async fn one_update_at_a_time() {
        let (runs, _temp) = temp_runs();
        let first = runs
            .begin(UpdateKind::Binaries, false, Actor::system())
            .unwrap();
        assert!(runs
            .begin(UpdateKind::Binaries, false, Actor::system())
            .is_err());
        runs.finalize(&first.id, UpdateStatus::Succeeded, None);
        // The slot is released again once the run reaches a terminal state.
        assert!(runs
            .begin(UpdateKind::Image, false, Actor::system())
            .is_ok());
    }

    #[tokio::test]
    async fn finalize_is_idempotent_and_keeps_the_first_outcome() {
        let (runs, _temp) = temp_runs();
        let run = runs
            .begin(UpdateKind::Binaries, false, Actor::system())
            .unwrap();
        runs.finalize(&run.id, UpdateStatus::RolledBack, Some("bad build".into()));
        runs.finalize(&run.id, UpdateStatus::Succeeded, None);
        let stored = runs.get(&run.id).unwrap();
        assert_eq!(stored.status, UpdateStatus::RolledBack);
        assert_eq!(stored.error.as_deref(), Some("bad build"));
    }

    /// A `Running` record is only trusted when the handoff file vouches for
    /// it; anything else died with the process that owned it.
    #[test]
    fn load_fails_orphaned_running_records_but_keeps_the_handed_off_one() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = Arc::new(Config::for_tests(temp.path(), None));
        let runs = UpdateRuns::new(cfg.clone(), EventBus::new());
        let handed = runs
            .begin(UpdateKind::Binaries, false, Actor::system())
            .unwrap();
        runs.0.running.store(false, Ordering::SeqCst);
        let orphan = runs
            .begin(UpdateKind::Binaries, false, Actor::system())
            .unwrap();
        runs.write_handoff(&handed.id, 60).unwrap();

        let reloaded = UpdateRuns::new(cfg, EventBus::new());
        assert_eq!(
            reloaded.get(&handed.id).unwrap().status,
            UpdateStatus::Running
        );
        assert_eq!(
            reloaded.get(&orphan.id).unwrap().status,
            UpdateStatus::Failed
        );
        // …and the slot stays claimed, so nothing starts on top of it.
        assert!(reloaded
            .begin(UpdateKind::Binaries, false, Actor::system())
            .is_err());
    }

    #[test]
    fn helper_outcomes_map_to_run_statuses() {
        let parse = |outcome: &str| {
            HelperResult {
                run: "up-1".into(),
                outcome: outcome.into(),
                detail: String::new(),
            }
            .into_outcome()
        };
        assert_eq!(parse("ok"), (UpdateStatus::Succeeded, None));
        assert_eq!(parse("rolled_back").0, UpdateStatus::RolledBack);
        assert_eq!(parse("error").0, UpdateStatus::Failed);
        // An outcome the helper never writes still fails closed.
        assert_eq!(parse("wat").0, UpdateStatus::Failed);
    }

    #[test]
    fn actor_labels_name_the_agent_behind_a_run() {
        let user = Actor::from_caller(&Caller::User);
        assert_eq!(user.label(), "user");
        let agent = Actor {
            kind: ActorKind::Agent,
            id: "meta".into(),
            workspace: Some("ws-1".into()),
            instance: Some("meta-1".into()),
        };
        assert_eq!(agent.label(), "agent meta (ws-1, meta-1)");
    }

    #[test]
    fn summary_names_actor_commit_and_error() {
        let mut run = UpdateRun::new(UpdateKind::Binaries, false, Actor::system());
        run.commit = Some("abc1234".into());
        run.commit_subject = Some("fix the thing".into());
        run.status = UpdateStatus::RolledBack;
        run.error = Some("health deadline".into());
        let summary = run.summary();
        assert!(summary.contains("ROLLED BACK"));
        assert!(summary.contains("binary hot-swap"));
        assert!(summary.contains("abc1234 fix the thing"));
        assert!(summary.contains("health deadline"));
    }

    #[tokio::test]
    async fn output_replays_from_a_cursor_then_serves_the_tail_when_done() {
        let (runs, _temp) = temp_runs();
        let run = runs
            .begin(UpdateKind::Binaries, false, Actor::system())
            .unwrap();
        runs.append_output(&run.id, "hello ");
        runs.append_output(&run.id, "world");
        let live = runs.read_output(&run.id, 6).unwrap();
        assert_eq!(live["data"], "world");
        assert_eq!(live["done"], false);
        runs.finalize(&run.id, UpdateStatus::Succeeded, None);
        let done = runs.read_output(&run.id, 0).unwrap();
        assert_eq!(done["data"], "hello world");
        assert_eq!(done["done"], true);
    }
}
