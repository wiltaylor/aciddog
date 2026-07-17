use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde_json::json;

use super::{ConnectSpec, HostExec, Provider};
use crate::model::{EnvRecord, ResolvedSpec};

/// `vmlab up` boots and provisions whole VM labs — allow a long window.
const UP_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const DOWN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const QUICK_TIMEOUT: Duration = Duration::from_secs(60);

pub struct VmlabProvider {
    bin: String,
    /// Copied lab definitions live under `<envs>/<id>/lab`.
    envs_dir: PathBuf,
}

impl VmlabProvider {
    pub fn new(bin: impl Into<String>, envs_dir: PathBuf) -> Self {
        Self {
            bin: bin.into(),
            envs_dir,
        }
    }

    fn work_dir(&self, env: &EnvRecord) -> PathBuf {
        self.envs_dir.join(&env.id).join("lab")
    }
}

impl Provider for VmlabProvider {
    fn create(
        &self,
        exec: &dyn HostExec,
        env: &EnvRecord,
        spec: &ResolvedSpec,
    ) -> Result<(String, ConnectSpec)> {
        if !exec.is_local() {
            // Remote vmlab runs the lab dir already present on the host.
            return self.create_remote(exec, env, spec);
        }
        let lab_dir = spec
            .lab_dir
            .as_deref()
            .context("vmlab template needs a lab_dir")?;
        let work = self.work_dir(env);
        copy_dir(Path::new(lab_dir), &work)
            .with_context(|| format!("copying lab {lab_dir} to {}", work.display()))?;
        let up = exec.run(&[self.bin.clone(), "up".into()], Some(&work), UP_TIMEOUT)?;
        up.success_stdout("vmlab up")?;
        let connect = self.connect_spec(env, spec, &work)?;
        Ok((work.display().to_string(), connect))
    }

    fn destroy(&self, exec: &dyn HostExec, env: &EnvRecord) -> Result<()> {
        let work = match &env.provider_ref {
            Some(dir) => PathBuf::from(dir),
            None => self.work_dir(env),
        };
        if exec.is_local() && !work.exists() {
            return Ok(());
        }
        let out = exec.run(
            &[self.bin.clone(), "destroy".into()],
            Some(&work),
            DOWN_TIMEOUT,
        )?;
        // A lab that never came up may have nothing to destroy.
        if !out.ok() && !out.stderr.to_lowercase().contains("no lab") {
            bail!("vmlab destroy failed: {}", out.stderr.trim())
        }
        if exec.is_local() {
            let _ = std::fs::remove_dir_all(work.parent().unwrap_or(&work));
        }
        Ok(())
    }

    fn alive(&self, exec: &dyn HostExec, env: &EnvRecord) -> Result<bool> {
        let work = match &env.provider_ref {
            Some(dir) => PathBuf::from(dir),
            None => self.work_dir(env),
        };
        if exec.is_local() && !work.exists() {
            return Ok(false);
        }
        let out = exec.run(
            &[self.bin.clone(), "status".into()],
            Some(&work),
            QUICK_TIMEOUT,
        )?;
        Ok(out.ok() && out.stdout.to_lowercase().contains("running"))
    }
}

impl VmlabProvider {
    fn create_remote(
        &self,
        exec: &dyn HostExec,
        env: &EnvRecord,
        spec: &ResolvedSpec,
    ) -> Result<(String, ConnectSpec)> {
        let lab_dir = spec
            .lab_dir
            .as_deref()
            .context("vmlab template needs a lab_dir")?;
        let work = PathBuf::from(lab_dir);
        let up = exec.run(&[self.bin.clone(), "up".into()], Some(&work), UP_TIMEOUT)?;
        up.success_stdout("vmlab up")?;
        let mut connect = self.connect_spec(env, spec, &work)?;
        // VNC endpoints must be reachable from the daemon host; remote
        // labs' sockets are not.
        connect.vnc = None;
        Ok((work.display().to_string(), connect))
    }

    fn connect_spec(
        &self,
        _env: &EnvRecord,
        spec: &ResolvedSpec,
        work: &Path,
    ) -> Result<ConnectSpec> {
        let vm = spec
            .vm
            .as_deref()
            .context("vmlab template needs a vm to connect to")?;
        let shell = spec.shell.clone().unwrap_or_else(|| "/bin/sh".into());
        let vnc = if spec.vnc {
            let lab = lab_name(&work.join("vmlab.wcl"))
                .context("cannot determine lab name for the VNC endpoint")?;
            Some(json!({
                "kind": "unix",
                "path": vnc_socket(&lab, vm).display().to_string(),
            }))
        } else {
            None
        };
        Ok(ConnectSpec {
            argv: vec![
                self.bin.clone(),
                "exec".into(),
                vm.into(),
                "--".into(),
                shell,
            ],
            cwd: Some(work.display().to_string()),
            env: vec![],
            vnc,
        })
    }
}

/// The lab's `vmlab.wcl` declares `lab "<name>" { ... }`; vmlab keys its
/// runtime dirs (and VNC sockets) by that name.
fn lab_name(wcl: &Path) -> Option<String> {
    let text = std::fs::read_to_string(wcl).ok()?;
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("lab ")
            && let Some(open) = rest.find('"')
            && let Some(close) = rest[open + 1..].find('"')
        {
            return Some(rest[open + 1..open + 1 + close].to_string());
        }
    }
    None
}

/// Where vmlab puts a VM's QEMU VNC socket:
/// `$XDG_RUNTIME_DIR/vmlab/labs/<lab>/vms/<vm>/vnc.sock`.
fn vnc_socket(lab: &str, vm: &str) -> PathBuf {
    let base = std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            std::env::temp_dir().join(format!("vmlab-{}", unsafe { libc::getuid() }))
        });
    base.join("vmlab")
        .join("labs")
        .join(lab)
        .join("vms")
        .join(vm)
        .join("vnc.sock")
}

fn copy_dir(src: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dst)?;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let target = dst.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lab_names_parse_from_wcl() {
        let dir = tempfile::tempdir().unwrap();
        let wcl = dir.path().join("vmlab.wcl");
        std::fs::write(
            &wcl,
            "import <vmlab.wcl>\nlab \"demo-lab\" {\n  vm \"box\" {}\n}\n",
        )
        .unwrap();
        assert_eq!(lab_name(&wcl).as_deref(), Some("demo-lab"));
        assert!(vnc_socket("demo-lab", "box").ends_with("vmlab/labs/demo-lab/vms/box/vnc.sock"));
    }
}
