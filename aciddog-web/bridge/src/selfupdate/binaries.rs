//! Phase 1: rebuild aciddog's own binaries and hot-swap them in place.
//!
//! Build (from a clean checkout, never a ticket worktree) → stage → smoke →
//! symlink flip → detached restart of `taskd` + `bridge`. No host changes, no
//! container restart.
//!
//! Two things make this more than `cargo build`:
//!
//! * the SPA is **embedded into the bridge binary** (rust-embed reads
//!   `../dist`), so a bridge rebuild needs a prior `pnpm build`; and
//! * both halves resolve the forge framework through a **sibling checkout by
//!   relative path** pinned in `.forge-rev`, and in the worktree pool that
//!   checkout is shared by every worktree. So the build runs `just forge-sync`
//!   first and `just forge-check` last: if a concurrent build moved forge out
//!   from under this one, that is reported, not silently shipped.

use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::config::UpdateConfig;
use crate::error::ApiError;
use crate::git::{self, Git, Op};
use crate::routes::AppState;
use crate::testrunner::{run_host_process, ExecEnd};

use super::{shell, Actor, UpdateKind, UpdateRun, UpdateRuns, UpdateStatus};

/// The binary set the image ships (`Dockerfile`'s `COPY --from=bridge` block).
/// Built and installed as a unit on purpose: shipping a subset would leave the
/// hot-swapped bridge talking to helpers from a different commit.
const CARGO_TARGETS: &[(&str, &[&str])] = &[
    ("aciddog-bridge", &["aciddog-bridge", "webui"]),
    ("aciddog-run", &["aciddog-run"]),
    ("aciddog-pkg", &["aciddog-pkg"]),
    ("aciddog-subman", &["aciddog-subman"]),
    ("aciddog-task", &["aciddog-task"]),
    ("aciddog-memory", &["aciddog-memory"]),
    ("aciddog-remote-control", &["aciddog-remote-control"]),
    ("aciddog-cli", &["aciddog"]),
];

/// Every binary name a staged set must contain.
fn binary_names() -> Vec<&'static str> {
    CARGO_TARGETS
        .iter()
        .flat_map(|(_, bins)| *bins)
        .copied()
        .collect()
}

/// What an installed set records about itself, next to the binaries.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetManifest {
    /// The run that built it.
    pub run: String,
    pub installed_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit_subject: Option<String>,
    #[serde(default)]
    pub binaries: Vec<String>,
}

fn sets_dir(cfg: &UpdateConfig) -> PathBuf {
    cfg.bin_dir.join("sets")
}

fn current_link(cfg: &UpdateConfig) -> PathBuf {
    cfg.bin_dir.join("current")
}

fn previous_link(cfg: &UpdateConfig) -> PathBuf {
    cfg.bin_dir.join("previous")
}

fn read_manifest(dir: &Path) -> Option<SetManifest> {
    serde_json::from_str(&std::fs::read_to_string(dir.join("set.json")).ok()?).ok()
}

/// Describe one side of the symlink pair for the status route.
fn link_status(link: &Path) -> Value {
    match std::fs::read_link(link) {
        Ok(target) => json!({
            "path": target.display().to_string(),
            "manifest": read_manifest(&target),
        }),
        Err(_) => Value::Null,
    }
}

/// Which binary set is live, and what it was built from. `current: null`
/// means nothing has been hot-swapped and the image's own `/usr/local/bin`
/// binaries are running.
pub fn installed_set(cfg: &UpdateConfig) -> Value {
    json!({
        "bin_dir": cfg.bin_dir.display().to_string(),
        "current": link_status(&current_link(cfg)),
        "previous": link_status(&previous_link(cfg)),
        "helper_installed": cfg.helper_bin.is_file(),
    })
}

