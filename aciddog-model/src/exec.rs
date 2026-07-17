//! Host-execution abstraction: run commands locally or on a remote target
//! through remote-control. Copied from aciddog-env's provider seam (per-crate
//! duplication is the workspace convention for this client).

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};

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
            let detail = if self.stderr.trim().is_empty() {
                self.stdout.trim()
            } else {
                self.stderr.trim()
            };
            bail!("{what} failed (exit {}): {}", self.exit, detail)
        }
    }
}

pub trait HostExec: Send + Sync {
    fn run(&self, argv: &[String], cwd: Option<&Path>, timeout: Duration) -> Result<ExecOutput>;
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

/// Quote a value for a POSIX shell command line.
pub fn shell_quote(value: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_exec_runs_and_times_out() {
        let out = LocalExec
            .run(
                &["sh".into(), "-c".into(), "echo hi".into()],
                None,
                Duration::from_secs(5),
            )
            .unwrap();
        assert!(out.ok());
        assert_eq!(out.stdout.trim(), "hi");
        assert!(
            LocalExec
                .run(
                    &["sleep".into(), "5".into()],
                    None,
                    Duration::from_millis(100)
                )
                .is_err()
        );
    }

    #[test]
    fn shell_quote_escapes() {
        assert_eq!(shell_quote("plain-1.0/x"), "plain-1.0/x");
        assert_eq!(shell_quote("has space"), "'has space'");
        assert_eq!(shell_quote("it's"), "'it'\\''s'");
        assert_eq!(shell_quote(""), "''");
    }
}
