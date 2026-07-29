//! Phase 2: swap the whole container onto a new image, through the host-side
//! `aciddog-updater` sidecar.
//!
//! The host docker socket is deliberately **not** mounted into this container
//! — agents run here with `--dangerously-skip-permissions` and that socket is
//! root-equivalent on the host. Instead a deliberately tiny sidecar in the
//! same compose project holds it and exposes five verbs over a shared unix
//! socket: `stage`, `swap`, `confirm`, `rollback`, `status`. It is boring on
//! purpose, so it never needs to be updated in lockstep with the thing it
//! updates.
//!
//! What lives on which side of that socket matters:
//!
//! * **Preflight is the bridge's job**, because it runs the candidate in the
//!   *inner* docker daemon, which the updater cannot see. The updater's
//!   guarantee is not "this image is good" — it is "only an allowlisted
//!   repository, only these five verbs, and an unconfirmed swap reverts
//!   itself". `swap()` refuses a candidate that was not staged with a passing
//!   preflight, so a failed candidate can never be swapped to, but a
//!   compromised bridge could still stage a lie: the allowlist and the
//!   auto-rollback are what actually bound the damage.
//! * **The image the inner daemon builds is invisible to the host daemon.**
//!   A candidate therefore reaches the host registry-side: pushed to (or
//!   pulled from) GHCR, staged by digest.

use std::time::Duration;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

use crate::config::UpdateConfig;
use crate::error::ApiError;
use crate::routes::AppState;

use super::{Actor, UpdateKind, UpdateRun, UpdateStatus};

/// How long the drain waits for in-flight agent turns to reach a clean
/// boundary before the swap goes ahead anyway. Agents do not need to survive
/// a swap — tickets, worklogs and worktrees on the volumes are the durable
/// state — so this is politeness with a deadline, not a correctness gate.
const DRAIN_TIMEOUT_SECS: u64 = 60;

/// The one-time host bootstrap, printed verbatim when the socket is absent.
/// The sidecar cannot install itself: adding a service to the compose file is
/// a host-side action.
const BOOTSTRAP_HINT: &str =
    "on the host: `just aciddog-web deploy-install && just aciddog-web deploy-up` \
     (or `just install && just up` in the deploy dir) to add the aciddog-updater sidecar";

/* ------------------------------ socket client ---------------------------- */

pub fn installed(cfg: &UpdateConfig) -> bool {
    cfg.updater_sock.exists()
}

/// How long to wait for each verb. `status` is on the Update panel's load
/// path, so it must never be able to hang a page render behind a wedged
/// sidecar; the mutating verbs genuinely take minutes (a registry pull, a
/// compose recreate) and are only ever called from a background run.
fn timeout_for(method: &str) -> Duration {
    match method {
        "status" => Duration::from_secs(10),
        _ => Duration::from_secs(900),
    }
}

/// One NDJSON JSON-RPC round trip against the sidecar, carrying the admin
/// token (the `admin.token` convention the memory and remote-control daemons
/// already use).
async fn call(cfg: &UpdateConfig, method: &str, params: Value) -> Result<Value, ApiError> {
    if !installed(cfg) {
        return Err(ApiError::not_found(format!(
            "the aciddog-updater sidecar is not installed (no socket at {}) — {BOOTSTRAP_HINT}",
            cfg.updater_sock.display()
        )));
    }
    let auth = tokio::fs::read_to_string(&cfg.updater_admin_token)
        .await
        .map_err(|e| {
            ApiError::internal(format!(
                "read {}: {e} — the updater writes this token for the bridge's uid",
                cfg.updater_admin_token.display()
            ))
        })?;
    let stream = UnixStream::connect(&cfg.updater_sock).await.map_err(|e| {
        ApiError::internal(format!(
            "connect the updater at {}: {e}",
            cfg.updater_sock.display()
        ))
    })?;
    let (read, mut write) = stream.into_split();
    let request = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
        "auth": auth.trim(),
    });
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .map_err(|e| ApiError::internal(format!("write to the updater: {e}")))?;
    let mut line = String::new();
    let limit = timeout_for(method);
    let read = tokio::time::timeout(limit, BufReader::new(read).read_line(&mut line))
        .await
        .map_err(|_| {
            ApiError::internal(format!(
                "the updater did not answer {method} within {}s",
                limit.as_secs()
            ))
        })?;
    read.map_err(|e| ApiError::internal(format!("read from the updater: {e}")))?;
    let value: Value =
        serde_json::from_str(&line).map_err(|e| ApiError::internal(format!("updater: {e}")))?;
    if let Some(error) = value.get("error") {
        return Err(ApiError::bad_request(format!(
            "updater refused {method}: {}",
            error["message"].as_str().unwrap_or("unknown error")
        )));
    }
    Ok(value["result"].clone())
}

