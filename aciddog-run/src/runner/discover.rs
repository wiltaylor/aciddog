//! `aciddog-run discover models <harness>` — spawn a throwaway detached
//! session, drive its `/model` picker with a per-harness scrape script, and
//! print the model ids it offers. The session runs the normal `run_host`
//! path (so it briefly appears in `sessions` and leaves a chatlog entry —
//! both harmless and self-cleaning) and is stopped on every exit path.
//!
//! Script resolution mirrors the launch handlers: a user script at
//! `<config>/discover/<harness>.wscript` beats the embedded built-in. The
//! script runs in the automation context (screen/keys/state/re/json) and
//! must export `fn discover() -> Result[List[string], string]` — the typed
//! boundary means no stdout parsing.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use wscript::Vm;

use crate::dirs::Dirs;
use crate::runner::client;
use crate::runner::script::host::{LateHost, RpcHost};
use crate::runner::script::{automation_context, loader, modules};

/// Built-in scrape scripts, embedded at build time. Regexes pinned against
/// the real pickers (claude 2.1.x, codex 0.144.x, copilot 1.0.x, mid-2026).
pub const EMBEDDED: &[(&str, &str)] = &[
    (
        "claude",
        include_str!("../../assets/discover/claude.wscript"),
    ),
    ("codex", include_str!("../../assets/discover/codex.wscript")),
    (
        "copilot",
        include_str!("../../assets/discover/copilot.wscript"),
    ),
];

/// How long the `run --detach` re-exec may take to report ready.
const SPAWN_DEADLINE: Duration = Duration::from_secs(30);

fn user_script_path(dirs: &Dirs, harness: &str) -> PathBuf {
    dirs.config
        .join("discover")
        .join(format!("{harness}.wscript"))
}

fn resolve_script(dirs: &Dirs, harness: &str) -> Result<(String, String)> {
    let user = user_script_path(dirs, harness);
    if user.is_file() {
        let source = std::fs::read_to_string(&user)
            .with_context(|| format!("failed to read {}", user.display()))?;
        return Ok((user.display().to_string(), source));
    }
    if let Some((_, source)) = EMBEDDED.iter().find(|(name, _)| *name == harness) {
        return Ok((format!("<built-in {harness}>"), source.to_string()));
    }
    bail!(
        "model discovery is not supported for harness '{harness}' (built-ins: {}; or provide {})",
        EMBEDDED
            .iter()
            .map(|(n, _)| *n)
            .collect::<Vec<_>>()
            .join(", "),
        user.display(),
    )
}

/// Stop the throwaway session on every exit path, including scrape errors.
struct Teardown {
    dirs: Dirs,
    pid: u32,
}

impl Drop for Teardown {
    fn drop(&mut self) {
        if let Err(e) = client::stop(&self.dirs, Some(self.pid), 10_000) {
            tracing::warn!("failed to stop discovery session {}: {e:#}", self.pid);
        }
    }
}

pub fn models(
    dirs: &Dirs,
    config_path: Option<&Path>,
    harness: &str,
    subscription: Option<&str>,
    json: bool,
) -> Result<i32> {
    let (script_name, source) = resolve_script(dirs, harness)?;

    // Spawn the throwaway session by re-exec'ing ourselves: `run --detach`
    // prints the ready JSON and exits, and inherits every ACIDDOG_RUN_*
    // override. cwd = home keeps the session out of untrusted project dirs.
    let exe = std::env::current_exe().context("cannot resolve own executable")?;
    let mut cmd = std::process::Command::new(exe);
    if let Some(cfg) = config_path {
        cmd.arg("--config").arg(cfg);
    }
    cmd.args(["run", "--detach"]);
    if let Some(name) = subscription {
        cmd.args(["--subscription", name]);
    }
    cmd.arg(harness)
        .current_dir(&dirs.home)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    let child = cmd
        .spawn()
        .context("failed to spawn the discovery session")?;
    let child_pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(child.wait_with_output());
    });
    let out = match rx.recv_timeout(SPAWN_DEADLINE) {
        Ok(out) => out.context("failed to collect the detach spawn")?,
        Err(_) => {
            unsafe { libc::kill(child_pid as libc::pid_t, libc::SIGKILL) };
            bail!(
                "session spawn timed out after {}s",
                SPAWN_DEADLINE.as_secs()
            );
        }
    };
    if !out.status.success() {
        bail!(
            "session spawn failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let ready: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("invalid detach ready JSON")?;
    let pid = ready["pid"]
        .as_u64()
        .context("detach ready JSON missing pid")? as u32;
    let socket = ready["socket"]
        .as_str()
        .context("detach ready JSON missing socket")?
        .to_string();
    let _teardown = Teardown {
        dirs: dirs.clone(),
        pid,
    };

    // Drive the session over its socket with the scrape script.
    let host = LateHost::bound(Arc::new(RpcHost::new(PathBuf::from(socket))));
    let ctx = automation_context(&host);
    let unit = ctx
        .compile(&source)
        .map_err(|e| anyhow!("{}", loader::render_error(&script_name, &source, e)))?;
    if !unit.exports.contains_key("discover") {
        bail!("{script_name} must define `fn discover() -> Result[List[string], string]`");
    }
    modules::allow_blocking();
    let mut vm = Vm::new(&ctx);
    let scraped: Result<Vec<String>, String> = vm
        .call_unit(&unit, "discover", ())
        .map_err(|e| anyhow!("{script_name}: discover() faulted: {e}"))?;
    let models = scraped.map_err(|msg| anyhow!("discovery failed: {msg}"))?;

    if json {
        println!(
            "{}",
            serde_json::json!({ "harness": harness, "models": models })
        );
    } else {
        for m in &models {
            println!("{m}");
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_embedded_discover_scripts_compile_and_export_discover() {
        let ctx = automation_context(&LateHost::new());
        for (name, source) in EMBEDDED {
            match ctx.compile(source) {
                Ok(unit) => assert!(
                    unit.exports.contains_key("discover"),
                    "{name}: missing fn discover()"
                ),
                Err(e) => panic!(
                    "embedded discover script {name} does not compile:\n{}",
                    loader::render_error(name, source, e)
                ),
            }
        }
    }

    #[test]
    fn unknown_harness_is_rejected() {
        let tmp = tempfile::tempdir().unwrap();
        let dirs = Dirs {
            home: tmp.path().to_path_buf(),
            config: tmp.path().join("cfg"),
            runtime: tmp.path().join("rt"),
            cache: tmp.path().join("cache"),
            state: tmp.path().join("state"),
        };
        let err = resolve_script(&dirs, "nonexistent").unwrap_err();
        assert!(err.to_string().contains("not supported"), "{err}");
    }
}
