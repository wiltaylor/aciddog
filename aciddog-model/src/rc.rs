//! Client for the aciddog-remote-control daemon. The model daemon runs
//! hardware probes, compose commands and weight transfers on target machines
//! through remote-control's shell channel, authenticating with its admin
//! token. Adapted from aciddog-env's rc client (per-crate duplication is the
//! workspace convention).

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use aciddog_common::dirs::env_path;

use crate::exec::{ExecOutput, shell_quote};

#[derive(Clone)]
pub struct RemoteControl {
    socket: PathBuf,
    admin_token: String,
}

impl RemoteControl {
    /// Resolve the remote-control socket + admin token, mirroring
    /// remote-control's own dirs defaults, with `ACIDDOG_MODEL_RC_*` overrides.
    pub fn resolve() -> Result<Self> {
        let socket = env_path("ACIDDOG_MODEL_RC_SOCKET")
            .or_else(|| env_path("ACIDDOG_REMOTE_SOCKET"))
            .or_else(|| {
                env_path("XDG_RUNTIME_DIR").map(|r| r.join("aciddog-remote-control/daemon.sock"))
            })
            .context("cannot locate remote-control socket (set ACIDDOG_MODEL_RC_SOCKET)")?;
        let token_file = env_path("ACIDDOG_MODEL_RC_ADMIN_TOKEN_FILE").unwrap_or_else(|| {
            let home = env_path("ACIDDOG_MODEL_RC_HOME_OVERRIDE")
                .or_else(dirs::home_dir)
                .unwrap_or_else(std::env::temp_dir);
            aciddog_common::dirs::xdg_dir("XDG_CONFIG_HOME", &home, ".config")
                .join("aciddog-remote-control/admin.token")
        });
        let admin_token = std::fs::read_to_string(&token_file)
            .with_context(|| format!("read remote-control admin token {}", token_file.display()))?
            .trim()
            .to_string();
        Ok(Self {
            socket,
            admin_token,
        })
    }

    fn raw_call(&self, auth: &str, method: &str, params: Value) -> Result<Value> {
        let stream =
            UnixStream::connect(&self.socket).context("remote-control daemon is not reachable")?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        let mut writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        writeln!(
            writer,
            "{}",
            json!({"id":1,"method":method,"params":params,"auth":auth})
        )?;
        let mut line = String::new();
        reader.read_line(&mut line)?;
        let value: Value = serde_json::from_str(&line)?;
        if let Some(error) = value.get("error") {
            bail!(
                "remote-control {method}: {}",
                error["message"].as_str().unwrap_or("error")
            )
        }
        Ok(value.get("result").cloned().unwrap_or(Value::Null))
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value> {
        self.raw_call(&self.admin_token.clone(), method, params)
    }

    pub fn agent_call(&self, token: &str, method: &str, params: Value) -> Result<Value> {
        self.raw_call(token, method, params)
    }

    /// Self-issue a short-lived capability for one machine.
    pub fn session_issue(&self, machine: &str) -> Result<String> {
        Ok(self.call(
            "session.issue",
            json!({
                "workspace": "aciddog-model",
                "agent": "modeld",
                "grants": [{"machine": machine}],
            }),
        )?["token"]
            .as_str()
            .context("session.issue returned no token")?
            .to_string())
    }

    pub fn session_revoke(&self, token: &str) {
        let _ = self.call("session.revoke", json!({"token": token}));
    }

    /// Run one command on a target machine through remote-control's exec
    /// channel, capturing merged PTY output and the exit code.
    pub fn remote_exec(
        &self,
        machine: &str,
        command: &str,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        use base64::prelude::*;
        let token = self.session_issue(machine)?;
        let shell =
            self.agent_call(&token, "shell.open", json!({"machine": machine}))?["shell"]["id"]
                .as_str()
                .context("shell.open returned no id")?
                .to_string();
        self.agent_call(
            &token,
            "shell.exec",
            json!({"shell": shell, "command": command, "close": true}),
        )?;
        let deadline = std::time::Instant::now() + timeout;
        let mut cursor = 0u64;
        let mut output = String::new();
        let (exit, out) = loop {
            let v = self.agent_call(
                &token,
                "shell.read",
                json!({"shell": shell, "cursor": cursor}),
            )?;
            let data = BASE64_STANDARD.decode(v["data"].as_str().unwrap_or(""))?;
            output.push_str(&String::from_utf8_lossy(&data));
            cursor = v["cursor"].as_u64().unwrap_or(cursor);
            if v["shell"]["exited"].as_bool().unwrap_or(false) {
                break (v["shell"]["exit_code"].as_i64().unwrap_or(1) as i32, output);
            }
            if std::time::Instant::now() >= deadline {
                let _ = self.agent_call(&token, "shell.close", json!({"shell": shell}));
                self.session_revoke(&token);
                bail!("remote command timed out after {timeout:?}")
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        self.session_revoke(&token);
        Ok(ExecOutput {
            exit,
            // PTY output carries terminal escapes (bracketed paste, titles,
            // colors) that break whole-line parsers downstream.
            stdout: crate::exec::strip_ansi(&out),
            stderr: String::new(),
        })
    }
}

/// Host executor that runs commands on a remote-control machine.
pub struct RemoteExec {
    pub rc: RemoteControl,
    pub machine: String,
}

impl crate::exec::HostExec for RemoteExec {
    fn run(
        &self,
        argv: &[String],
        cwd: Option<&std::path::Path>,
        timeout: Duration,
    ) -> Result<ExecOutput> {
        let mut parts = Vec::new();
        if let Some(cwd) = cwd {
            parts.push(format!("cd {} &&", shell_quote(&cwd.display().to_string())));
        }
        parts.extend(argv.iter().map(|a| shell_quote(a)));
        self.rc
            .remote_exec(&self.machine, &parts.join(" "), timeout)
    }
}