/// The source checkout a build would run from, as it stands right now — so
/// the UI can show "up to date"/"1 commit behind" and refuse a dirty tree
/// before anyone starts a 10-minute build.
pub async fn source_status(cfg: &UpdateConfig) -> Value {
    let dir = &cfg.source_dir;
    if !dir.join(".git").exists() {
        return json!({
            "path": dir.display().to_string(),
            "available": false,
            "error": format!(
                "{} is not a git checkout — set ACIDDOG_SELFUPDATE_SOURCE to the \
                 clean aciddog checkout builds should run from",
                dir.display()
            ),
        });
    }
    let head = read(dir, Op::HeadCommit { short: true }).await;
    let subject = read(dir, Op::HeadSubject).await;
    // `symbolic-ref`, not the old `rev-parse --abbrev-ref HEAD`: a detached
    // HEAD now reports `null` rather than the literal string "HEAD", which is
    // the same claim the UI already renders for a checkout with no branch.
    let branch = read(dir, Op::HeadBranch).await;
    // A read that fails shows as clean *here* on purpose: this route is a
    // preview, and previewing "dirty" for a checkout mid-rebase would refuse
    // the button for the wrong reason. The gate is `require_clean`, which
    // refuses rather than guesses (#28).
    let dirty = read(dir, Op::Status)
        .await
        .is_some_and(|out| !out.is_empty());
    json!({
        "path": dir.display().to_string(),
        "available": true,
        "commit": head,
        "commit_subject": subject,
        "branch": branch,
        "dirty": dirty,
        "forge_dir": forge_dir(dir).display().to_string(),
    })
}

/// One advisory read of the source checkout. `None` when git refused or could
/// not answer — the update page must degrade rather than 500 because a
/// checkout is mid-rebase, and a run record would rather say "(unknown)" than
/// abandon a build over a commit subject.
///
/// The runner is [`crate::git`]'s since #28. What this was is the last of the
/// four hand-built `Command`s that module exists to replace, and it was the
/// worst-equipped of them: no `kill_on_drop`, no askpass removal and — the
/// reason it was a ticket — **no deadline at all**. The env guard the old body
/// spelled out is now `git::build`'s, applied to every operation rather than
/// to the ones someone remembered (t-51e53d5a3f64).
async fn read(dir: &Path, op: Op<'_>) -> Option<String> {
    Git::at(dir).run(op).await.ok().map(|done| done.out)
}

/// The checkout probe: the first thing a build does, and the one read it is
/// not allowed to shrug off.
///
/// A dirty tree is refused deliberately — building one produces binaries
/// nobody can reproduce and an audit entry that names a commit the artefacts
/// are not. Since #28 a git that *could not answer* is refused in the same
/// breath and the same words: it used to arrive as "could not read git status
/// in <dir>", which reads as an infrastructure fault rather than as the update
/// declining to build, and with no deadline on the probe it could equally
/// never arrive at all.
///
/// The deadline is a parameter rather than [`git::FAST_TIMEOUT`] taken
/// internally, so the suite can wedge a real git and watch the refusal land
/// without sitting out fifteen seconds for it.
async fn require_clean(source: &Path, timeout: Duration) -> Result<(), String> {
    let status = Git::at(source)
        .timeout(timeout)
        .run(Op::Status)
        .await
        .map_err(|e| refusal(source, e))?;
    if !status.out.is_empty() {
        return Err(format!(
            "{} has uncommitted changes — self-update builds only from a clean \
             checkout:\n{}",
            source.display(),
            status.out
        ));
    }
    Ok(())
}

/// A git that could not report on the checkout, in this module's vocabulary.
///
/// `gitrepo`, `files` and `pkgdraft::repo` each own a `From<git::Failure>` for
/// their own error type; a self-update run's failure is a line of text, so
/// this is that impl's shape without the type. Every classification lands in
/// the message — git's `Access` hint included — because there is no status
/// code here to carry it, and the framing is fixed: the update is **refused**,
/// exactly as it is for a dirty tree. Ambiguity is the thing being removed;
/// an operator reading this has to know the build did not start.
fn refusal(source: &Path, e: git::Failure) -> String {
    let detail = match e {
        git::Failure::Access(m)
        | git::Failure::Refused(m)
        | git::Failure::Timeout(m)
        | git::Failure::Spawn(m) => m,
    };
    format!(
        "refusing to build from {}: git could not report on the checkout, so it \
         cannot be shown to be clean — {detail}",
        source.display()
    )
}

/// The sibling forge checkout, resolved exactly as `scripts/forge-rev.sh`
/// resolves it: `<repo parent>/forge`. Both live layouts (a plain clone with
/// forge beside it, and the worktree pool sharing one `.tree/forge`) fall out
/// of that one rule.
fn forge_dir(source: &Path) -> PathBuf {
    source
        .parent()
        .map(|p| p.join("forge"))
        .unwrap_or_else(|| PathBuf::from("forge"))
}

/* --------------------------------- start --------------------------------- */

