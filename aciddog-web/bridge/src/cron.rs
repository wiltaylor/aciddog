//! Workspace cron jobs: `cron "<name>" { … }` blocks in workspace.wcl
//! ([`crate::workspace_store::CronDef`]) fire on a 5-field cron expression
//! (`schedule`, local time) or a simple interval (`every = "15m"`), running
//! one of three actions — a workspace script definition, task-daemon mail
//! (`from: "system"`, the webhook delivery path) or a new kanban ticket.
//!
//! The scheduler ticks once per wall-clock minute and re-reads every
//! workspace's definitions each tick, so WCL edits take effect without a
//! restart. Missed minutes are skipped (standard cron: no catch-up after
//! downtime or suspend). Interval jobs anchor to when the definition was
//! first seen — the first fire is one interval later, and a bridge restart
//! resets the clock. A job never overlaps itself: while a run is in flight
//! further due ticks are skipped. Last-run outcomes are live state on the
//! workspace snapshot (`cron_runs`, the `pkg_sync` pattern) — they reset on
//! restart.
//!
//! DST caveat of matching `chrono::Local`: a spring-forward-skipped local
//! hour does not fire; the repeated fall-back hour can fire twice.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::Json;
use chrono::{DateTime, Datelike, Local, Timelike};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::routes::AppState;
use crate::workspace_store::{self, CronDef};

/* ------------------------------ expressions ------------------------------ */

/// A parsed 5-field cron expression (minute hour day-of-month month
/// day-of-week) as per-field bitmasks. Supports `*`, values, ranges, lists
/// and steps (`*/n`, `a-b/n`, `a/n` = `a-max/n`); numeric only (no month or
/// weekday names); day-of-week 0-7 with both 0 and 7 meaning Sunday. The
/// standard quirk applies: when day-of-month AND day-of-week are both
/// restricted, a time matching either fires.
pub struct CronExpr {
    minute: u64,
    hour: u64,
    dom: u64,
    month: u64,
    dow: u64,
    dom_restricted: bool,
    dow_restricted: bool,
}

impl CronExpr {
    pub fn parse(s: &str) -> Result<CronExpr, String> {
        let fields: Vec<&str> = s.split_whitespace().collect();
        if fields.len() != 5 {
            return Err(format!(
                "expected 5 fields (minute hour day-of-month month day-of-week), got {}",
                fields.len()
            ));
        }
        let (minute, _) = parse_field(fields[0], 0, 59).map_err(|e| format!("minute: {e}"))?;
        let (hour, _) = parse_field(fields[1], 0, 23).map_err(|e| format!("hour: {e}"))?;
        let (dom, dom_restricted) =
            parse_field(fields[2], 1, 31).map_err(|e| format!("day-of-month: {e}"))?;
        let (month, _) = parse_field(fields[3], 1, 12).map_err(|e| format!("month: {e}"))?;
        let (dow, dow_restricted) =
            parse_field(fields[4], 0, 7).map_err(|e| format!("day-of-week: {e}"))?;
        // Fold 7 (Sunday, POSIX alt) onto 0.
        let dow = if dow & (1 << 7) != 0 {
            (dow | 1) & !(1 << 7)
        } else {
            dow
        };
        Ok(CronExpr {
            minute,
            hour,
            dom,
            month,
            dow,
            dom_restricted,
            dow_restricted,
        })
    }

    pub fn matches(&self, t: &DateTime<Local>) -> bool {
        self.matches_parts(
            t.minute(),
            t.hour(),
            t.day(),
            t.month(),
            t.weekday().num_days_from_sunday(),
        )
    }

    fn matches_parts(&self, minute: u32, hour: u32, dom: u32, month: u32, dow: u32) -> bool {
        if self.minute & (1 << minute) == 0
            || self.hour & (1 << hour) == 0
            || self.month & (1 << month) == 0
        {
            return false;
        }
        let dom_ok = self.dom & (1 << dom) != 0;
        let dow_ok = self.dow & (1 << dow) != 0;
        if self.dom_restricted && self.dow_restricted {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }
}

/// One cron field → (bitmask, was-restricted). Restricted = anything other
/// than a bare `*` (the day-of-month/day-of-week OR rule needs to know).
fn parse_field(spec: &str, min: u32, max: u32) -> Result<(u64, bool), String> {
    if spec == "*" {
        return Ok((mask(min, max, 1), false));
    }
    let mut out = 0u64;
    for part in spec.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((range, step)) => {
                let step: u32 = step
                    .parse()
                    .ok()
                    .filter(|s| *s >= 1)
                    .ok_or_else(|| format!("invalid step in {part:?}"))?;
                (range, step)
            }
            None => (part, 1),
        };
        let (lo, hi) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            (parse_num(a)?, parse_num(b)?)
        } else {
            let v = parse_num(range)?;
            // A bare value with a step runs to the field's end (Vixie cron).
            if part.contains('/') {
                (v, max)
            } else {
                (v, v)
            }
        };
        if lo < min || hi > max || lo > hi {
            return Err(format!("{range:?} is outside {min}-{max}"));
        }
        out |= mask(lo, hi, step);
    }
    Ok((out, true))
}

fn parse_num(s: &str) -> Result<u32, String> {
    if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
        return Err(format!("invalid value {s:?}"));
    }
    s.parse().map_err(|_| format!("invalid value {s:?}"))
}

