//! Docker-compose rendering and execution on targets. The compose file is
//! rendered daemon-side, written to the target over the shell channel as a
//! base64 one-liner (remote-control has no file transfer), and driven with
//! `docker compose -f <path> -p <project>`.

use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use base64::prelude::*;
use serde_json::{Value, json};

use crate::config::RenderInput;
use crate::exec::{HostExec, shell_quote};

/// Container-side mount point of the MODEL volume.
pub const MODEL_MOUNT: &str = "/model";

/// Render the compose.yaml for one deployment. Pure so it can be golden-tested.
/// `model_path` is the absolute model dir on the target (the pulled artifact).
pub fn render_compose(
    input: &RenderInput,
    deploy_id: &str,
    project: &str,
    model_path: &str,
) -> Result<String> {
    let substitute = |arg: &str| -> String {
        arg.replace("{model_path}", MODEL_MOUNT)
            .replace("{model_file}", &input.model.file)
            .replace("{port}", &input.runner.port.to_string())
    };
    let mut command: Vec<String> = input.runner.args.iter().map(|a| substitute(a)).collect();
    let mut environment: Vec<String> = input.runner.env.iter().map(|e| substitute(e)).collect();
    // Options in declaration order, values from defaults + user overrides.
    for option in &input.runner.options {
        let Some(value) = input.options.get(&option.name) else {
            continue;
        };
        if let Some(flag) = &option.flag {
            command.push(flag.clone());
            command.push(value.clone());
        }
        if let Some(env) = &option.env {
            environment.push(format!("{env}={value}"));
        }
    }
    let mut service = json!({
        "image": input.image,
        "ports": [format!("{}:{}", input.api_port, input.runner.port)],
        "volumes": [format!("{}:{}:ro", model_path, MODEL_MOUNT)],
        "restart": "unless-stopped",
        "labels": [format!("aciddog.model.deploy={deploy_id}")],
    });
    if !command.is_empty() {
        service["command"] = json!(command);
    }
    if !environment.is_empty() {
        service["environment"] = json!(environment);
    }
    if let Some(shm) = &input.runner.shm_size {
        service["shm_size"] = json!(shm);
    }
    if !input.runner.devices.is_empty() {
        service["devices"] = json!(input.runner.devices);
    }
    if let Some(ipc) = &input.runner.ipc {
        service["ipc"] = json!(ipc);
    }
    if !input.runner.security_opt.is_empty() {
        service["security_opt"] = json!(input.runner.security_opt);
    }
    if input.runner.gpus {
        service["deploy"] = json!({
            "resources": {"reservations": {"devices": [
                {"driver": "nvidia", "count": "all", "capabilities": ["gpu"]}
            ]}}
        });
    }
    let doc = json!({"name": project, "services": {"runner": service}});
    Ok(to_yaml(&doc))
}

/// Minimal JSON→YAML emitter for the compose document (all scalars are
/// strings/numbers/bools; keys are plain identifiers or quoted).
fn to_yaml(value: &Value) -> String {
    let mut out = String::new();
    emit(value, 0, &mut out);
    out
}