/// Start a Phase 1 run. The cheap preconditions are checked synchronously so
/// the caller gets a real error instead of a run that fails ten seconds later.
pub fn start(state: &AppState, actor: Actor) -> Result<UpdateRun, ApiError> {
    let cfg = state.cfg.update.clone();
    if !cfg.source_dir.join(".git").exists() {
        return Err(ApiError::bad_request(format!(
            "no git checkout at {} — set ACIDDOG_SELFUPDATE_SOURCE to the clean \
             aciddog checkout builds should run from",
            cfg.source_dir.display()
        )));
    }
    if !cfg.helper_bin.is_file() {
        return Err(ApiError::bad_request(format!(
            "the restart helper is missing at {} — a binary hot-swap has no safe \
             way back without it (it is shipped by the image)",
            cfg.helper_bin.display()
        )));
    }
    let run = state.updates.begin(UpdateKind::Binaries, false, actor)?;

    let state = state.clone();
    let run_id = run.id.clone();
    tokio::spawn(async move {
        if let Err(message) = build_and_install(&state, &run_id).await {
            state
                .updates
                .finalize(&run_id, UpdateStatus::Failed, Some(message));
        }
    });
    Ok(run)
}

/// Flip back to the previously installed set. Same restart + health-deadline
/// machinery as a forward update, so a rollback that itself fails to come up
/// is caught the same way.
pub fn start_rollback(state: &AppState, actor: Actor) -> Result<UpdateRun, ApiError> {
    let cfg = state.cfg.update.clone();
    let previous = std::fs::read_link(previous_link(&cfg)).map_err(|_| {
        ApiError::bad_request(
            "there is no previous binary set to roll back to (nothing has been \
             hot-swapped, or the last run was itself a rollback)",
        )
    })?;
    if !cfg.helper_bin.is_file() {
        return Err(ApiError::bad_request(format!(
            "the restart helper is missing at {}",
            cfg.helper_bin.display()
        )));
    }
    let run = state.updates.begin(UpdateKind::Binaries, true, actor)?;
    let manifest = read_manifest(&previous);
    state.updates.set_details(&run.id, |run| {
        run.commit = manifest.as_ref().and_then(|m| m.commit.clone());
        run.commit_subject = manifest.as_ref().and_then(|m| m.commit_subject.clone());
    });

    let state = state.clone();
    let run_id = run.id.clone();
    tokio::spawn(async move {
        state.updates.set_phase(&run_id, "install");
        state.updates.append_output(
            &run_id,
            &format!("rolling back to {}\n", previous.display()),
        );
        if let Err(e) = flip_to(&state.cfg.update, &previous) {
            state
                .updates
                .finalize(&run_id, UpdateStatus::Failed, Some(e));
            return;
        }
        if let Err(e) = hand_off(&state, &run_id) {
            state
                .updates
                .finalize(&run_id, UpdateStatus::Failed, Some(e));
        }
    });
    Ok(run)
}

/* ------------------------------- the run body ---------------------------- */

async fn build_and_install(state: &AppState, run_id: &str) -> Result<(), String> {
    let cfg = state.cfg.update.clone();
    let runs = state.updates.clone();
    let source = cfg.source_dir.clone();
    let forge = forge_dir(&source);

    runs.set_phase(run_id, "build");

    // The first step of the run, and a gate rather than a reading: a dirty
    // tree — or a git that cannot say whether the tree is dirty — stops here.
    require_clean(&source, git::FAST_TIMEOUT).await?;
    // Advisory by comparison: these two name the build in the run record and
    // in the audit mail, and neither is worth abandoning a build over.
    let commit = read(&source, Op::HeadCommit { short: false }).await;
    let subject = read(&source, Op::HeadSubject).await;
    runs.set_details(run_id, |run| {
        run.commit = commit.clone();
        run.commit_subject = subject.clone();
    });
    runs.append_output(
        run_id,
        &format!(
            "building {} at {} {}\n",
            source.display(),
            commit.as_deref().unwrap_or("(unknown)"),
            subject.as_deref().unwrap_or("")
        ),
    );

    let steps: Vec<(String, PathBuf, String)> = vec![
        (
            "forge-sync".into(),
            source.clone(),
            "just forge-sync".into(),
        ),
        (
            "forge packages".into(),
            forge.clone(),
            // forge gitignores dist/, so the linked packages must be rebuilt
            // after every sync or the SPA build links against stale output.
            "pnpm install --filter \"./packages/**\" && pnpm --filter \"./packages/**\" run build"
                .into(),
        ),
        (
            "spa".into(),
            source.join("aciddog-web"),
            "pnpm install && pnpm build".into(),
        ),
    ]
    .into_iter()
    .chain(CARGO_TARGETS.iter().map(|(package, bins)| {
        let bins = bins
            .iter()
            .map(|b| format!("--bin {b}"))
            .collect::<Vec<_>>()
            .join(" ");
        (
            format!("cargo {package}"),
            source.clone(),
            format!("cargo build --release -p {package} {bins}"),
        )
    }))
    .chain(std::iter::once((
        // Last, not first: the shared forge checkout can move under a
        // concurrent build, and binaries linked against a forge tree that is
        // no longer the pinned one must not ship silently.
        "forge-check".into(),
        source.clone(),
        "just forge-check".into(),
    )))
    .collect();

    for (label, cwd, command) in steps {
        runs.append_output(run_id, &format!("\n$ ({label}) {command}\n"));
        run_step(&runs, run_id, &cwd, &command, cfg.build_timeout_secs).await?;
    }

    install(state, run_id).await?;
    hand_off(state, run_id)
}