fn mask(lo: u32, hi: u32, step: u32) -> u64 {
    (lo..=hi)
        .step_by(step as usize)
        .fold(0u64, |m, v| m | (1 << v))
}

/// `"15m" | "2h" | "1d"` → interval. The scheduler ticks per minute, so the
/// minimum is one minute.
pub fn parse_every(s: &str) -> Result<Duration, String> {
    let s = s.trim();
    let Some(unit) = s.chars().last() else {
        return Err("empty interval".into());
    };
    let unit_secs = match unit {
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        _ => {
            return Err(format!(
                "invalid interval {s:?} (expected <n>m, <n>h or <n>d)"
            ))
        }
    };
    let n = parse_num(&s[..s.len() - 1])
        .ok()
        .filter(|n| *n >= 1)
        .ok_or_else(|| format!("invalid interval {s:?} (expected <n>m, <n>h or <n>d)"))?;
    Ok(Duration::from_secs(u64::from(n) * unit_secs))
}

/* --------------------------------- runtime -------------------------------- */

/// The last run's outcome, shown on the workspace snapshot (`cron_runs`).
#[derive(Debug, Clone, serde::Serialize)]
pub struct CronRunStatus {
    pub name: String,
    /// `ok` | `error`
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Unix seconds of the run's completion.
    pub at: u64,
}

impl CronRunStatus {
    fn from_result(name: &str, result: Result<String, String>) -> Self {
        let (status, message) = match result {
            Ok(summary) => ("ok", summary),
            Err(detail) => ("error", detail),
        };
        let message: String = message.chars().take(500).collect();
        CronRunStatus {
            name: name.to_string(),
            status: status.to_string(),
            message: (!message.is_empty()).then_some(message),
            at: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0),
        }
    }
}

/// Per-job scheduler bookkeeping, keyed by (workspace id, job name).
#[derive(Clone, Default)]
pub struct CronRuntime {
    jobs: Arc<tokio::sync::Mutex<HashMap<(String, String), JobState>>>,
}

#[derive(Default)]
struct JobState {
    /// Unix minute (`timestamp / 60`) of the last `schedule` fire — the
    /// double-fire guard for a jittery tick landing twice in one minute.
    last_minute: Option<i64>,
    /// `every` anchor in unix minutes: set without firing when the job is
    /// first seen, then advanced on each fire. Minute-based (not `Instant`)
    /// so tick jitter can't make a 1-minute interval miss every other tick.
    last_fire: Option<i64>,
    running: bool,
}

/* -------------------------------- scheduler ------------------------------- */

/// Tick once per wall-clock minute, forever.
pub fn spawn_scheduler(state: AppState) {
    tokio::spawn(async move {
        loop {
            let now = Local::now();
            // Land ~50ms past the boundary so the fired minute is unambiguous.
            let elapsed_ms =
                u64::from(now.second()) * 1000 + u64::from(now.timestamp_subsec_millis());
            tokio::time::sleep(Duration::from_millis(60_050u64.saturating_sub(elapsed_ms))).await;
            tick(&state, Local::now()).await;
        }
    });
}

async fn tick(state: &AppState, now: DateTime<Local>) {
    let minute = now.timestamp().div_euclid(60);
    let workspaces: Vec<(String, PathBuf)> = state
        .sessions
        .snapshot()
        .workspaces
        .iter()
        .map(|w| (w.id.clone(), PathBuf::from(&w.root)))
        .collect();
    let mut seen: HashSet<(String, String)> = HashSet::new();
    for (workspace_id, root) in workspaces {
        if !root.join("workspace.wcl").is_file() {
            continue;
        }
        let stored = {
            let root = root.clone();
            match tokio::task::spawn_blocking(move || workspace_store::read(&root)).await {
                Ok(Ok(stored)) => stored,
                Ok(Err(error)) => {
                    tracing::warn!(workspace = %workspace_id, "cron tick: read workspace.wcl: {error:#}");
                    continue;
                }
                Err(error) => {
                    tracing::warn!(workspace = %workspace_id, "cron tick: {error}");
                    continue;
                }
            }
        };
        for def in stored.crons {
            let key = (workspace_id.clone(), def.name.clone());
            seen.insert(key.clone());
            if !def.enabled || !claim_if_due(&state.crons, key, &def, &now, minute).await {
                continue;
            }
            spawn_job(state.clone(), workspace_id.clone(), root.clone(), def);
        }
    }
    // Deleted/renamed jobs start fresh; in-flight runs keep their claim so
    // the completion handler can release it.
    let mut jobs = state.crons.jobs.lock().await;
    jobs.retain(|key, job| seen.contains(key) || job.running);
}