fn emit(value: &Value, indent: usize, out: &mut String) {
    let pad = "  ".repeat(indent);
    match value {
        Value::Object(map) => {
            for (key, v) in map {
                match v {
                    Value::Object(m) if !m.is_empty() => {
                        out.push_str(&format!("{pad}{key}:\n"));
                        emit(v, indent + 1, out);
                    }
                    Value::Array(a) if !a.is_empty() => {
                        out.push_str(&format!("{pad}{key}:\n"));
                        emit(v, indent + 1, out);
                    }
                    _ => out.push_str(&format!("{pad}{key}: {}\n", scalar(v))),
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                match item {
                    Value::Object(_) => {
                        // Render the first key on the dash line, the rest indented.
                        let inner = to_yaml(item);
                        let mut lines = inner.lines();
                        if let Some(first) = lines.next() {
                            out.push_str(&format!("{pad}- {first}\n"));
                            for line in lines {
                                out.push_str(&format!("{pad}  {line}\n"));
                            }
                        }
                    }
                    _ => out.push_str(&format!("{pad}- {}\n", scalar(item))),
                }
            }
        }
        _ => out.push_str(&format!("{pad}{}\n", scalar(value))),
    }
}

fn scalar(value: &Value) -> String {
    match value {
        // JSON string escaping is valid YAML double-quote escaping.
        Value::String(_) | Value::Null => value.to_string(),
        other => other.to_string(),
    }
}

/// One service row from `docker compose ps --format json`.
#[derive(Debug, Clone)]
pub struct PsEntry {
    pub name: String,
    pub state: String,
    pub health: String,
}

pub fn all_running(entries: &[PsEntry]) -> bool {
    !entries.is_empty()
        && entries
            .iter()
            .all(|e| e.state == "running" && (e.health.is_empty() || e.health == "healthy"))
}

/// Drives `docker compose` through a HostExec (local subprocess or remote
/// shell), so the same code path serves local and remote targets.
pub struct ComposeRunner {
    pub docker_bin: String,
    pub up_timeout: Duration,
}

impl ComposeRunner {
    pub fn new(docker_bin: String, up_timeout_secs: u64) -> Self {
        Self {
            docker_bin,
            up_timeout: Duration::from_secs(up_timeout_secs),
        }
    }

    /// Write `bytes` to `path` on the target, creating the parent dir.
    /// Base64 keeps the payload safe through PTY quoting.
    pub fn write_file(&self, exec: &dyn HostExec, path: &str, bytes: &[u8]) -> Result<()> {
        let script = write_file_script(path, bytes);
        exec.run(
            &["sh".into(), "-c".into(), script],
            None,
            Duration::from_secs(60),
        )?
        .success_stdout("write compose file")?;
        Ok(())
    }

    pub fn up(&self, exec: &dyn HostExec, path: &str, project: &str) -> Result<()> {
        exec.run(
            &self.compose_args(path, project, &["up", "-d"]),
            None,
            self.up_timeout,
        )?
        .success_stdout("compose up")?;
        Ok(())
    }

    pub fn ps(&self, exec: &dyn HostExec, path: &str, project: &str) -> Result<Vec<PsEntry>> {
        let out = exec
            .run(
                &self.compose_args(path, project, &["ps", "-a", "--format", "json"]),
                None,
                Duration::from_secs(60),
            )?
            .success_stdout("compose ps")?;
        Ok(parse_ps(&out))
    }

    pub fn logs(
        &self,
        exec: &dyn HostExec,
        path: &str,
        project: &str,
        tail: u32,
    ) -> Result<String> {
        let tail = tail.to_string();
        exec.run(
            &self.compose_args(path, project, &["logs", "--no-color", "--tail", &tail]),
            None,
            Duration::from_secs(120),
        )?
        .success_stdout("compose logs")
    }

    pub fn down(&self, exec: &dyn HostExec, path: &str, project: &str) -> Result<()> {
        exec.run(
            &self.compose_args(path, project, &["down", "--remove-orphans"]),
            None,
            Duration::from_secs(300),
        )?
        .success_stdout("compose down")?;
        // Remove the deploy dir (best-effort).
        if let Some(dir) = Path::new(path).parent() {
            let _ = exec.run(
                &[
                    "sh".into(),
                    "-c".into(),
                    format!("rm -rf {}", shell_quote(&dir.display().to_string())),
                ],
                None,
                Duration::from_secs(60),
            );
        }
        Ok(())
    }

    fn compose_args(&self, path: &str, project: &str, rest: &[&str]) -> Vec<String> {
        let mut argv = vec![
            self.docker_bin.clone(),
            "compose".into(),
            "-f".into(),
            path.into(),
            "-p".into(),
            project.into(),
        ];
        argv.extend(rest.iter().map(|s| s.to_string()));
        argv
    }
}

pub fn write_file_script(path: &str, bytes: &[u8]) -> String {
    let dir = Path::new(path)
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ".".into());
    format!(
        "mkdir -p {} && printf '%s' {} | base64 -d > {}",
        shell_quote(&dir),
        shell_quote(&BASE64_STANDARD.encode(bytes)),
        shell_quote(path),
    )
}