/// Run one build step, streaming its output into the run's buffer.
async fn run_step(
    runs: &UpdateRuns,
    run_id: &str,
    cwd: &Path,
    command: &str,
    timeout_secs: u64,
) -> Result<(), String> {
    if !cwd.is_dir() {
        return Err(format!("{} does not exist", cwd.display()));
    }
    // Kept alive for the whole call: a dropped sender makes `changed()`
    // resolve immediately and would read as an instant cancellation.
    let (_cancel_tx, mut cancel_rx) = tokio::sync::watch::channel(false);
    // `shell` hands back a *sealed* command since #40 — the git-config guard
    // has already decided over its effective set — and since #41 the runner
    // takes that sealed type rather than a builder, so this site never holds
    // one at all: there is no point between the guard and the spawn where a
    // build step could add an environment pair.
    let end = run_host_process(
        shell(cwd, command),
        Duration::from_secs(timeout_secs),
        &mut cancel_rx,
        |chunk| runs.append_output(run_id, chunk),
    )
    .await;
    match end {
        ExecEnd::Exit(Some(0)) => Ok(()),
        ExecEnd::Exit(code) => Err(format!(
            "`{command}` failed with exit code {} — see the run output",
            code.map(|c| c.to_string()).unwrap_or_else(|| "?".into())
        )),
        ExecEnd::Timeout => Err(format!("`{command}` timed out after {timeout_secs}s")),
        ExecEnd::Cancelled => Err(format!("`{command}` was cancelled")),
        ExecEnd::Error(message) => Err(format!("`{command}`: {message}")),
    }
}

/// Stage the freshly built binaries, smoke them, and flip the symlink.
async fn install(state: &AppState, run_id: &str) -> Result<(), String> {
    let cfg = state.cfg.update.clone();
    let runs = state.updates.clone();
    runs.set_phase(run_id, "install");

    let release = cfg.source_dir.join("target/release");
    let set_dir = sets_dir(&cfg).join(run_id);
    // A retried run id can't collide (ids are unique), but a leftover from a
    // crashed install can — start from a clean directory either way.
    let _ = std::fs::remove_dir_all(&set_dir);
    std::fs::create_dir_all(&set_dir).map_err(|e| format!("create {}: {e}", set_dir.display()))?;

    for name in binary_names() {
        let from = release.join(name);
        let to = set_dir.join(name);
        std::fs::copy(&from, &to).map_err(|e| format!("stage {}: {e}", from.display()))?;
        std::fs::set_permissions(&to, std::fs::Permissions::from_mode(0o755))
            .map_err(|e| format!("chmod {}: {e}", to.display()))?;
    }

    // Smoke every binary before any of them is reachable on PATH. A binary
    // that cannot even print its own version is not one to restart onto.
    for name in binary_names() {
        let path = set_dir.join(name);
        smoke(name, &path).await?;
        runs.append_output(run_id, &format!("smoke ok: {name}\n"));
    }

    let run = state.updates.get(run_id);
    let manifest = SetManifest {
        run: run_id.to_string(),
        installed_at: crate::testrunner::unix_now(),
        commit: run.as_ref().and_then(|r| r.commit.clone()),
        commit_subject: run.as_ref().and_then(|r| r.commit_subject.clone()),
        binaries: binary_names().into_iter().map(str::to_owned).collect(),
    };
    std::fs::write(
        set_dir.join("set.json"),
        serde_json::to_string_pretty(&manifest).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("write set manifest: {e}"))?;

    flip_to(&cfg, &set_dir)?;
    runs.append_output(run_id, &format!("installed set {}\n", set_dir.display()));
    prune_sets(&cfg);
    Ok(())
}