/// Decide whether the job is due this tick and, if so, claim it (mark it
/// running and stamp the fire) under one lock so a concurrent run-now or a
/// duplicate tick can't double-fire.
async fn claim_if_due(
    runtime: &CronRuntime,
    key: (String, String),
    def: &CronDef,
    now: &DateTime<Local>,
    minute: i64,
) -> bool {
    let mut jobs = runtime.jobs.lock().await;
    let job = jobs.entry(key).or_default();
    if job.running {
        return false;
    }
    // Expressions were validated when workspace.wcl was read; a parse failure
    // here means the definition is invalid and was already warned about.
    let due = if let Some(expr) = &def.schedule {
        CronExpr::parse(expr)
            .map(|expr| expr.matches(now) && job.last_minute != Some(minute))
            .unwrap_or(false)
    } else if let Some(every) = &def.every {
        match (parse_every(every), job.last_fire) {
            (Ok(interval), Some(prev)) => minute - prev >= (interval.as_secs() / 60) as i64,
            (Ok(_), None) => {
                job.last_fire = Some(minute);
                false
            }
            (Err(_), _) => false,
        }
    } else {
        false
    };
    if due {
        job.running = true;
        job.last_minute = Some(minute);
        job.last_fire = Some(minute);
    }
    due
}

fn spawn_job(state: AppState, workspace_id: String, root: PathBuf, def: CronDef) {
    tokio::spawn(async move {
        let result = execute(&state, &workspace_id, &root, &def).await;
        let status = CronRunStatus::from_result(&def.name, result);
        match status.status.as_str() {
            "ok" => {
                tracing::info!(workspace = %workspace_id, cron = %def.name, "cron job completed")
            }
            _ => tracing::warn!(
                workspace = %workspace_id,
                cron = %def.name,
                detail = status.message.as_deref().unwrap_or(""),
                "cron job failed"
            ),
        }
        state.sessions.set_cron_run(&workspace_id, status);
        let mut jobs = state.crons.jobs.lock().await;
        if let Some(job) = jobs.get_mut(&(workspace_id, def.name)) {
            job.running = false;
        }
    });
}

/* --------------------------------- actions -------------------------------- */

/// Run one cron job's action; the outcome becomes its last-run status.
async fn execute(
    state: &AppState,
    workspace_id: &str,
    root: &Path,
    def: &CronDef,
) -> Result<String, String> {
    let sock = &state.cfg.taskd_sock;
    if let Some(script) = &def.script {
        run_script(
            sock,
            crate::taskman::script_path(state),
            state.sessions.display_number(workspace_id),
            // The workspace's repo credentials, so the script's own `git
            // fetch/pull/push` authenticate (the bridge's clone/fetch already
            // do). Built here rather than inside run_script, which takes
            // discrete params instead of AppState so its tests can call it.
            &state.sessions.workspace_git_env(workspace_id),
            workspace_id,
            root,
            &def.name,
            script,
        )
        .await
    } else if let Some(mail) = &def.mail {
        crate::webhook::send_system_mail(sock, workspace_id, &mail.to, &mail.body)
            .await
            .map(|_| format!("mail sent to '{}'", mail.to))
            .map_err(|e| e.message().to_string())
    } else if let Some(ticket) = &def.ticket {
        create_ticket(sock, workspace_id, ticket).await
    } else {
        // read_crons and the save handler both enforce exactly one action.
        Err("cron job has no action".into())
    }
}

async fn create_ticket(
    sock: &Path,
    workspace_id: &str,
    ticket: &workspace_store::CronTicket,
) -> Result<String, String> {
    let mut params = json!({
        "board": ticket.board.as_deref().unwrap_or(workspace_id),
        "title": ticket.title,
        "description": ticket.description,
    });
    if let Some(column) = &ticket.column {
        params["column"] = json!(column);
    }
    crate::taskman::call(sock, "task.create", params)
        .await
        .map(|v| match v.pointer("/task/id").and_then(Value::as_str) {
            Some(id) => format!("created ticket {id}"),
            None => "created ticket".to_string(),
        })
        .map_err(|e| ApiError::from(e).message().to_string())
}

/// Run a workspace script definition standalone (the mailbox-script model,
/// not the task-bound column-script one): `/bin/sh -c` in the workspace root,
/// success = exit 0.
#[allow(clippy::too_many_arguments)]
async fn run_script(
    sock: &Path,
    path_env: String,
    display: Option<u32>,
    git_env: &[(String, String)],
    workspace_id: &str,
    root: &Path,
    cron_name: &str,
    script_name: &str,
) -> Result<String, String> {
    let stored = workspace_store::read(root).map_err(|e| format!("read workspace.wcl: {e:#}"))?;
    let Some(script) = stored.scripts.into_iter().find(|s| s.name == script_name) else {
        return Err(format!(
            "script '{script_name}' is not defined in workspace.wcl"
        ));
    };
    let child = script_command(
        sock,
        path_env,
        display,
        git_env,
        workspace_id,
        root,
        cron_name,
        &script,
    )
    .spawn()
    .map_err(|e| format!("script '{script_name}' could not start: {e}"))?;
    let output = tokio::time::timeout(
        Duration::from_secs(script.timeout_secs),
        child.wait_with_output(),
    )
    .await
    .map_err(|_| {
        format!(
            "script '{script_name}' timed out after {}s",
            script.timeout_secs
        )
    })?
    .map_err(|e| format!("script '{script_name}' failed: {e}"))?;
    if output.status.success() {
        return Ok(format!("script '{script_name}' completed (exit 0)"));
    }
    let stderr: String = String::from_utf8_lossy(&output.stderr)
        .chars()
        .take(400)
        .collect();
    let stderr = stderr.trim();
    let detail = match output.status.code() {
        Some(code) if stderr.is_empty() => format!("failed (exit {code})"),
        Some(code) => format!("failed (exit {code}): {stderr}"),
        None => "failed (terminated by signal)".to_string(),
    };
    Err(format!("script '{script_name}' {detail}"))
}