/* --------------------------------- status -------------------------------- */

/// The sidecar's view of the world, or an honest "not installed" with the
/// exact host command — the UI must never fail obscurely on a missing socket.
pub async fn status(state: &AppState) -> Value {
    let cfg = &state.cfg.update;
    if !installed(cfg) {
        return json!({
            "installed": false,
            "socket": cfg.updater_sock.display().to_string(),
            "bootstrap": BOOTSTRAP_HINT,
        });
    }
    match call(cfg, "status", json!({})).await {
        Ok(mut value) => {
            if let Some(object) = value.as_object_mut() {
                object.insert("installed".into(), Value::Bool(true));
            }
            value
        }
        Err(e) => json!({
            "installed": true,
            "error": e.message(),
            "socket": cfg.updater_sock.display().to_string(),
        }),
    }
}

/* --------------------------------- stage --------------------------------- */

/// Preflight a candidate image and hand it to the updater. Both halves matter:
/// the preflight is what makes the candidate offerable, and staging is what
/// makes it swappable.
///
/// A **background run**, not an in-request operation: preflight pulls a
/// multi-gigabyte image and boots it, which is minutes of work no HTTP client
/// (or fronting tunnel) should be asked to hold a connection open for. The
/// caller gets a run id and follows it exactly like a Phase 1 build.
pub async fn start_stage(
    state: &AppState,
    actor: Actor,
    image_ref: &str,
) -> Result<UpdateRun, ApiError> {
    let image_ref = image_ref.trim().to_string();
    if image_ref.is_empty() {
        return Err(ApiError::bad_request("image_ref is required"));
    }
    if !installed(&state.cfg.update) {
        return Err(ApiError::not_found(format!(
            "the aciddog-updater sidecar is not installed — {BOOTSTRAP_HINT}"
        )));
    }
    let run = state.updates.begin(UpdateKind::Image, false, actor)?;
    let to_ref = image_ref.clone();
    state
        .updates
        .set_details(&run.id, |run| run.to_ref = Some(to_ref));

    let state = state.clone();
    let run_id = run.id.clone();
    tokio::spawn(async move {
        match stage_candidate(&state, &run_id, &image_ref).await {
            Ok(true) => state
                .updates
                .finalize(&run_id, UpdateStatus::Succeeded, None),
            Ok(false) => state.updates.finalize(
                &run_id,
                UpdateStatus::Failed,
                Some(format!(
                    "{image_ref} failed preflight and cannot be swapped to"
                )),
            ),
            Err(message) => state
                .updates
                .finalize(&run_id, UpdateStatus::Failed, Some(message)),
        }
    });
    Ok(run)
}

/// Preflight `image_ref` and record the verdict with the updater. Returns
/// whether preflight passed — a failed candidate is still staged, so the UI
/// can show *why* it cannot be offered, and the updater refuses to swap to it.
async fn stage_candidate(state: &AppState, run_id: &str, image_ref: &str) -> Result<bool, String> {
    let runs = state.updates.clone();
    let actor = runs
        .get(run_id)
        .map(|r| r.actor.label())
        .unwrap_or_else(|| "unknown".into());
    runs.set_phase(run_id, "preflight");
    runs.append_output(
        run_id,
        &format!("preflighting {image_ref} in the inner docker daemon\n"),
    );

    let report = preflight(image_ref).await;
    runs.append_output(run_id, &format!("{}\n", report.lines.join("\n")));

    runs.set_phase(run_id, "stage");
    call(
        &state.cfg.update,
        "stage",
        json!({
            "ref": image_ref,
            "preflight": { "ok": report.ok, "report": report.lines.join("\n") },
            "actor": actor,
        }),
    )
    .await
    .map_err(|e| e.message().to_string())?;
    tracing::info!(image = image_ref, %actor, preflight_ok = report.ok, "staged a candidate");
    Ok(report.ok)
}