/// Check a staged binary before anything is exposed on `PATH`.
///
/// Two levels, because "just run it with `--version`" is wrong for two of the
/// nine:
///
/// * `aciddog-bridge` is a **server**. It has no argument parser at all, so
///   `--version` is ignored and it would start a second bridge — binding the
///   live port, connecting to the task daemon and touching live state. Smoke
///   testing must never do that.
/// * `webui` dispatches on `argv[1]` (`open` / `display`) and exits 2 for
///   anything else, `--version` included.
///
/// So every binary gets a link check (the failure a fresh build actually has:
/// a shared library the new binaries need and the running image lacks), and
/// the seven with a real CLI additionally have to exit 0 for `--version`.
async fn smoke(name: &str, path: &Path) -> Result<(), String> {
    let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    if meta.len() == 0 {
        return Err(format!(
            "{} is empty — nothing was installed",
            path.display()
        ));
    }
    if let Some(missing) = missing_libraries(path).await {
        return Err(format!(
            "{name} was built but cannot load: {missing} — nothing was installed. \
             The build needs a library this image does not ship; that is a container \
             update (kind=image), not a binary hot-swap"
        ));
    }
    if !VERSION_CHECKED.contains(&name) {
        return Ok(());
    }
    let ran = tokio::process::Command::new(path)
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .map(|s| s.success())
        .unwrap_or(false);
    if ran {
        Ok(())
    } else {
        Err(format!(
            "{name} was built but `--version` did not exit 0 — nothing was installed"
        ))
    }
}

/// The binaries whose `--version` is a meaningful liveness check: a clap CLI
/// that parses arguments and exits. Deliberately excludes `aciddog-bridge`
/// (a server with no argument parser) and `webui` (argv dispatch, exits 2 on
/// an unknown verb) — see [`smoke`].
const VERSION_CHECKED: &[&str] = &[
    "aciddog-run",
    "aciddog-pkg",
    "aciddog-subman",
    "aciddog-task",
    "aciddog-memory",
    "aciddog-remote-control",
    "aciddog",
];

/// Shared libraries the dynamic loader cannot resolve, if any. Uses `ldd`,
/// which sets `LD_TRACE_LOADED_OBJECTS` and therefore resolves the binary's
/// dependencies **without running `main`** — safe even for the server. A
/// missing `ldd` degrades to "no complaint" rather than blocking the install.
async fn missing_libraries(path: &Path) -> Option<String> {
    let output = tokio::process::Command::new("ldd")
        .arg(path)
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let missing: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("not found"))
        .map(str::trim)
        .collect();
    (!missing.is_empty()).then(|| missing.join("; "))
}

/// Point `current` at `target`, keeping whatever it pointed at as `previous`.
/// Both writes are rename-over-symlink, so a reader never sees a missing
/// `current` — that directory is on `PATH` for every process in the container.
pub(crate) fn flip_to(cfg: &UpdateConfig, target: &Path) -> Result<(), String> {
    let current = current_link(cfg);
    let previous = previous_link(cfg);
    if let Ok(old) = std::fs::read_link(&current) {
        if old != target {
            symlink_atomic(&previous, &old)?;
        }
    }
    symlink_atomic(&current, target)
}

fn symlink_atomic(link: &Path, target: &Path) -> Result<(), String> {
    let parent = link
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", link.display()))?;
    std::fs::create_dir_all(parent).map_err(|e| format!("create {}: {e}", parent.display()))?;
    let tmp = parent.join(format!(
        ".{}.tmp",
        link.file_name().and_then(|n| n.to_str()).unwrap_or("link")
    ));
    let _ = std::fs::remove_file(&tmp);
    std::os::unix::fs::symlink(target, &tmp)
        .map_err(|e| format!("symlink {} -> {}: {e}", tmp.display(), target.display()))?;
    std::fs::rename(&tmp, link).map_err(|e| format!("rename onto {}: {e}", link.display()))
}

/// Keep the two live sets plus a little history; a set is ~200 MB of release
/// binaries and the home volume is not free.
fn prune_sets(cfg: &UpdateConfig) {
    const KEEP: usize = 3;
    let live: Vec<PathBuf> = [current_link(cfg), previous_link(cfg)]
        .iter()
        .filter_map(|l| std::fs::read_link(l).ok())
        .collect();
    let mut sets: Vec<(std::time::SystemTime, PathBuf)> = match std::fs::read_dir(sets_dir(cfg)) {
        Ok(entries) => entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
            .collect(),
        Err(_) => return,
    };
    sets.sort_by_key(|(modified, _)| std::cmp::Reverse(*modified));
    for (_, path) in sets.into_iter().skip(KEEP) {
        if !live.contains(&path) {
            let _ = std::fs::remove_dir_all(&path);
        }
    }
}

