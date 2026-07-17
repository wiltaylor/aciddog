//! Client for the aciddog-remote-control daemon. The env daemon registers
//! ephemeral environments there as command machines and grants them to the
//! owning agent's live capability. It authenticates with the remote-control
//! admin token; it never handles machine credentials itself.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use aciddog_common::dirs::env_path;

#[derive(Clone)]
pub struct RemoteControl {
    socket: PathBuf,
    admin_token: String,
}

impl RemoteControl {
    /// Resolve the remote-control socket + admin token, mirroring
    /// remote-control's own dirs defaults, with `ACIDDOG_ENV_RC_*` overrides.
    pub fn resolve() -> Result<Self> {
        let socket = env_path("ACIDDOG_ENV_RC_SOCKET")
            .or_else(|| env_path("ACIDDOG_REMOTE_SOCKET"))
            .or_else(|| {
                env_path("XDG_RUNTIME_DIR").map(|r| r.join("aciddog-remote-control/daemon.sock"))
            })
            .context("cannot locate remote-control socket (set ACIDDOG_ENV_RC_SOCKET)")?;
        let token_file = env_path("ACIDDOG_ENV_RC_ADMIN_TOKEN_FILE").unwrap_or_else(|| {
            let home = env_path("ACIDDOG_ENV_RC_HOME_OVERRIDE")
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

    fn call(&self, method: &str, params: Value) -> Result<Value> {
        let stream =
            UnixStream::connect(&self.socket).context("remote-control daemon is not reachable")?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        let mut writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        writeln!(
            writer,
            "{}",
            json!({"id":1,"method":method,"params":params,"auth":self.admin_token})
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

    /// Register (idempotently) a command machine for an environment.
    #[allow(clippy::too_many_arguments)]
    pub fn add_command_machine(
        &self,
        name: &str,
        display: &str,
        argv: &[String],
        cwd: Option<&str>,
        env: &[(String, String)],
        via: Option<&str>,
        vnc: Option<Value>,
        blocked: &[String],
    ) -> Result<()> {
        let mut command = json!({"argv": argv, "env": env});
        if let Some(cwd) = cwd {
            command["cwd"] = json!(cwd);
        }
        if let Some(via) = via {
            command["via"] = json!(via);
        }
        let mut params = json!({
            "name": name,
            "display_name": display,
            "command": command,
            "blocked_commands": blocked,
        });
        if let Some(vnc) = vnc {
            params["vnc"] = vnc;
        }
        self.call("machine.add_command", params)?;
        Ok(())
    }

    pub fn delete_machine(&self, name: &str) -> Result<()> {
        self.call("machine.delete", json!({"machine": name}))?;
        Ok(())
    }

    /// Grant a machine to an agent's live capabilities.
    pub fn session_grant(
        &self,
        workspace: &str,
        agent: &str,
        instance: Option<&str>,
        grant: Value,
    ) -> Result<u32> {
        let result = self.call(
            "session.grant",
            json!({
                "workspace": workspace,
                "agent": agent,
                "instance": instance,
                "grant": grant,
            }),
        )?;
        Ok(result["granted"].as_u64().unwrap_or(0) as u32)
    }

    fn agent_call(&self, token: &str, method: &str, params: Value) -> Result<Value> {
        let stream =
            UnixStream::connect(&self.socket).context("remote-control daemon is not reachable")?;
        stream.set_read_timeout(Some(Duration::from_secs(30)))?;
        let mut writer = stream.try_clone()?;
        let mut reader = BufReader::new(stream);
        writeln!(
            writer,
            "{}",
            json!({"id":1,"method":method,"params":params,"auth":token})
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

    /// Run one command on a remote host machine through remote-control's
    /// exec channel, capturing merged PTY output and the exit code.
    pub fn remote_exec(
        &self,
        host_machine: &str,
        command: &str,
        timeout: Duration,
    ) -> Result<crate::providers::ExecOutput> {
        use base64::prelude::*;
        // Self-issue a short-lived capability for the host machine.
        let token = self.call(
            "session.issue",
            json!({
                "workspace": "aciddog-env",
                "agent": "envd",
                "grants": [{"machine": host_machine}],
            }),
        )?["token"]
            .as_str()
            .context("session.issue returned no token")?
            .to_string();
        let shell =
            self.agent_call(&token, "shell.open", json!({"machine": host_machine}))?["shell"]["id"]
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
                let _ = self.call("session.revoke", json!({"token": token}));
                bail!("remote command timed out after {timeout:?}")
            }
            std::thread::sleep(Duration::from_millis(200));
        };
        let _ = self.call("session.revoke", json!({"token": token}));
        Ok(crate::providers::ExecOutput {
            exit,
            stdout: out,
            stderr: String::new(),
        })
    }
}

/// Host executor that runs provider CLIs on a remote-control machine.
pub struct RemoteExec {
    pub rc: RemoteControl,
    pub machine: String,
}

impl crate::providers::HostExec for RemoteExec {
    fn run(
        &self,
        argv: &[String],
        cwd: Option<&std::path::Path>,
        timeout: Duration,
    ) -> Result<crate::providers::ExecOutput> {
        let mut parts = Vec::new();
        if let Some(cwd) = cwd {
            parts.push(format!("cd {} &&", shell_quote(&cwd.display().to_string())));
        }
        parts.extend(argv.iter().map(|a| shell_quote(a)));
        self.rc
            .remote_exec(&self.machine, &parts.join(" "), timeout)
    }
    fn is_local(&self) -> bool {
        false
    }
}

fn shell_quote(value: &str) -> String {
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