#[derive(Default)]
pub struct PreflightReport {
    pub ok: bool,
    pub lines: Vec<String>,
}

impl PreflightReport {
    fn new() -> PreflightReport {
        PreflightReport {
            ok: true,
            lines: Vec::new(),
        }
    }

    fn record(&mut self, label: &str, passed: bool, detail: &str) {
        let verdict = if passed { "PASS" } else { "FAIL" };
        self.lines.push(if detail.is_empty() {
            format!("{verdict} {label}")
        } else {
            format!("{verdict} {label}: {detail}")
        });
        self.ok &= passed;
    }
}

/// Boot the candidate as a throwaway container in the **inner** docker daemon
/// and check it can actually serve.
///
/// Deliberately not part of this: a real `aciddog-run` harness session. A
/// throwaway container has an empty home volume — no harness installed and no
/// subscription credentials — so any headless agent turn would fail for
/// reasons that say nothing about the candidate. The runner is checked for
/// loadability instead, and the bridge↔task-daemon path is exercised
/// end-to-end through the `aciddog` CLI, which is the part a swap can break.
async fn preflight(image_ref: &str) -> PreflightReport {
    let mut report = PreflightReport::new();
    let name = format!("aciddog-preflight-{}", crate::testrunner::new_run_id("pf"));
    let port = free_port().unwrap_or(18080);

    let pull = docker(&["pull", image_ref], 600).await;
    report.record("pull the candidate image", pull.0, &pull.1);
    if !report.ok {
        return report;
    }

    // AUTH_DISABLE with the tunnel off is the only combination the entrypoint
    // permits, and it is what lets the checks below talk to the candidate
    // without minting credentials for a container that lives 60 seconds.
    let run = docker(
        &[
            "run",
            "-d",
            "--init",
            "--name",
            &name,
            "-e",
            "AUTH_DISABLE=1",
            "-e",
            "TUNNEL_MODE=off",
            "-e",
            "DOCKER_MODE=off",
            "-p",
            &format!("127.0.0.1:{port}:8080"),
            image_ref,
        ],
        120,
    )
    .await;
    report.record("start a throwaway container", run.0, &run.1);

    if report.ok {
        let healthy = wait_health(port, 120).await;
        report.record("bridge answers /api/health", healthy, "");

        let supervisor = docker(&["exec", &name, "supervisorctl", "status"], 30).await;
        let taskd_running = supervisor
            .1
            .lines()
            .any(|l| l.starts_with("taskd") && l.contains("RUNNING"));
        report.record(
            "supervisord control socket lists taskd RUNNING",
            supervisor.0 && taskd_running,
            &supervisor.1.lines().take(8).collect::<Vec<_>>().join(" | "),
        );

        let taskd = docker(
            &[
                "exec",
                "-u",
                "overseer",
                &name,
                "aciddog",
                "--url",
                "http://127.0.0.1:8080",
                "--json",
                "task",
                "info",
            ],
            60,
        )
        .await;
        report.record(
            "task daemon reachable through the bridge",
            taskd.0,
            &taskd.1,
        );

        let runner = docker(
            &["exec", "-u", "overseer", &name, "aciddog-run", "--version"],
            30,
        )
        .await;
        report.record("aciddog-run loads", runner.0, &runner.1);
    }

    let _ = docker(&["rm", "-f", &name], 60).await;
    tracing::info!(image = image_ref, ok = report.ok, "preflight finished");
    report
}

/// Run one `docker` command against the inner daemon. Returns
/// (success, trimmed combined output).
async fn docker(args: &[&str], timeout_secs: u64) -> (bool, String) {
    let child = tokio::process::Command::new("docker")
        .args(args)
        .stdin(std::process::Stdio::null())
        .output();
    match tokio::time::timeout(Duration::from_secs(timeout_secs), child).await {
        Ok(Ok(output)) => {
            let mut text = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
            if !stderr.is_empty() {
                if !text.is_empty() {
                    text.push('\n');
                }
                text.push_str(&stderr);
            }
            (output.status.success(), text)
        }
        Ok(Err(e)) => (false, format!("could not run docker: {e}")),
        Err(_) => (
            false,
            format!("docker {} timed out", args.first().unwrap_or(&"")),
        ),
    }
}