/// Persist the handoff record and exec the detached helper. Everything after
/// this point belongs to a process that is not this one — including, very
/// shortly, the decision to kill this one.
fn hand_off(state: &AppState, run_id: &str) -> Result<(), String> {
    let cfg = state.cfg.update.clone();
    let runs = state.updates.clone();
    runs.set_phase(run_id, "restart");

    // Give the helper room beyond its own health deadline: it may spend a
    // second deadline bringing the previous set back up before reporting.
    let handoff = runs.write_handoff(run_id, cfg.health_deadline_secs * 2 + 60)?;

    let health_url = format!("{}/api/health", state.cfg.self_url);
    runs.append_output(
        run_id,
        &format!(
            "handing off to {} — restarting taskd + bridge, health deadline {}s at {health_url}\n",
            cfg.helper_bin.display(),
            cfg.health_deadline_secs
        ),
    );

    std::process::Command::new(&cfg.helper_bin)
        .arg(run_id)
        .env("ACIDDOG_UPDATE_DIR", &cfg.dir)
        .env("ACIDDOG_UPDATE_BIN_DIR", &cfg.bin_dir)
        .env("ACIDDOG_UPDATE_HEALTH_URL", &health_url)
        .env(
            "ACIDDOG_UPDATE_DEADLINE_SECS",
            cfg.health_deadline_secs.to_string(),
        )
        .env("ACIDDOG_UPDATE_PROGRAMS", "taskd bridge")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        // Its own process group and session: the helper must outlive the
        // bridge it is about to restart, and supervisord kills the bridge's
        // group.
        .process_group(0)
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", cfg.helper_bin.display()))?;

    runs.watch_handoff(run_id.to_string(), handoff.deadline);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg_at(root: &Path) -> UpdateConfig {
        let mut cfg = crate::config::Config::for_tests(root, None).update;
        cfg.bin_dir = root.join("bin");
        cfg
    }

    #[test]
    fn the_binary_set_matches_what_the_image_ships() {
        let names = binary_names();
        for expected in [
            "aciddog-bridge",
            "webui",
            "aciddog-run",
            "aciddog-pkg",
            "aciddog-subman",
            "aciddog-task",
            "aciddog-memory",
            "aciddog-remote-control",
            "aciddog",
        ] {
            assert!(names.contains(&expected), "{expected} is not built");
        }
        assert_eq!(
            names.len(),
            9,
            "the set changed — update the Dockerfile too"
        );
    }

    #[test]
    fn flipping_rotates_current_into_previous_and_back() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = cfg_at(temp.path());
        let a = temp.path().join("sets/a");
        let b = temp.path().join("sets/b");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();

        flip_to(&cfg, &a).unwrap();
        assert_eq!(std::fs::read_link(current_link(&cfg)).unwrap(), a);
        // Nothing was installed before, so there is nothing to roll back to.
        assert!(std::fs::read_link(previous_link(&cfg)).is_err());

        flip_to(&cfg, &b).unwrap();
        assert_eq!(std::fs::read_link(current_link(&cfg)).unwrap(), b);
        assert_eq!(std::fs::read_link(previous_link(&cfg)).unwrap(), a);

        // Rolling back is the same operation, so forward is still possible.
        flip_to(&cfg, &a).unwrap();
        assert_eq!(std::fs::read_link(current_link(&cfg)).unwrap(), a);
        assert_eq!(std::fs::read_link(previous_link(&cfg)).unwrap(), b);
    }

    /// Flipping to the set that is already current must not make `previous`
    /// point at `current` — that would turn a rollback into a no-op.
    #[test]
    fn flipping_to_the_current_set_leaves_previous_alone() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = cfg_at(temp.path());
        let (a, b) = (temp.path().join("a"), temp.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        flip_to(&cfg, &a).unwrap();
        flip_to(&cfg, &b).unwrap();
        flip_to(&cfg, &b).unwrap();
        assert_eq!(std::fs::read_link(previous_link(&cfg)).unwrap(), a);
    }

    #[test]
    fn installed_set_reports_the_manifest_of_the_live_set() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = cfg_at(temp.path());
        let set = sets_dir(&cfg).join("up-1");
        std::fs::create_dir_all(&set).unwrap();
        std::fs::write(
            set.join("set.json"),
            serde_json::to_string(&SetManifest {
                run: "up-1".into(),
                installed_at: 42,
                commit: Some("deadbeef".into()),
                commit_subject: Some("a change".into()),
                binaries: vec!["aciddog-bridge".into()],
            })
            .unwrap(),
        )
        .unwrap();
        flip_to(&cfg, &set).unwrap();

        let status = installed_set(&cfg);
        assert_eq!(status["current"]["manifest"]["commit"], "deadbeef");
        assert_eq!(status["previous"], Value::Null);
    }

    #[test]
    fn prune_keeps_the_live_sets_however_old_they_are() {
        let temp = tempfile::tempdir().unwrap();
        let cfg = cfg_at(temp.path());
        let mut made = Vec::new();
        for i in 0..6 {
            let set = sets_dir(&cfg).join(format!("up-{i}"));
            std::fs::create_dir_all(&set).unwrap();
            made.push(set);
            // Prune orders by mtime, and six directories created in one go
            // share a timestamp closely enough that `read_dir` order would
            // decide the outcome. Space them out so the test asserts the
            // policy rather than the filesystem's iteration order.
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        // Oldest two are the live pair — exactly the case a naive
        // "keep the newest N" prune would delete out from under the flip.
        flip_to(&cfg, &made[0]).unwrap();
        flip_to(&cfg, &made[1]).unwrap();
        prune_sets(&cfg);
        assert!(made[0].is_dir());
        assert!(made[1].is_dir());
        assert!(made[5].is_dir(), "the newest set is always kept");
    }

    /* ----- the checkout probe (#28) ----- */

    /// A real repo in a temp directory — the house fixture, shared with
    /// `git`'s own suite and `files`'. No fake git: what is under test here is
    /// how *git* answers, and a stand-in would only ever answer as written.
    async fn checkout(dir: &Path) {
        crate::git::fixture::repo(dir).await;
    }

    /// The gate itself: clean builds, dirty does not, and the refusal names
    /// what is in the way.
    #[tokio::test]
    async fn a_dirty_checkout_is_refused_and_a_clean_one_is_not() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("src");
        checkout(&source).await;
        require_clean(&source, git::FAST_TIMEOUT).await.unwrap();

        std::fs::write(source.join("readme.md"), "changed\n").unwrap();
        let refused = require_clean(&source, git::FAST_TIMEOUT).await.unwrap_err();
        assert!(refused.contains("uncommitted changes"), "{refused}");
        // Porcelain's own lines ride along: an operator has to see what to
        // commit or clean without opening a shell.
        assert!(refused.contains("readme.md"), "{refused}");
    }

    /// A directory that is not a checkout at all. git exits 128 with nothing
    /// on stdout, which is byte-identical to a clean tree — so this must be a
    /// refusal, never a pass.
    #[tokio::test]
    async fn a_directory_that_is_not_a_checkout_is_refused_not_read_as_clean() {
        let temp = tempfile::tempdir().unwrap();
        let refused = require_clean(temp.path(), git::FAST_TIMEOUT)
            .await
            .unwrap_err();
        assert!(refused.contains("refusing to build"), "{refused}");
        assert!(refused.contains("not a git repository"), "{refused}");
    }

    /// The half the old private runner had no answer for: a git that never
    /// returns. Without a deadline this is an update run parked on its very
    /// first step forever, and the operator's only signal is a phase that
    /// never changes.
    ///
    /// `core.fsmonitor` names a hook git runs during `status` and reads to
    /// EOF, so a sleeping script wedges a **purely local** git — no network,
    /// no server, no fake git. A git that was somehow not wedged returns
    /// `Ok`, and `unwrap_err` fails loudly rather than passing quietly.
    ///
    /// The wedge is written by [`crate::config::testing::write_executable`]
    /// rather than `fs::write` + `set_permissions`: git *execs* it, and a
    /// write handle open in this process for microseconds is inherited by
    /// every child another test's thread spawns in that window, which makes
    /// the exec `ETXTBSY`. #22 measured the mechanism and the fix; that
    /// helper's header carries both.
    #[tokio::test]
    async fn a_wedged_probe_is_refused_on_a_deadline() {
        let temp = tempfile::tempdir().unwrap();
        let source = temp.path().join("src");
        checkout(&source).await;
        let wedge = temp.path().join("wedge.sh");
        crate::config::testing::write_executable(&wedge, "#!/bin/sh\nsleep 30\n");
        crate::git::fixture::sh_git(
            &source,
            &["config", "core.fsmonitor", wedge.to_str().unwrap()],
        )
        .await;

        let started = std::time::Instant::now();
        let refused = require_clean(&source, Duration::from_millis(800))
            .await
            .unwrap_err();
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the probe had no deadline: {refused}"
        );
        // And it reads as the update declining, not as a mystery: refusal
        // first, git's own reason second.
        assert!(refused.contains("refusing to build"), "{refused}");
        assert!(refused.contains("timed out"), "{refused}");
    }

    /// The status route over a real checkout — the shape the update page
    /// renders, including the two reads that changed operation in #28.
    #[tokio::test]
    async fn source_status_reads_a_real_checkout() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_at(temp.path());
        cfg.source_dir = temp.path().join("src");
        checkout(&cfg.source_dir).await;

        let status = source_status(&cfg).await;
        assert_eq!(status["available"], true);
        assert_eq!(status["branch"], "main");
        assert_eq!(status["commit_subject"], "init");
        assert_eq!(status["dirty"], false);
        // Abbreviated, because this one is for a human to read.
        let commit = status["commit"].as_str().unwrap();
        assert!((7..40).contains(&commit.len()), "{commit}");

        std::fs::write(cfg.source_dir.join("readme.md"), "changed\n").unwrap();
        assert_eq!(source_status(&cfg).await["dirty"], true);
    }

    #[tokio::test]
    async fn source_status_reports_a_missing_checkout_instead_of_failing() {
        let temp = tempfile::tempdir().unwrap();
        let mut cfg = cfg_at(temp.path());
        cfg.source_dir = temp.path().join("nope");
        let status = source_status(&cfg).await;
        assert_eq!(status["available"], false);
        assert!(status["error"].as_str().unwrap().contains("not a git"));
    }

    /// The two binaries that must never be executed to test them: running
    /// `aciddog-bridge` starts a second bridge on the live port, and `webui`
    /// exits 2 for any verb it does not recognise — including `--version`.
    /// Both were verified by hand against the real binaries; getting this
    /// wrong fails every install.
    #[test]
    fn only_binaries_with_a_real_cli_are_version_checked() {
        assert!(!VERSION_CHECKED.contains(&"aciddog-bridge"));
        assert!(!VERSION_CHECKED.contains(&"webui"));
        for name in binary_names() {
            if name != "aciddog-bridge" && name != "webui" {
                assert!(
                    VERSION_CHECKED.contains(&name),
                    "{name} is built but never smoke-run"
                );
            }
        }
    }

    #[tokio::test]
    async fn smoke_rejects_an_empty_or_missing_artefact() {
        let temp = tempfile::tempdir().unwrap();
        let missing = temp.path().join("aciddog-task");
        assert!(smoke("aciddog-task", &missing).await.is_err());
        std::fs::write(&missing, b"").unwrap();
        let error = smoke("aciddog-task", &missing).await.unwrap_err();
        assert!(error.contains("empty"), "{error}");
    }

    /// The link check must not execute the binary — that is the whole reason
    /// it exists for the server. A shell script is not a loadable ELF, so
    /// `ldd` reports on it without ever running it.
    ///
    /// This one stays on `fs::write` deliberately: nothing execs it — the
    /// assertion *is* that nothing does — so it has no `ETXTBSY` exposure and
    /// `config::testing::write_executable` would only add noise here.
    #[tokio::test]
    async fn the_link_check_does_not_run_the_binary() {
        let temp = tempfile::tempdir().unwrap();
        let canary = temp.path().join("canary");
        let script = temp.path().join("aciddog-bridge");
        std::fs::write(&script, format!("#!/bin/sh\ntouch {}\n", canary.display())).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let _ = smoke("aciddog-bridge", &script).await;
        assert!(!canary.exists(), "smoke executed a binary it must not run");
    }

    #[test]
    fn forge_is_resolved_as_a_sibling_of_the_checkout() {
        assert_eq!(
            forge_dir(Path::new("/home/overseer/workspaces/aciddog/aciddog")),
            PathBuf::from("/home/overseer/workspaces/aciddog/forge")
        );
        // Worktree pool: every `<repo>/.tree/<ticket>` shares `<repo>/.tree/forge`.
        assert_eq!(
            forge_dir(Path::new("/w/aciddog/.tree/t-1")),
            PathBuf::from("/w/aciddog/.tree/forge")
        );
    }
}