/// The child `run_script` spawns. Split out as a builder (the shape
/// `testrunner::host_command` already has) so a test can assert over the env
/// pairs it sets *without* spawning: the child inherits the test process's own
/// environment, and every test running inside an agent session inherits that
/// session's workspace git credentials — so "an empty pair list leaves the
/// child's git env alone" is unobservable from inside the child.
#[allow(clippy::too_many_arguments)]
fn script_command(
    sock: &Path,
    path_env: String,
    display: Option<u32>,
    git_env: &[(String, String)],
    workspace_id: &str,
    root: &Path,
    cron_name: &str,
    script: &workspace_store::ScriptDef,
) -> tokio::process::Command {
    let mut command = tokio::process::Command::new("/bin/sh");
    command
        .arg("-c")
        .arg(&script.command)
        .current_dir(root)
        .env("ACIDDOG_TASK_WORKSPACE", workspace_id)
        .env("ACIDDOG_TASK_SOCKET", sock)
        .env("ACIDDOG_CRON_NAME", cron_name)
        .env("PATH", path_env)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    if let Some(n) = display {
        command.env("DISPLAY", format!(":{n}"));
    }
    // cwd is the workspace root, but the checkouts are below it and env is
    // inherited, so a script that does `cd <repo> && git push` is covered.
    for (k, v) in git_env {
        command.env(k, v);
    }
    // Inheritance is also how a malformed GIT_CONFIG_* set reaches a child that
    // never built one, and such a set costs it every git command
    // (t-51e53d5a3f64). Guarded last, over the effective env.
    crate::gitcred::guard_command_env(
        &mut command,
        &format!("cron job '{cron_name}' (workspace {workspace_id})"),
        git_env,
    );
    command
}

/* -------------------------------- handlers -------------------------------- */

/// Normalize and validate a definition arriving over HTTP. The same rules
/// `read_crons` applies, as 400s instead of warn-and-skip.
fn validate_def(mut def: CronDef) -> Result<CronDef, String> {
    if !workspace_store::valid_slug(&def.name) {
        return Err(
            "cron name must be a kebab-case slug (lowercase letters, digits, hyphens)".into(),
        );
    }
    def.schedule = def
        .schedule
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    def.every = def
        .every
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    match (&def.schedule, &def.every) {
        (Some(expr), None) => {
            CronExpr::parse(expr).map_err(|e| format!("invalid schedule: {e}"))?;
        }
        (None, Some(expr)) => {
            parse_every(expr).map_err(|e| format!("invalid every: {e}"))?;
        }
        _ => return Err("exactly one of schedule or every is required".into()),
    }
    def.script = def.script.filter(|s| !s.is_empty());
    let actions = usize::from(def.script.is_some())
        + usize::from(def.mail.is_some())
        + usize::from(def.ticket.is_some());
    if actions != 1 {
        return Err("exactly one of script, mail or ticket is required".into());
    }
    if def
        .script
        .as_deref()
        .is_some_and(|s| !workspace_store::valid_slug(s))
    {
        return Err("script must be a kebab-case definition name".into());
    }
    if let Some(mail) = &mut def.mail {
        mail.to = mail.to.trim().to_string();
        if mail.to != "user" && !workspace_store::valid_slug(&mail.to) {
            return Err("mail.to must be \"user\" or a kebab-case definition name".into());
        }
        if mail.body.trim().is_empty() || mail.body.len() > 4096 {
            return Err("mail.body must be 1-4096 characters".into());
        }
    }
    if let Some(ticket) = &mut def.ticket {
        ticket.title = ticket.title.trim().to_string();
        if ticket.title.is_empty() || ticket.title.len() > 256 {
            return Err("ticket.title must be 1-256 characters".into());
        }
        if ticket.description.len() > 4096 {
            return Err("ticket.description must be at most 4096 characters".into());
        }
        ticket.column = ticket
            .column
            .take()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        ticket.board = ticket
            .board
            .take()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
    }
    Ok(def)
}

#[derive(Deserialize)]
pub struct CronDefSaveReq {
    workspace_id: String,
    #[serde(flatten)]
    def: CronDef,
    #[serde(default)]
    prev_name: Option<String>,
}