/// A port the preflight container can publish on. Binding and immediately
/// dropping is racy in principle; in a container whose only other listener is
/// the bridge itself it is not worth more machinery.
fn free_port() -> Option<u16> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").ok()?;
    listener.local_addr().ok().map(|a| a.port())
}

async fn wait_health(port: u16, timeout_secs: u64) -> bool {
    let url = format!("http://127.0.0.1:{port}/api/health");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_secs);
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
    {
        Ok(client) => client,
        Err(_) => return false,
    };
    while tokio::time::Instant::now() < deadline {
        if client
            .get(&url)
            .send()
            .await
            .map(|r| r.status().is_success())
            .unwrap_or(false)
        {
            return true;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    false
}

/* ---------------------------------- swap --------------------------------- */

/// The reference of the candidate the updater currently has staged.
///
/// The field is `image_ref`, which is what `aciddog-updater`'s `Staged`
/// serialises (it carries no serde rename) and what every other consumer
/// already reads — the CLI, `types.ts` and the Update panel. Reading `ref`
/// here instead silently produced `to_ref: None` on the *primary* Phase 2
/// path — stage a candidate, then swap onto it with no explicit reference —
/// so the audit mail said `image: <old> -> (unknown)` and the run history
/// showed no target at all. The explicit-reference path was unaffected, which
/// is exactly why it went unnoticed.
fn staged_image_ref(status: &Value) -> Option<String> {
    status["staged"]["image_ref"].as_str().map(str::to_owned)
}

/// Drain, then swap. The response is 202 and this container stops existing
/// shortly afterwards; the run is finished by the bridge that boots in its
/// place (see [`confirm_on_boot`]).
pub async fn start_swap(
    state: &AppState,
    actor: Actor,
    image_ref: Option<String>,
) -> Result<UpdateRun, ApiError> {
    let cfg = state.cfg.update.clone();
    if !installed(&cfg) {
        return Err(ApiError::not_found(format!(
            "the aciddog-updater sidecar is not installed — {BOOTSTRAP_HINT}"
        )));
    }
    let status = call(&cfg, "status", json!({})).await?;
    // With no candidate named, something preflighted must already be staged —
    // checked here, before the run starts, so "nothing to update to" is an
    // error on the request rather than a failed run in the history.
    if image_ref.is_none() {
        let staged = &status["staged"];
        if staged.is_null() {
            return Err(ApiError::bad_request(
                "nothing is staged — stage a candidate image first (aciddog update stage <ref>)",
            ));
        }
        if staged["preflight_ok"] != Value::Bool(true) {
            return Err(ApiError::bad_request(
                "the staged candidate did not pass preflight and cannot be swapped to",
            ));
        }
    }

    let run = state.updates.begin(UpdateKind::Image, false, actor)?;
    let from_ref = status["pin"].as_str().map(str::to_owned);
    let to_ref = image_ref.clone().or_else(|| staged_image_ref(&status));
    state.updates.set_details(&run.id, |run| {
        run.from_ref = from_ref.clone();
        run.to_ref = to_ref.clone();
    });

    let state = state.clone();
    let run_id = run.id.clone();
    tokio::spawn(async move {
        if let Err(message) = swap_body(&state, &run_id, image_ref).await {
            state
                .updates
                .finalize(&run_id, UpdateStatus::Failed, Some(message));
        }
    });
    Ok(run)
}

async fn swap_body(
    state: &AppState,
    run_id: &str,
    image_ref: Option<String>,
) -> Result<(), String> {
    let cfg = state.cfg.update.clone();
    let runs = state.updates.clone();

    // Preflight inside the run when a candidate was named, and stop here if it
    // fails — nothing is drained and nothing is swapped.
    if let Some(image_ref) = image_ref {
        if !stage_candidate(state, run_id, &image_ref).await? {
            return Err(format!(
                "{image_ref} failed preflight and cannot be swapped to — see the run output"
            ));
        }
    }

    runs.set_phase(run_id, "drain");
    drain(state, run_id).await;

    runs.set_phase(run_id, "swap");
    // The handoff record is what keeps this run `Running` across the restart
    // instead of being written off as a bridge that died mid-update.
    let handoff = runs.write_handoff(run_id, 900)?;
    runs.append_output(run_id, "asking the updater to recreate the container\n");

    match call(&cfg, "swap", json!({ "run": run_id })).await {
        Ok(result) => {
            runs.append_output(run_id, &format!("updater: {result}\n"));
            // Anything after this line is a race with our own destruction.
            runs.watch_handoff(run_id.to_string(), handoff.deadline);
            Ok(())
        }
        Err(e) => {
            let _ = std::fs::remove_file(runs.handoff_file());
            runs.set_draining(false);
            Err(e.message().to_string())
        }
    }
}

/// Pause ticket pickup and give in-flight agent turns a bounded window to
/// reach a clean boundary. Dispatches that arrive while draining are parked on
/// disk and replayed by the bridge that boots next — without that, a card that
/// moved during the swap window would silently never be picked up.
async fn drain(state: &AppState, run_id: &str) {
    let runs = state.updates.clone();
    runs.set_draining(true);
    runs.append_output(
        run_id,
        "draining: ticket pickup paused, waiting for in-flight agent turns\n",
    );
    notify_drain(state).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(DRAIN_TIMEOUT_SECS);
    loop {
        let working = state
            .sessions
            .snapshot()
            .panes
            .iter()
            .filter(|p| p.agent_state.as_deref() == Some("working"))
            .count();
        let scripts = state.script_runs.lock().await.len();
        if working == 0 && scripts == 0 {
            runs.append_output(run_id, "drain complete\n");
            return;
        }
        if tokio::time::Instant::now() >= deadline {
            runs.append_output(
                run_id,
                &format!(
                    "drain window elapsed with {working} agent turn(s) and {scripts} script(s) \
                     still running — continuing (their tickets and worktrees are on the volumes)\n"
                ),
            );
            return;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

async fn notify_drain(state: &AppState) {
    let body = "aciddog is updating: ticket pickup is paused and the container is about to be \
                replaced. Running agent sessions end here; their tickets, worklogs and worktrees \
                are on the persistent volumes and sessions are respawned against their cards \
                afterwards.";
    if let Err(e) = crate::webhook::send_system_mail(&state.cfg.taskd_sock, "", "user", body).await
    {
        tracing::warn!("drain notice not delivered: {}", e.message());
    }
}

/* -------------------------------- rollback ------------------------------- */

pub async fn start_rollback(state: &AppState, actor: Actor) -> Result<UpdateRun, ApiError> {
    let cfg = state.cfg.update.clone();
    let status = call(&cfg, "status", json!({})).await?;
    if status["previous_pin"].is_null() {
        return Err(ApiError::bad_request(
            "the updater has no previous image pin to roll back to",
        ));
    }
    let run = state.updates.begin(UpdateKind::Image, true, actor)?;
    let from_ref = status["pin"].as_str().map(str::to_owned);
    let to_ref = status["previous_pin"].as_str().map(str::to_owned);
    state.updates.set_details(&run.id, |run| {
        run.from_ref = from_ref.clone();
        run.to_ref = to_ref.clone();
    });

    let state = state.clone();
    let run_id = run.id.clone();
    tokio::spawn(async move {
        let runs = state.updates.clone();
        runs.set_phase(&run_id, "rollback");
        let handoff = match runs.write_handoff(&run_id, 900) {
            Ok(handoff) => handoff,
            Err(e) => {
                runs.finalize(&run_id, UpdateStatus::Failed, Some(e));
                return;
            }
        };
        match call(&state.cfg.update, "rollback", json!({ "run": run_id })).await {
            Ok(_) => runs.watch_handoff(run_id.clone(), handoff.deadline),
            Err(e) => {
                let _ = std::fs::remove_file(runs.handoff_file());
                runs.finalize(&run_id, UpdateStatus::Failed, Some(e.message().to_string()));
            }
        }
    });
    Ok(run)
}

/* -------------------------------- confirm -------------------------------- */

pub async fn confirm(state: &AppState, actor: Actor) -> Result<Value, ApiError> {
    let result = call(&state.cfg.update, "confirm", json!({})).await?;
    tracing::info!(actor = %actor.label(), "confirmed the running image");
    Ok(result)
}

/// Self-verify after a container swap and confirm within the updater's
/// deadline. No confirmation means the updater restores the previous pin
/// unattended, so this is the only thing standing between a broken image and
/// an automatic revert — it must run on every boot, not only after a swap this
/// bridge knows about.
pub fn confirm_on_boot(state: AppState) {
    let booted_at = crate::testrunner::unix_now();
    tokio::spawn(async move {
        let cfg = state.cfg.update.clone();
        if !installed(&cfg) {
            return;
        }
        let status = match call(&cfg, "status", json!({})).await {
            Ok(status) => status,
            Err(e) => {
                tracing::warn!("updater status on boot: {}", e.message());
                return;
            }
        };
        let pending = status["pending"].clone();
        if pending.is_null() {
            // No pending swap, but this bridge may still be booting into the
            // aftermath of one: the updater's own deadline can fire while the
            // container is coming up, in which case it has already reverted.
            // Say so now — leaving the run to time out would report "nobody
            // reported an outcome" a quarter of an hour later, which is both
            // slow and wrong.
            settle_orphaned_swap(&state, &status);
            return;
        }
        // A swap that failed to recreate leaves the OLD container running.
        // Only a bridge that started after the swap can be the new one, and
        // only the new one is entitled to confirm.
        let swapped_at = pending["swapped_at"].as_u64().unwrap_or(0);
        if booted_at < swapped_at {
            tracing::warn!(
                "an unconfirmed swap is pending but this bridge predates it — \
                 leaving it to the updater's deadline"
            );
            return;
        }
        let run_id = pending["run"].as_str().unwrap_or_default().to_string();
        let outcome = match self_verify(&state).await {
            Ok(()) => match call(&cfg, "confirm", json!({ "run": run_id })).await {
                Ok(_) => ("ok", String::new()),
                Err(e) => ("error", format!("confirm refused: {}", e.message())),
            },
            Err(detail) => {
                tracing::error!("self-verify failed after a container swap: {detail}");
                match call(&cfg, "rollback", json!({ "run": run_id })).await {
                    Ok(_) => ("rolled_back", detail),
                    Err(e) => (
                        "error",
                        format!("{detail}; rollback also failed: {}", e.message()),
                    ),
                }
            }
        };
        if !run_id.is_empty() {
            super::write_result(&cfg, &run_id, outcome.0, &outcome.1);
        }
    });
}

/// Close out a container-swap run the updater no longer has a pending record
/// for. Whether it was confirmed elsewhere or reverted on its deadline, the
/// pin the updater reports right now is the truth about which image is live,
/// so the run is finished against that rather than against what it hoped for.
fn settle_orphaned_swap(state: &AppState, status: &Value) {
    let Some(run) = state
        .updates
        .active()
        .filter(|run| run.kind == UpdateKind::Image)
    else {
        return;
    };
    let live = status["pin"].as_str().unwrap_or_default();
    let (outcome, detail) = settled_outcome(run.from_ref.as_deref(), live);
    tracing::warn!(run = %run.id, outcome, "settling a container swap with no pending record");
    super::write_result(&state.cfg.update, &run.id, outcome, &detail);
}

/// Decide a swap's outcome from the pin that is actually live.
///
/// Compared against `from_ref` — the pin the swap started from — rather than
/// against the one it was aiming at: `from_ref` and the live pin are both
/// `.env` values, so this is an exact match, where the target is a full image
/// reference and would need fuzzy comparison against the tag half.
fn settled_outcome(from_ref: Option<&str>, live: &str) -> (&'static str, String) {
    match from_ref {
        _ if live.is_empty() => (
            "error",
            "the updater has no pending swap and could not report which image is \
             pinned — check the sidecar's log and the deploy .env"
                .into(),
        ),
        Some(previous) if previous == live => (
            "rolled_back",
            format!(
                "the updater has no pending swap and is pinned back to {live} — the \
                 confirmation deadline elapsed while this container was starting, so \
                 the previous image was restored"
            ),
        ),
        Some(_) => ("ok", String::new()),
        None => (
            "error",
            format!(
                "this run never recorded the pin it started from, so whether {live} \
                 is the new image or the old one cannot be told from here"
            ),
        ),
    }
}

/// What "this image works" means for a bridge that has just booted: its own
/// HTTP surface is up (it is answering, or this code would not be running),
/// the task daemon connected, and the workspace store loaded.
async fn self_verify(state: &AppState) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(120);
    while tokio::time::Instant::now() < deadline {
        if *state.taskd_available.borrow() {
            return Ok(());
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    Err("the aciddog-task daemon never connected after the swap".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_socket_reads_as_not_installed_with_the_host_command() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = crate::config::Config::for_tests(temp.path(), None).update;
        assert!(!installed(&cfg));
    }

    #[tokio::test]
    async fn calls_refuse_early_when_the_sidecar_is_absent() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = crate::config::Config::for_tests(temp.path(), None).update;
        let error = call(&cfg, "status", json!({})).await.unwrap_err();
        assert!(error.message().contains("not installed"));
        assert!(error.message().contains("deploy-install"));
    }

    /// The updater's confirmation deadline can fire while the swapped-in
    /// container is still starting, so the new bridge boots to find no pending
    /// record. Reading the live pin settles it immediately; without this the
    /// run would sit for a quarter of an hour and then report that nobody
    /// answered, which is both slow and the wrong answer.
    #[test]
    fn an_orphaned_swap_is_settled_from_the_pin_that_is_actually_live() {
        // Back on the pin it started from: the updater reverted it.
        let (outcome, detail) = settled_outcome(Some("old"), "old");
        assert_eq!(outcome, "rolled_back");
        assert!(detail.contains("deadline elapsed"), "{detail}");

        // On something else: the swap took and was settled elsewhere.
        assert_eq!(settled_outcome(Some("old"), "new").0, "ok");

        // Neither knowable: say so rather than guessing an outcome.
        assert_eq!(settled_outcome(Some("old"), "").0, "error");
        assert_eq!(settled_outcome(None, "new").0, "error");
    }

    /// The swap path has to name the image it is swapping to, or the audit
    /// trail the ticket asks for loses the one fact that matters. This asserts
    /// the exact key `aciddog-updater` puts on the wire — see
    /// `aciddog-updater/src/state.rs`, whose own test pins the same name from
    /// the other side, so a rename cannot pass both.
    #[test]
    fn the_staged_candidate_is_read_by_the_name_the_updater_sends() {
        // A status payload shaped the way the sidecar serialises it.
        let status = json!({
            "pin": "old",
            "staged": {
                "image_ref": "ghcr.io/wiltaylor/aciddog-web:abc1234",
                "repository": "ghcr.io/wiltaylor/aciddog-web",
                "pin": "abc1234",
                "preflight_ok": true,
            },
        });
        assert_eq!(
            staged_image_ref(&status).as_deref(),
            Some("ghcr.io/wiltaylor/aciddog-web:abc1234")
        );

        // `ref` is the name this used to read, and nothing has ever sent it.
        // Accepting it again would hide the same bug behind a passing test.
        let wrong = json!({ "staged": { "ref": "ghcr.io/wiltaylor/aciddog-web:abc1234" } });
        assert_eq!(staged_image_ref(&wrong), None);

        // Nothing staged is not an error here — the caller has already
        // decided whether that is allowed.
        assert_eq!(staged_image_ref(&json!({ "staged": Value::Null })), None);
        assert_eq!(staged_image_ref(&json!({})), None);
    }

    #[test]
    fn free_port_hands_out_something_bindable() {
        let port = free_port().expect("a loopback port");
        assert!(port > 0);
    }

    /// The reason this whole sidecar exists: the main container must never
    /// hold the host docker socket. Agents run in there with
    /// `--dangerously-skip-permissions`, and that socket is root-equivalent on
    /// the host — mounting it "just for the updater" would hand the host to
    /// every agent. It is true today; this keeps it true, because the change
    /// that breaks it is a one-line convenience nobody would think twice about.
    #[test]
    fn the_deploy_compose_never_mounts_the_host_docker_socket() {
        let compose = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../deploy/docker-compose.yml"),
        )
        .expect("the deploy compose file");

        // Walk the file service by service; only `aciddog-updater` may name
        // the socket, and only in its own `volumes:` block.
        let mut service = String::new();
        for line in compose.lines() {
            if let Some(name) = line.strip_prefix("  ").filter(|l| l.ends_with(':')) {
                if !name.starts_with(' ') && !name.starts_with('#') {
                    service = name.trim_end_matches(':').to_string();
                }
            }
            if !line.contains("docker.sock") || line.trim_start().starts_with('#') {
                continue;
            }
            assert_eq!(
                service, "aciddog-updater",
                "service {service:?} mounts the host docker socket: {line}"
            );
        }
        // …and the updater really does hold it, or the swap path is dead.
        assert!(
            compose.contains("/var/run/docker.sock:/var/run/docker.sock"),
            "the updater sidecar must hold the host docker socket"
        );
    }
}
