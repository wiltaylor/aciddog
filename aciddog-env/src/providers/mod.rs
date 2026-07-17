//! Backend providers (docker, vmlab) and the host-execution abstraction that
//! lets them run either locally or on a remote host through remote-control.

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::Value;

use crate::model::{EnvRecord, ResolvedSpec};

pub mod docker;
pub mod vmlab;

pub struct ExecOutput {
    pub exit: i32,
    pub stdout: String,
    pub stderr: String,
}

impl ExecOutput {
    pub fn ok(&self) -> bool {
        self.exit == 0
    }
    /// stdout on success, else an error carrying the exit code + stderr.
    pub fn success_stdout(&self, what: &str) -> Result<String> {
        if self.ok() {
            Ok(self.stdout.clone())
        } else {
            bail!("{what} failed (exit {}): {}", self.exit, self.stderr.trim())
        }
    }
}

/// Runs provider CLIs. Local runs a subprocess; remote runs through
/// remote-control's exec channel (phase 4).
pub trait HostExec: Send + Sync {
    fn run(&self, argv: &[String], cwd: Option<&Path>, timeout: Duration) -> Result<ExecOutput>;
    fn is_local(&self) -> bool;
}

/// How an agent connects to a ready environment, plus its optional VNC console.
pub struct ConnectSpec {
    pub argv: Vec<String>,
    pub cwd: Option<String>,
    pub env: Vec<(String, String)>,
    pub vnc: Option<Value>,
}

pub trait Provider: Send + Sync {
    /// Create the environment; returns (provider_ref, connect spec).
    fn create(
        &self,
        exec: &dyn HostExec,
        env: &EnvRecord,
        spec: &ResolvedSpec,
    ) -> Result<(String, ConnectSpec)>;
    fn destroy(&self, exec: &dyn HostExec, env: &EnvRecord) -> Result<()>;
    fn alive(&self, exec: &dyn HostExec, env: &EnvRecord) -> Result<bool>;
}

/// Local subprocess host executor.
pub struct LocalExec;

impl HostExec for LocalExec {
    fn run(&self, argv: &[String], cwd: Option<&Path>, timeout: Duration) -> Result<ExecOutput> {
        let (program, args) = argv.split_first().context("empty argv")?;
        let mut cmd = Command::new(program);
        cmd.args(args);
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        run_with_timeout(cmd, timeout)
    }
    fn is_local(&self) -> bool {
        true
    }
}

/// Run a command, killing it if it exceeds `timeout`.
fn run_with_timeout(mut cmd: Command, timeout: Duration) -> Result<ExecOutput> {
    use std::io::Read;
    use std::process::Stdio;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("spawn command")?;
    let mut stdout_pipe = child.stdout.take().unwrap();
    let mut stderr_pipe = child.stderr.take().unwrap();
    let out_handle = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stdout_pipe.read_to_string(&mut s);
        s
    });
    let err_handle = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr_pipe.read_to_string(&mut s);
        s
    });
    let deadline = std::time::Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("command timed out after {:?}", timeout)
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    let stdout = out_handle.join().unwrap_or_default();
    let stderr = err_handle.join().unwrap_or_default();
    Ok(ExecOutput {
        exit: status.code().unwrap_or(-1),
        stdout,
        stderr,
    })
}