pub async fn def_save_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CronDefSaveReq>,
) -> Result<Json<Value>, ApiError> {
    let def = validate_def(req.def).map_err(ApiError::bad_request)?;
    let root = state
        .sessions
        .workspace_root(&req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?;
    let prev_name = req.prev_name;
    let crons = tokio::task::spawn_blocking(move || {
        workspace_store::upsert_cron(&root, def, prev_name.as_deref())?;
        Ok::<_, anyhow::Error>(workspace_store::read(&root)?.crons)
    })
    .await
    .map_err(|e| ApiError::internal(format!("save cron: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("save cron: {e:#}")))?;
    state.sessions.refresh_workspace_crons(&req.workspace_id);
    Ok(Json(json!({ "crons": crons })))
}

#[derive(Deserialize)]
pub struct CronDefDeleteReq {
    workspace_id: String,
    name: String,
}

pub async fn def_delete_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CronDefDeleteReq>,
) -> Result<Json<Value>, ApiError> {
    {
        let jobs = state.crons.jobs.lock().await;
        if jobs
            .get(&(req.workspace_id.clone(), req.name.clone()))
            .is_some_and(|job| job.running)
        {
            return Err(ApiError::conflict("cron job is currently running"));
        }
    }
    let root = state
        .sessions
        .workspace_root(&req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?;
    let name = req.name;
    let crons = tokio::task::spawn_blocking(move || {
        workspace_store::delete_cron(&root, &name)?;
        Ok::<_, anyhow::Error>(workspace_store::read(&root)?.crons)
    })
    .await
    .map_err(|e| ApiError::internal(format!("delete cron: {e}")))?
    .map_err(|e| ApiError::bad_request(format!("delete cron: {e:#}")))?;
    state.sessions.refresh_workspace_crons(&req.workspace_id);
    Ok(Json(json!({ "crons": crons })))
}

#[derive(Deserialize)]
pub struct CronRunReq {
    workspace_id: String,
    name: String,
}

/// Fire a job now (the CLI's `aciddog cron run` and the UI's Run button).
/// Runs regardless of `enabled` — an explicit fire is a test. Synchronous:
/// the response carries the run's outcome, bounded by the script timeout.
pub async fn run_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<CronRunReq>,
) -> Result<Json<Value>, ApiError> {
    let root = state
        .sessions
        .workspace_root(&req.workspace_id)
        .ok_or_else(|| ApiError::not_found(format!("workspace {}", req.workspace_id)))?;
    let stored = workspace_store::read(&root)
        .map_err(|e| ApiError::internal(format!("read workspace.wcl: {e:#}")))?;
    let Some(def) = stored.crons.into_iter().find(|c| c.name == req.name) else {
        return Err(ApiError::not_found(format!("cron job {}", req.name)));
    };
    let key = (req.workspace_id.clone(), req.name.clone());
    {
        let mut jobs = state.crons.jobs.lock().await;
        let job = jobs.entry(key.clone()).or_default();
        if job.running {
            return Err(ApiError::conflict("cron job is already running"));
        }
        job.running = true;
    }
    let result = execute(&state, &req.workspace_id, &root, &def).await;
    {
        let mut jobs = state.crons.jobs.lock().await;
        if let Some(job) = jobs.get_mut(&key) {
            job.running = false;
        }
    }
    let status = CronRunStatus::from_result(&def.name, result);
    state
        .sessions
        .set_cron_run(&req.workspace_id, status.clone());
    Ok(Json(json!({ "status": status })))
}

#[cfg(test)]
mod tests {
    use aciddog_common::gitconfig;

    use super::*;
    use crate::workspace_store::{CronMail, CronTicket};

    fn expr(s: &str) -> CronExpr {
        CronExpr::parse(s).unwrap()
    }

    #[test]
    fn parses_wildcards_values_ranges_lists_and_steps() {
        // (minute, hour, dom, month, dow)
        let e = expr("* * * * *");
        assert!(e.matches_parts(0, 0, 1, 1, 0));
        assert!(e.matches_parts(59, 23, 31, 12, 6));

        let e = expr("0 9 * * 1-5");
        assert!(e.matches_parts(0, 9, 17, 7, 5)); // Friday 09:00
        assert!(!e.matches_parts(1, 9, 17, 7, 5));
        assert!(!e.matches_parts(0, 10, 17, 7, 5));
        assert!(!e.matches_parts(0, 9, 18, 7, 6)); // Saturday
        assert!(!e.matches_parts(0, 9, 19, 7, 0)); // Sunday

        let e = expr("*/15 0,12 1 */3 *");
        assert!(e.matches_parts(45, 12, 1, 7, 3));
        assert!(e.matches_parts(0, 0, 1, 1, 0));
        assert!(!e.matches_parts(10, 12, 1, 7, 3));
        assert!(!e.matches_parts(0, 1, 1, 7, 3));
        assert!(!e.matches_parts(0, 12, 2, 7, 3));
        assert!(!e.matches_parts(0, 12, 1, 8, 3));

        // Range with step, and a bare value with a step running to the end.
        let e = expr("10-30/10 5/6 * * *");
        for (minute, ok) in [(10, true), (20, true), (30, true), (15, false), (40, false)] {
            assert_eq!(e.matches_parts(minute, 5, 1, 1, 0), ok, "minute {minute}");
        }
        for (hour, ok) in [(5, true), (11, true), (17, true), (23, true), (6, false)] {
            assert_eq!(e.matches_parts(10, hour, 1, 1, 0), ok, "hour {hour}");
        }
    }

    #[test]
    fn dow_seven_is_sunday() {
        let e = expr("0 0 * * 7");
        assert!(e.matches_parts(0, 0, 5, 6, 0));
        assert!(!e.matches_parts(0, 0, 5, 6, 1));
    }

    /// The standard quirk: both dom and dow restricted → either matches.
    #[test]
    fn dom_dow_or_rule() {
        let e = expr("0 0 13 * 5");
        assert!(e.matches_parts(0, 0, 13, 6, 3)); // the 13th, a Wednesday
        assert!(e.matches_parts(0, 0, 20, 6, 5)); // a Friday, not the 13th
        assert!(!e.matches_parts(0, 0, 20, 6, 4));
        // Only one restricted → AND semantics.
        let e = expr("0 0 13 * *");
        assert!(e.matches_parts(0, 0, 13, 6, 3));
        assert!(!e.matches_parts(0, 0, 20, 6, 5));
    }

    #[test]
    fn rejects_malformed_expressions() {
        for bad in [
            "",
            "* * * *",
            "* * * * * *",
            "60 * * * *",
            "* 24 * * *",
            "* * 0 * *",
            "* * 32 * *",
            "* * * 13 *",
            "* * * * 8",
            "5-1 * * * *",
            "*/0 * * * *",
            "a * * * *",
            "1--2 * * * *",
            "-1 * * * *",
            "1,60 * * * *",
        ] {
            assert!(CronExpr::parse(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn every_intervals() {
        assert_eq!(parse_every("15m").unwrap(), Duration::from_secs(900));
        assert_eq!(parse_every("2h").unwrap(), Duration::from_secs(7200));
        assert_eq!(parse_every("1d").unwrap(), Duration::from_secs(86_400));
        for bad in ["", "m", "15", "0m", "15x", "-5m", "+5m", "1.5h", "15 m"] {
            assert!(parse_every(bad).is_err(), "accepted {bad:?}");
        }
    }

    fn base_def() -> CronDef {
        CronDef {
            name: "job".into(),
            schedule: Some("0 9 * * *".into()),
            every: None,
            script: None,
            mail: Some(CronMail {
                to: "user".into(),
                body: "hello".into(),
            }),
            ticket: None,
            enabled: true,
        }
    }

    #[test]
    fn validate_requires_one_trigger_and_one_action() {
        assert!(validate_def(base_def()).is_ok());
        // Both or neither trigger.
        let mut d = base_def();
        d.every = Some("15m".into());
        assert!(validate_def(d).is_err());
        let mut d = base_def();
        d.schedule = None;
        assert!(validate_def(d).is_err());
        // Invalid expressions.
        let mut d = base_def();
        d.schedule = Some("nope".into());
        assert!(validate_def(d).is_err());
        let mut d = base_def();
        d.schedule = None;
        d.every = Some("0m".into());
        assert!(validate_def(d).is_err());
        // Zero or two actions.
        let mut d = base_def();
        d.mail = None;
        assert!(validate_def(d).is_err());
        let mut d = base_def();
        d.script = Some("lint".into());
        assert!(validate_def(d).is_err());
        // Field grammar.
        let mut d = base_def();
        d.name = "Bad Name".into();
        assert!(validate_def(d).is_err());
        let mut d = base_def();
        d.mail.as_mut().unwrap().to = "Not A Slug".into();
        assert!(validate_def(d).is_err());
        let mut d = base_def();
        d.mail.as_mut().unwrap().body = "  ".into();
        assert!(validate_def(d).is_err());
        let mut d = base_def();
        d.mail = None;
        d.ticket = Some(CronTicket {
            title: "  ".into(),
            description: String::new(),
            column: None,
            board: None,
        });
        assert!(validate_def(d).is_err());
        // Empty optional ticket fields normalize to None.
        let mut d = base_def();
        d.mail = None;
        d.ticket = Some(CronTicket {
            title: " Weekly triage ".into(),
            description: String::new(),
            column: Some("  ".into()),
            board: None,
        });
        let v = validate_def(d).unwrap();
        assert_eq!(v.ticket.as_ref().unwrap().title, "Weekly triage");
        assert!(v.ticket.as_ref().unwrap().column.is_none());
    }

    #[tokio::test]
    async fn schedule_claim_fires_once_per_minute_and_respects_running() {
        let runtime = CronRuntime::default();
        let def = base_def();
        let key = ("ws1".to_string(), "job".to_string());
        let at_nine = Local::now()
            .with_hour(9)
            .unwrap()
            .with_minute(0)
            .unwrap()
            .with_second(0)
            .unwrap();
        let minute = at_nine.timestamp().div_euclid(60);
        assert!(claim_if_due(&runtime, key.clone(), &def, &at_nine, minute).await);
        // Same minute again (jittery tick): the run is in flight AND the
        // minute already fired.
        assert!(!claim_if_due(&runtime, key.clone(), &def, &at_nine, minute).await);
        runtime.jobs.lock().await.get_mut(&key).unwrap().running = false;
        assert!(!claim_if_due(&runtime, key.clone(), &def, &at_nine, minute).await);
        // A non-matching minute never fires.
        let at_ten = at_nine.with_hour(10).unwrap();
        assert!(!claim_if_due(&runtime, key.clone(), &def, &at_ten, minute + 60).await);
    }

    /// Fake-daemon round trip (the webhook/taskman test pattern): the ticket
    /// action addresses the workspace's default board unless one is given,
    /// and daemon rejections surface as readable errors.
    #[tokio::test]
    async fn ticket_action_targets_default_board_and_maps_errors() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let dir = tempfile::tempdir().unwrap();
        let sock = dir.path().join("taskd.sock");
        let listener = tokio::net::UnixListener::bind(&sock).unwrap();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                tokio::spawn(async move {
                    let (r, mut w) = stream.into_split();
                    let mut lines = BufReader::new(r).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let req: Value = serde_json::from_str(&line).unwrap();
                        assert_eq!(req["method"], "task.create");
                        let resp = match req["params"]["board"].as_str() {
                            Some("demo") => {
                                assert_eq!(req["params"]["title"], "Weekly triage");
                                assert_eq!(req["params"]["column"], "c-1");
                                json!({"jsonrpc": "2.0", "id": req["id"],
                                       "result": {"task": {"id": "t-9"}}})
                            }
                            _ => json!({"jsonrpc": "2.0", "id": req["id"],
                                        "error": {"code": -32000, "message": "no board"}}),
                        };
                        let _ = w.write_all(format!("{resp}\n").as_bytes()).await;
                    }
                });
            }
        });

        let ticket = workspace_store::CronTicket {
            title: "Weekly triage".into(),
            description: "Sweep.".into(),
            column: Some("c-1".into()),
            board: None,
        };
        let summary = create_ticket(&sock, "demo", &ticket).await.unwrap();
        assert_eq!(summary, "created ticket t-9");
        let other = workspace_store::CronTicket {
            board: Some("b-nope".into()),
            ..ticket
        };
        let error = create_ticket(&sock, "demo", &other).await.unwrap_err();
        assert!(error.contains("no board"), "{error}");
    }

    #[tokio::test]
    async fn script_action_runs_in_workspace_root_and_reports_failures() {
        let temp = tempfile::tempdir().unwrap();
        let ws = workspace_store::create(temp.path(), "Crons").unwrap();
        for (name, command) in [
            (
                "touch-marker",
                "echo \"$ACIDDOG_CRON_NAME:$ACIDDOG_TASK_WORKSPACE\" > marker",
            ),
            ("fail-loudly", "echo boom >&2; exit 3"),
            ("sleep-forever", "sleep 30"),
        ] {
            workspace_store::upsert_script(
                &ws.root,
                workspace_store::ScriptDef {
                    name: name.into(),
                    command: command.into(),
                    timeout_secs: 1,
                    mailbox: false,
                },
                None,
            )
            .unwrap();
        }
        let sock = temp.path().join("taskd.sock");
        let path_env = std::env::var("PATH").unwrap_or_default();

        let summary = run_script(
            &sock,
            path_env.clone(),
            None,
            &[],
            "demo",
            &ws.root,
            "job",
            "touch-marker",
        )
        .await
        .unwrap();
        assert_eq!(summary, "script 'touch-marker' completed (exit 0)");
        let marker = std::fs::read_to_string(ws.root.join("marker")).unwrap();
        assert_eq!(marker.trim(), "job:demo");

        let error = run_script(
            &sock,
            path_env.clone(),
            None,
            &[],
            "demo",
            &ws.root,
            "job",
            "fail-loudly",
        )
        .await
        .unwrap_err();
        assert!(
            error.contains("exit 3") && error.contains("boom"),
            "{error}"
        );

        let error = run_script(
            &sock,
            path_env.clone(),
            None,
            &[],
            "demo",
            &ws.root,
            "job",
            "sleep-forever",
        )
        .await
        .unwrap_err();
        assert!(error.contains("timed out after 1s"), "{error}");

        let error = run_script(
            &sock,
            path_env,
            None,
            &[],
            "demo",
            &ws.root,
            "job",
            "missing",
        )
        .await
        .unwrap_err();
        assert!(error.contains("not defined"), "{error}");
    }

    /// The workspace's repo credential pairs reach the script's child, so a
    /// cron job that pushes authenticates instead of prompting for a username.
    ///
    /// The injecting half spawns a real child: explicit `.env()` pairs override
    /// inherited ones, so it holds whatever the ambient environment carries.
    /// The empty-pair-list half must NOT spawn — the child inherits this
    /// process's env too, and every test running inside an agent session
    /// inherits that session's own `GIT_CONFIG_*`/`ACIDDOG_WS_GIT_*` pairs, so
    /// "the pairs were left alone" is unobservable from inside the child
    /// (t-305eb9ef3cfb). It asserts over the built command instead.
    #[tokio::test]
    async fn script_action_injects_the_workspace_git_env() {
        let temp = tempfile::tempdir().unwrap();
        let ws = workspace_store::create(temp.path(), "Crons").unwrap();
        let script = workspace_store::ScriptDef {
            name: "dump-git-env".into(),
            command:
                "echo \"${GIT_CONFIG_COUNT-unset}:${ACIDDOG_WS_GIT_USER_0-unset}\" > git-marker"
                    .into(),
            timeout_secs: 5,
            mailbox: false,
        };
        workspace_store::upsert_script(&ws.root, script.clone(), None).unwrap();
        let sock = temp.path().join("taskd.sock");
        let path_env = std::env::var("PATH").unwrap_or_default();
        // A *well-formed* set, because the injection is now guarded: a count
        // with no pairs behind it is exactly what the guard takes away
        // (t-51e53d5a3f64).
        let git_env = [
            ("GIT_CONFIG_COUNT".to_string(), "1".to_string()),
            (
                "GIT_CONFIG_KEY_0".to_string(),
                "credential.https://h/r.git.helper".to_string(),
            ),
            ("GIT_CONFIG_VALUE_0".to_string(), String::new()),
            ("ACIDDOG_WS_GIT_USER_0".to_string(), "x-token".to_string()),
        ];

        run_script(
            &sock,
            path_env.clone(),
            None,
            &git_env,
            "demo",
            &ws.root,
            "job",
            "dump-git-env",
        )
        .await
        .unwrap();
        let marker = std::fs::read_to_string(ws.root.join("git-marker")).unwrap();
        assert_eq!(marker.trim(), "1:x-token");

        let env = command_env(&script_command(
            &sock,
            path_env.clone(),
            None,
            &git_env,
            "demo",
            &ws.root,
            "job",
            &script,
        ));
        assert_eq!(
            env.get("GIT_CONFIG_COUNT").and_then(Option::as_deref),
            Some("1")
        );
        assert_eq!(
            env.get("ACIDDOG_WS_GIT_USER_0").and_then(Option::as_deref),
            Some("x-token")
        );
        // The cron job's own pairs are still there alongside them.
        assert_eq!(
            env.get("ACIDDOG_CRON_NAME").and_then(Option::as_deref),
            Some("job")
        );

        // A workspace with no credentialed repos yields an empty vec, which
        // must leave the child's env untouched — with one lawful exception:
        // if the *ambient* env is itself malformed, the guard repairs it here,
        // and that is the whole point of the guard. Assert the exception
        // rather than assuming this test's own environment is clean.
        let command = script_command(&sock, path_env, None, &[], "demo", &ws.root, "job", &script);
        let ambient_needs_repair =
            gitconfig::inspect(&gitconfig::protocol_vars(std::env::vars())).is_some();
        let plain = command_env(&command);
        assert!(!plain.keys().any(|k| k.starts_with("ACIDDOG_WS_GIT")));
        if ambient_needs_repair {
            assert_eq!(
                gitconfig::inspect(&crate::gitcred::effective_git_config(&command)),
                None,
                "an ambient malformed set must be repaired, not passed on"
            );
        } else {
            assert!(!plain.contains_key("GIT_CONFIG_COUNT"));
        }
    }

    /// A count that outruns its pairs is fatal to *every* git command in the
    /// child, so the script must never get one — whether it came from the
    /// injected pairs or from the bridge's own inherited env. The assertion is
    /// the invariant rather than a number, because what the contiguous prefix
    /// comes to depends on the env this test itself runs under
    /// (t-51e53d5a3f64).
    #[tokio::test]
    async fn script_action_repairs_a_truncated_git_config_set() {
        let temp = tempfile::tempdir().unwrap();
        let ws = workspace_store::create(temp.path(), "Crons").unwrap();
        let script = workspace_store::ScriptDef {
            name: "dump-git-env".into(),
            command: "env | grep '^GIT_CONFIG_' > git-marker; git init -q repo && git -C repo rev-parse --git-dir > git-out 2>&1".into(),
            timeout_secs: 20,
            mailbox: false,
        };
        workspace_store::upsert_script(&ws.root, script.clone(), None).unwrap();
        let sock = temp.path().join("taskd.sock");
        let path_env = std::env::var("PATH").unwrap_or_default();
        // Over-count with no pairs of its own: fatal to git as it stands.
        let git_env = [("GIT_CONFIG_COUNT".to_string(), "20".to_string())];

        run_script(
            &sock,
            path_env,
            None,
            &git_env,
            "demo",
            &ws.root,
            "job",
            "dump-git-env",
        )
        .await
        .expect("the script's own git must work");

        let dumped = std::fs::read_to_string(ws.root.join("git-marker")).unwrap_or_default();
        let effective = gitconfig::protocol_vars(
            dumped
                .lines()
                .filter_map(|line| line.split_once('='))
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
            "the child's set still needs repairing: {effective:?}"
        );
        let out = std::fs::read_to_string(ws.root.join("git-out")).unwrap_or_default();
        assert!(out.contains(".git"), "git failed in the child: {out}");
    }

    /// Every key the command touches explicitly — NOT the ambient environment
    /// its child would also inherit. A key it *removes* maps to `None` rather
    /// than being dropped: `env_remove` strips an inherited variable from the
    /// child, so "untouched" has to exclude it too.
    fn command_env(command: &tokio::process::Command) -> HashMap<String, Option<String>> {
        command
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| {
                Some((
                    k.to_str()?.to_string(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                ))
            })
            .collect()
    }

    #[tokio::test]
    async fn every_claim_anchors_first_then_fires_per_interval_minute() {
        let runtime = CronRuntime::default();
        let mut def = base_def();
        def.schedule = None;
        def.every = Some("1m".into());
        let key = ("ws1".to_string(), "job".to_string());
        let now = Local::now();
        let minute = now.timestamp().div_euclid(60);
        // First sighting anchors without firing.
        assert!(!claim_if_due(&runtime, key.clone(), &def, &now, minute).await);
        // Same minute again: not yet elapsed.
        assert!(!claim_if_due(&runtime, key.clone(), &def, &now, minute).await);
        // A 1m interval fires on the very next tick (minute arithmetic — a
        // sub-second Instant shortfall must not make it skip ticks).
        assert!(claim_if_due(&runtime, key.clone(), &def, &now, minute + 1).await);
        // In flight → skipped even though due.
        assert!(!claim_if_due(&runtime, key.clone(), &def, &now, minute + 2).await);
        runtime.jobs.lock().await.get_mut(&key).unwrap().running = false;
        // A 5m interval waits out the gap from its last fire.
        def.every = Some("5m".into());
        assert!(!claim_if_due(&runtime, key.clone(), &def, &now, minute + 3).await);
        assert!(claim_if_due(&runtime, key, &def, &now, minute + 6).await);
    }
}