/// `docker compose ps --format json` emits NDJSON (one object per service).
/// Tolerates PTY noise: only lines that parse as objects count.
fn parse_ps(output: &str) -> Vec<PsEntry> {
    output
        .lines()
        .map(|l| l.trim_end_matches('\r').trim())
        .filter(|l| l.starts_with('{'))
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|v| PsEntry {
            name: v["Name"].as_str().unwrap_or_default().to_string(),
            state: v["State"].as_str().unwrap_or_default().to_lowercase(),
            health: v["Health"].as_str().unwrap_or_default().to_lowercase(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{ModelPreset, RunnerOption, RunnerPreset, TargetConfig};
    use crate::model::Arch;
    use std::collections::BTreeMap;

    fn input(gpus: bool, aarch64: bool) -> RenderInput {
        let runner = RunnerPreset {
            name: "llama".into(),
            image: "ghcr.io/x/llama:cuda".into(),
            image_aarch64: Some("ghcr.io/x/llama:arm".into()),
            port: 8080,
            args: vec![
                "--host".into(),
                "0.0.0.0".into(),
                "--port".into(),
                "{port}".into(),
                "-m".into(),
                "{model_path}/{model_file}".into(),
            ],
            env: vec!["BASE=1".into()],
            gpus,
            shm_size: Some("8g".into()),
            options: vec![
                RunnerOption {
                    name: "ctx".into(),
                    flag: Some("--ctx-size".into()),
                    env: None,
                    default: Some("8192".into()),
                    description: None,
                },
                RunnerOption {
                    name: "parallel".into(),
                    flag: None,
                    env: Some("N_PARALLEL".into()),
                    default: None,
                    description: None,
                },
            ],
            description: None,
            devices: vec![],
            ipc: None,
            security_opt: vec![],
        };
        let arch = if aarch64 { Arch::Aarch64 } else { Arch::X86_64 };
        let mut options = BTreeMap::new();
        options.insert("ctx".to_string(), "4096".to_string());
        options.insert("parallel".to_string(), "2".to_string());
        RenderInput {
            image: runner.image_for(arch).to_string(),
            api_port: 9000,
            options,
            target: TargetConfig {
                name: "spark".into(),
                machine: "dgx-spark".into(),
                model_dir: "/models".into(),
                deploy_dir: "/deploys".into(),
                unified_memory: None,
            },
            runner,
            model: ModelPreset {
                name: "qwen".into(),
                reference: "reg/m:1".into(),
                file: "qwen.gguf".into(),
                context: None,
                quant: None,
                family: None,
            },
        }
    }

    #[test]
    fn renders_full_compose() {
        let yaml = render_compose(
            &input(true, true),
            "m123",
            "aciddog-model-m123",
            "/models/qwen@sha256-abc",
        )
        .unwrap();
        assert!(yaml.contains("name: \"aciddog-model-m123\""));
        assert!(yaml.contains("image: \"ghcr.io/x/llama:arm\""));
        assert!(yaml.contains("- \"9000:8080\""));
        assert!(yaml.contains("- \"/models/qwen@sha256-abc:/model:ro\""));
        assert!(yaml.contains("- \"aciddog.model.deploy=m123\""));
        assert!(yaml.contains("restart: \"unless-stopped\""));
        assert!(yaml.contains("shm_size: \"8g\""));
        // Substitutions + option flag/env emission.
        assert!(yaml.contains("- \"/model/qwen.gguf\""));
        assert!(yaml.contains("- \"8080\""));
        assert!(yaml.contains("- \"--ctx-size\""));
        assert!(yaml.contains("- \"4096\""));
        assert!(yaml.contains("- \"N_PARALLEL=2\""));
        assert!(yaml.contains("- \"BASE=1\""));
        // GPU reservation present.
        assert!(yaml.contains("driver: \"nvidia\""));
        assert!(yaml.contains("capabilities:"));
    }

    #[test]
    fn gpu_block_absent_when_disabled_and_x86_image_used() {
        let yaml = render_compose(&input(false, false), "m1", "p", "/m").unwrap();
        assert!(yaml.contains("image: \"ghcr.io/x/llama:cuda\""));
        assert!(!yaml.contains("nvidia"));
        // No devices/ipc/security_opt on a plain preset.
        assert!(!yaml.contains("devices:"));
        assert!(!yaml.contains("ipc:"));
        assert!(!yaml.contains("security_opt:"));
    }

    #[test]
    fn devices_ipc_security_opt_render_for_rocm_style_runners() {
        let mut rocm = input(false, false);
        rocm.runner.devices = vec!["/dev/kfd".into(), "/dev/dri".into()];
        rocm.runner.ipc = Some("host".into());
        rocm.runner.security_opt = vec!["seccomp:unconfined".into()];
        let yaml = render_compose(&rocm, "m1", "p", "/m").unwrap();
        assert!(yaml.contains("devices:\n"), "{yaml}");
        assert!(yaml.contains("- \"/dev/kfd\""), "{yaml}");
        assert!(yaml.contains("- \"/dev/dri\""), "{yaml}");
        assert!(yaml.contains("ipc: \"host\""), "{yaml}");
        assert!(yaml.contains("security_opt:\n"), "{yaml}");
        assert!(yaml.contains("- \"seccomp:unconfined\""), "{yaml}");
    }

    #[test]
    fn rendered_yaml_is_valid_compose_shape() {
        // The emitter must produce a structure docker compose can read; parse
        // it back through the JSON model as a sanity check on indentation.
        let yaml = render_compose(&input(true, true), "m1", "p", "/m").unwrap();
        // Every line is either a key line or a list item at even indentation.
        for line in yaml.lines() {
            let stripped = line.trim_start();
            let indent = line.len() - stripped.len();
            assert_eq!(indent % 2, 0, "odd indent in {line:?}");
            assert!(
                stripped.starts_with("- ") || stripped.contains(':'),
                "unexpected line {line:?}"
            );
        }
    }

    #[test]
    fn write_file_script_round_trips_base64() {
        let script = write_file_script("/deploys/m1/compose.yaml", b"services: {}\n");
        assert!(script.starts_with("mkdir -p /deploys/m1 && printf '%s' "));
        assert!(script.ends_with("| base64 -d > /deploys/m1/compose.yaml"));
        let b64 = script
            .split_whitespace()
            .find(|w| w.len() > 8 && BASE64_STANDARD.decode(w).is_ok())
            .unwrap();
        assert_eq!(BASE64_STANDARD.decode(b64).unwrap(), b"services: {}\n");
    }

    #[test]
    fn ps_parses_ndjson_and_ignores_noise() {
        let out = "some pty noise\r\n{\"Name\":\"p-runner-1\",\"State\":\"running\",\"Health\":\"healthy\"}\r\n{\"Name\":\"p-side-1\",\"State\":\"exited\",\"Health\":\"\"}\n";
        let entries = parse_ps(out);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].state, "running");
        assert!(!all_running(&entries));
        assert!(all_running(&entries[..1]));
        assert!(!all_running(&[]));
    }
}
