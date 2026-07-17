use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::json;

use super::{ConnectSpec, HostExec, Provider};
use crate::model::{EnvRecord, ResolvedSpec};

const CREATE_TIMEOUT: Duration = Duration::from_secs(120);
const QUICK_TIMEOUT: Duration = Duration::from_secs(30);

pub struct DockerProvider {
    bin: String,
}

impl DockerProvider {
    pub fn new(bin: impl Into<String>) -> Self {
        Self { bin: bin.into() }
    }

    fn container(env: &EnvRecord) -> String {
        format!("aciddog-env-{}", env.id)
    }
}

impl Provider for DockerProvider {
    fn create(
        &self,
        exec: &dyn HostExec,
        env: &EnvRecord,
        spec: &ResolvedSpec,
    ) -> Result<(String, ConnectSpec)> {
        let image = spec
            .image
            .as_deref()
            .context("docker template needs an image")?;
        let name = Self::container(env);
        let mut argv = vec![
            self.bin.clone(),
            "run".into(),
            "-d".into(),
            "--name".into(),
            name.clone(),
            "--label".into(),
            format!("aciddog.env={}", env.id),
        ];
        if let Some(mem) = &spec.memory {
            argv.push("--memory".into());
            argv.push(mem.clone());
        }
        if let Some(cpus) = spec.cpus {
            argv.push("--cpus".into());
            argv.push(cpus.to_string());
        }
        if let Some(net) = &spec.network {
            argv.push("--network".into());
            argv.push(net.clone());
        }
        for mount in &spec.mounts {
            argv.push("-v".into());
            argv.push(mount.clone());
        }
        for kv in &spec.env {
            argv.push("-e".into());
            argv.push(kv.clone());
        }
        if let Some(port) = spec.vnc_port {
            // Publish the VNC port on an ephemeral loopback host port.
            argv.push("-p".into());
            argv.push(format!("127.0.0.1::{port}"));
        }
        argv.push(image.into());
        // Keep the container alive so `docker exec` shells can attach.
        argv.extend(["sleep".into(), "infinity".into()]);

        let out = exec.run(&argv, None, CREATE_TIMEOUT)?;
        let container = out.success_stdout("docker run")?.trim().to_string();
        let provider_ref = if container.is_empty() {
            name.clone()
        } else {
            container
        };

        let vnc = match spec.vnc_port {
            Some(port) => Some(self.published_vnc(exec, &name, port)?),
            None => None,
        };
        let shell = spec.shell.clone().unwrap_or_else(|| "/bin/sh".into());
        let connect = ConnectSpec {
            argv: vec![self.bin.clone(), "exec".into(), "-it".into(), name, shell],
            cwd: None,
            env: vec![],
            vnc,
        };
        Ok((provider_ref, connect))
    }

    fn destroy(&self, exec: &dyn HostExec, env: &EnvRecord) -> Result<()> {
        let name = Self::container(env);
        let out = exec.run(
            &[self.bin.clone(), "rm".into(), "-f".into(), name],
            None,
            QUICK_TIMEOUT,
        )?;
        if !out.ok() && !out.stderr.contains("No such container") {
            bail!("docker rm failed: {}", out.stderr.trim())
        }
        Ok(())
    }

    fn alive(&self, exec: &dyn HostExec, env: &EnvRecord) -> Result<bool> {
        let name = Self::container(env);
        let out = exec.run(
            &[
                self.bin.clone(),
                "inspect".into(),
                "-f".into(),
                "{{.State.Running}}".into(),
                name,
            ],
            None,
            QUICK_TIMEOUT,
        )?;
        Ok(out.ok() && out.stdout.trim() == "true")
    }
}

impl DockerProvider {
    /// Resolve the host-side loopback port docker mapped the VNC port to.
    fn published_vnc(
        &self,
        exec: &dyn HostExec,
        name: &str,
        vnc_port: u16,
    ) -> Result<serde_json::Value> {
        let out = exec.run(
            &[
                self.bin.clone(),
                "port".into(),
                name.into(),
                format!("{vnc_port}/tcp"),
            ],
            None,
            QUICK_TIMEOUT,
        )?;
        let mapping = out.success_stdout("docker port")?;
        // e.g. "0.0.0.0:49153" or "127.0.0.1:49153"; take the first line.
        let hostport = mapping
            .lines()
            .next()
            .and_then(|l| l.rsplit(':').next())
            .and_then(|p| p.trim().parse::<u16>().ok())
            .with_context(|| format!("could not parse docker port output {mapping:?}"))?;
        Ok(json!({"kind": "tcp", "host": "127.0.0.1", "port": hostport}))
    }
}
