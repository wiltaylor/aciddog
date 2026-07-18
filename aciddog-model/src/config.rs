//! Admin configuration for the model daemon, loaded from WCL.
//!
//! ```wcl
//! models {
//!   docker_bin = "docker"
//!   compose_timeout_secs = 600
//!   health_interval_secs = 60
//!
//!   target "spark" {
//!     machine    = "dgx-spark"                       # remote-control machine ("local" for dev)
//!     model_dir  = "/var/lib/aciddog/models"         # MODEL volume root on the target
//!     deploy_dir = "/var/lib/aciddog/model-runner"   # compose project dirs on the target
//!     unified_memory = true                          # optional probe override
//!   }
//!
//!   runner "llama-server" {
//!     image         = "ghcr.io/ggml-org/llama.cpp:server-cuda"
//!     image_aarch64 = "ghcr.io/ggml-org/llama.cpp:server"     # optional per-arch override
//!     port  = 8080
//!     args  = ["--host", "0.0.0.0", "--port", "8080", "-m", "{model_path}/{model_file}"]
//!     env   = ["LLAMA_ARG_N_PARALLEL=2"]
//!     gpus  = true
//!     shm_size = "16g"
//!     option "ctx" { flag = "--ctx-size"     default = "8192" }
//!     option "ngl" { flag = "--n-gpu-layers" default = "999" }
//!     option "temp" { flag = "--temp" }   # no default: only emitted when set
//!   }
//!
//!   model "qwen3-32b-q4" {
//!     reference = "registry.example.com/aciddog/qwen3:32b-q4"
//!     file      = "qwen3-32b-q4.gguf"
//!     context   = 32768
//!     quant     = "Q4_K_M"
//!     family    = "qwen3"
//!   }
//! }
//! ```

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use aciddog_common::wcl::{value_as_bool, value_as_string, value_as_u64};
use anyhow::{Context, Result, bail};
use wcl_lang::{Block, Document, Value};

use crate::model::Arch;

#[derive(Debug, Clone)]
pub struct Config {
    pub docker_bin: String,
    pub compose_timeout_secs: u64,
    pub health_interval_secs: u64,
    pub targets: HashMap<String, TargetConfig>,
    pub runners: HashMap<String, RunnerPreset>,
    pub models: HashMap<String, ModelPreset>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            docker_bin: "docker".into(),
            compose_timeout_secs: 600,
            health_interval_secs: 60,
            targets: HashMap::new(),
            runners: HashMap::new(),
            models: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct TargetConfig {
    pub name: String,
    pub machine: String,
    pub model_dir: String,
    pub deploy_dir: String,
    /// Manual override of the probe's unified-memory heuristic.
    pub unified_memory: Option<bool>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RunnerOption {
    pub name: String,
    /// Command-line flag the value is appended after (e.g. "--ctx-size").
    pub flag: Option<String>,
    /// Environment variable the value is set as (alternative to flag).
    pub env: Option<String>,
    /// Default value; None means the option is only emitted when the user sets it.
    pub default: Option<String>,
    /// Human-readable hint shown in the UI (runner manifests carry these).
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RunnerPreset {
    pub name: String,
    pub image: String,
    pub image_aarch64: Option<String>,
    /// Container-side port of the OpenAI-compatible API.
    pub port: u16,
    pub args: Vec<String>,
    pub env: Vec<String>,
    pub gpus: bool,
    pub shm_size: Option<String>,
    pub options: Vec<RunnerOption>,
    /// Human-readable summary (from the image's runner manifest).
    #[serde(default)]
    pub description: Option<String>,
    /// Host devices passed through (ROCm runners: /dev/kfd, /dev/dri).
    #[serde(default)]
    pub devices: Vec<String>,
    /// Compose `ipc:` mode (e.g. "host").
    #[serde(default)]
    pub ipc: Option<String>,
    /// Compose `security_opt:` entries (e.g. "seccomp:unconfined").
    #[serde(default)]
    pub security_opt: Vec<String>,
}

impl RunnerPreset {
    pub fn image_for(&self, arch: Arch) -> &str {
        match arch {
            Arch::Aarch64 => self.image_aarch64.as_deref().unwrap_or(&self.image),
            Arch::X86_64 => &self.image,
        }
    }
}

/// A runner image's self-describing manifest, read from its
/// `dev.aciddog.runner` label (schema 1). Supersets the `RunnerPreset` field
/// names so callers can feed it straight into `runner.save`.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct RunnerManifest {
    pub schema: u64,
    pub name: Option<String>,
    pub description: Option<String>,
    /// Container-side port of the OpenAI-compatible API.
    pub port: u16,
    pub args: Vec<String>,
    #[serde(default)]
    pub env: Vec<String>,
    #[serde(default)]
    pub gpus: bool,
    pub shm_size: Option<String>,
    #[serde(default)]
    pub devices: Vec<String>,
    pub ipc: Option<String>,
    #[serde(default)]
    pub security_opt: Vec<String>,
    #[serde(default)]
    pub options: Vec<RunnerOption>,
    /// "file" | "directory" — informational (what /model holds).
    pub model_input: Option<String>,
    #[serde(default)]
    pub model_formats: Vec<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ModelPreset {
    pub name: String,
    /// OCI reference of the weight artifact.
    pub reference: String,
    /// Entry file within the pulled artifact ({model_file} in runner args).
    pub file: String,
    pub context: Option<u64>,
    pub quant: Option<String>,
    pub family: Option<String>,
}

/// The fully validated inputs for one deployment render.
#[derive(Debug, Clone)]
pub struct RenderInput {
    pub target: TargetConfig,
    pub runner: RunnerPreset,
    pub model: ModelPreset,
    /// Runner image selected for the target's arch.
    pub image: String,
    /// option name → value (defaults merged with user overrides).
    pub options: BTreeMap<String, String>,
    /// Host port on the target for the OpenAI API.
    pub api_port: u16,
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        if !path.exists() {
            return Ok(Config::default());
        }
        let doc = Document::from_file(path)
            .map_err(|e| anyhow::anyhow!("{e:?}"))
            .with_context(|| format!("failed to parse config {}", path.display()))?;
        Config::from_document(&doc)
    }

    fn from_document(doc: &Document) -> Result<Config> {
        let mut cfg = Config::default();
        let Some(models) = doc.get("models") else {
            return Ok(cfg);
        };
        if let Some(v) = models.child("docker_bin").and_then(|r| r.value().ok())
            && let Some(s) = value_as_string(&v)
        {
            cfg.docker_bin = s;
        }
        for (key, slot) in [
            ("compose_timeout_secs", &mut cfg.compose_timeout_secs),
            ("health_interval_secs", &mut cfg.health_interval_secs),
        ] {
            if let Some(v) = models.child(key).and_then(|r| r.value().ok())
                && let Some(n) = value_as_u64(&v)
            {
                *slot = n;
            }
        }
        let Some(block) = models.as_block() else {
            return Ok(cfg);
        };
        for sub in block.blocks() {
            match sub.kind() {
                "target" => {
                    let Some(name) = label(&sub) else { continue };
                    let mut t = TargetConfig {
                        name: name.clone(),
                        machine: name.clone(),
                        model_dir: "/var/lib/aciddog/models".into(),
                        deploy_dir: "/var/lib/aciddog/model-runner".into(),
                        unified_memory: None,
                    };
                    for f in sub.fields() {
                        let Ok(v) = f.value() else { continue };
                        match f.name() {
                            "machine" => {
                                if let Some(s) = value_as_string(v) {
                                    t.machine = s;
                                }
                            }
                            "model_dir" => {
                                if let Some(s) = value_as_string(v) {
                                    t.model_dir = s;
                                }
                            }
                            "deploy_dir" => {
                                if let Some(s) = value_as_string(v) {
                                    t.deploy_dir = s;
                                }
                            }
                            "unified_memory" => t.unified_memory = value_as_bool(v),
                            _ => {}
                        }
                    }
                    cfg.targets.insert(name, t);
                }
                "runner" => {
                    let Some(name) = label(&sub) else { continue };
                    let mut r = RunnerPreset {
                        name: name.clone(),
                        image: String::new(),
                        image_aarch64: None,
                        port: 8080,
                        args: vec![],
                        env: vec![],
                        gpus: false,
                        shm_size: None,
                        options: vec![],
                        description: None,
                        devices: vec![],
                        ipc: None,
                        security_opt: vec![],
                    };
                    for f in sub.fields() {
                        let Ok(v) = f.value() else { continue };
                        match f.name() {
                            "image" => {
                                if let Some(s) = value_as_string(v) {
                                    r.image = s;
                                }
                            }
                            "image_aarch64" => r.image_aarch64 = value_as_string(v),
                            "port" => {
                                if let Some(n) = value_as_u64(v) {
                                    r.port = n as u16;
                                }
                            }
                            "args" => r.args = value_as_list(v),
                            "env" => r.env = value_as_list(v),
                            "gpus" => r.gpus = value_as_bool(v).unwrap_or(false),
                            "shm_size" => r.shm_size = value_as_string(v),
                            "description" => r.description = value_as_string(v),
                            "devices" => r.devices = value_as_list(v),
                            "ipc" => r.ipc = value_as_string(v),
                            "security_opt" => r.security_opt = value_as_list(v),
                            _ => {}
                        }
                    }
                    for opt in sub.blocks() {
                        if opt.kind() != "option" {
                            continue;
                        }
                        let Some(opt_name) = label(&opt) else {
                            continue;
                        };
                        let mut o = RunnerOption {
                            name: opt_name,
                            flag: None,
                            env: None,
                            default: None,
                            description: None,
                        };
                        for f in opt.fields() {
                            let Ok(v) = f.value() else { continue };
                            match f.name() {
                                "flag" => o.flag = value_as_string(v),
                                "env" => o.env = value_as_string(v),
                                "default" => o.default = value_as_string(v),
                                "description" => o.description = value_as_string(v),
                                _ => {}
                            }
                        }
                        r.options.push(o);
                    }
                    cfg.runners.insert(name, r);
                }
                "model" => {
                    let Some(name) = label(&sub) else { continue };
                    let mut m = ModelPreset {
                        name: name.clone(),
                        reference: String::new(),
                        file: String::new(),
                        context: None,
                        quant: None,
                        family: None,
                    };
                    for f in sub.fields() {
                        let Ok(v) = f.value() else { continue };
                        match f.name() {
                            "reference" => {
                                if let Some(s) = value_as_string(v) {
                                    m.reference = s;
                                }
                            }
                            "file" => {
                                if let Some(s) = value_as_string(v) {
                                    m.file = s;
                                }
                            }
                            "context" => m.context = value_as_u64(v),
                            "quant" => m.quant = value_as_string(v),
                            "family" => m.family = value_as_string(v),
                            _ => {}
                        }
                    }
                    cfg.models.insert(name, m);
                }
                _ => {}
            }
        }
        Ok(cfg)
    }

    /// Validate a deployment request and merge runner defaults with user
    /// overrides. `arch` is the target's probed arch (None until probed).
    pub fn resolve_deploy(
        &self,
        target: TargetConfig,
        model: &str,
        runner: &str,
        overrides: &serde_json::Value,
        port: Option<u16>,
        arch: Option<Arch>,
    ) -> Result<RenderInput> {
        let model = self
            .models
            .get(model)
            .with_context(|| format!("unknown model {model:?}"))?
            .clone();
        let runner = self
            .runners
            .get(runner)
            .with_context(|| format!("unknown runner {runner:?}"))?
            .clone();
        if runner.image.is_empty() {
            bail!("runner {:?} has no image", runner.name)
        }
        if model.reference.is_empty() {
            bail!("model {:?} has no OCI reference", model.name)
        }
        let image = match arch {
            Some(arch) => runner.image_for(arch).to_string(),
            None => {
                if runner.image_aarch64.is_some() {
                    bail!(
                        "target {:?} has no probed architecture but runner {:?} is arch-specific; probe the target first",
                        target.name,
                        runner.name
                    )
                }
                runner.image.clone()
            }
        };
        let mut options: BTreeMap<String, String> = runner
            .options
            .iter()
            .filter_map(|o| o.default.clone().map(|d| (o.name.clone(), d)))
            .collect();
        if let Some(map) = overrides.as_object() {
            for (key, value) in map {
                if !runner.options.iter().any(|o| &o.name == key) {
                    bail!("unknown option {key:?} for runner {:?}", runner.name)
                }
                let value = match value {
                    serde_json::Value::String(s) => s.clone(),
                    serde_json::Value::Number(n) => n.to_string(),
                    serde_json::Value::Bool(b) => b.to_string(),
                    _ => bail!("option {key:?} must be a scalar"),
                };
                options.insert(key.clone(), value);
            }
        } else if !overrides.is_null() {
            bail!("options must be an object")
        }
        let api_port = port.unwrap_or(runner.port);
        Ok(RenderInput {
            image,
            api_port,
            options,
            target,
            runner,
            model,
        })
    }
}

fn label(node: &Block<'_>) -> Option<String> {
    node.labels()
        .ok()
        .and_then(|ls| ls.into_iter().next())
        .and_then(|v| value_as_string(&v))
}

fn value_as_list(v: &Value) -> Vec<String> {
    match v {
        Value::List(items) => items.iter().filter_map(value_as_string).collect(),
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    fn parse(src: &str) -> Config {
        let mut f = tempfile::NamedTempFile::with_suffix(".wcl").unwrap();
        f.write_all(src.as_bytes()).unwrap();
        Config::load(f.path()).unwrap()
    }

    fn sample() -> Config {
        parse(
            r#"
            models {
              docker_bin = "podman"
              compose_timeout_secs = 120
              target "spark" {
                machine = "dgx-spark"
                model_dir = "/models"
                deploy_dir = "/deploys"
                unified_memory = true
              }
              runner "llama" {
                image = "ghcr.io/x/llama:cuda"
                image_aarch64 = "ghcr.io/x/llama:arm"
                description = "llama.cpp server"
                port = 8080
                args = ["--port", "8080", "-m", "{model_path}/{model_file}"]
                env = ["A=1"]
                gpus = true
                shm_size = "8g"
                devices = ["/dev/kfd", "/dev/dri"]
                ipc = "host"
                security_opt = ["seccomp:unconfined"]
                option "ctx" { flag = "--ctx-size" default = "8192" description = "context window" }
                option "temp" { flag = "--temp" }
              }
              runner "generic" {
                image = "ghcr.io/x/any:latest"
              }
              model "qwen" {
                reference = "reg.example.com/m/qwen:q4"
                file = "qwen.gguf"
                context = 32768
                quant = "Q4_K_M"
                family = "qwen3"
              }
            }
            "#,
        )
    }

    #[test]
    fn defaults_apply_without_a_config() {
        let cfg = Config::default();
        assert_eq!(cfg.docker_bin, "docker");
        assert_eq!(cfg.compose_timeout_secs, 600);
        assert_eq!(cfg.health_interval_secs, 60);
    }

    #[test]
    fn targets_runners_models_parse() {
        let cfg = sample();
        assert_eq!(cfg.docker_bin, "podman");
        assert_eq!(cfg.compose_timeout_secs, 120);
        let t = &cfg.targets["spark"];
        assert_eq!(t.machine, "dgx-spark");
        assert_eq!(t.model_dir, "/models");
        assert_eq!(t.unified_memory, Some(true));
        let r = &cfg.runners["llama"];
        assert_eq!(r.port, 8080);
        assert!(r.gpus);
        assert_eq!(r.shm_size.as_deref(), Some("8g"));
        assert_eq!(r.description.as_deref(), Some("llama.cpp server"));
        assert_eq!(r.devices, vec!["/dev/kfd", "/dev/dri"]);
        assert_eq!(r.ipc.as_deref(), Some("host"));
        assert_eq!(r.security_opt, vec!["seccomp:unconfined"]);
        assert_eq!(r.options.len(), 2);
        assert_eq!(r.options[0].name, "ctx");
        assert_eq!(r.options[0].flag.as_deref(), Some("--ctx-size"));
        assert_eq!(r.options[0].default.as_deref(), Some("8192"));
        assert_eq!(r.options[0].description.as_deref(), Some("context window"));
        assert_eq!(r.options[1].default, None);
        assert_eq!(r.options[1].description, None);
        // A runner without the new fields keeps empty defaults.
        let g = &cfg.runners["generic"];
        assert!(g.devices.is_empty() && g.ipc.is_none() && g.security_opt.is_empty());
        let m = &cfg.models["qwen"];
        assert_eq!(m.reference, "reg.example.com/m/qwen:q4");
        assert_eq!(m.context, Some(32768));
    }

    #[test]
    fn resolve_deploy_selects_arch_image_and_merges_options() {
        let cfg = sample();
        let input = cfg
            .resolve_deploy(
                cfg.targets["spark"].clone(),
                "qwen",
                "llama",
                &json!({"temp": "0.7", "ctx": 4096}),
                Some(9000),
                Some(Arch::Aarch64),
            )
            .unwrap();
        assert_eq!(input.image, "ghcr.io/x/llama:arm");
        assert_eq!(input.api_port, 9000);
        assert_eq!(input.options["ctx"], "4096");
        assert_eq!(input.options["temp"], "0.7");
        let x86 = cfg
            .resolve_deploy(
                cfg.targets["spark"].clone(),
                "qwen",
                "llama",
                &json!({}),
                None,
                Some(Arch::X86_64),
            )
            .unwrap();
        assert_eq!(x86.image, "ghcr.io/x/llama:cuda");
        assert_eq!(x86.api_port, 8080);
        // Defaults only: temp has no default so it is absent.
        assert_eq!(x86.options.get("ctx").map(String::as_str), Some("8192"));
        assert!(!x86.options.contains_key("temp"));
    }

    #[test]
    fn resolve_deploy_rejects_bad_input() {
        let cfg = sample();
        assert!(
            cfg.resolve_deploy(
                cfg.targets["spark"].clone(),
                "nope",
                "llama",
                &json!({}),
                None,
                Some(Arch::X86_64)
            )
            .is_err()
        );
        assert!(
            cfg.resolve_deploy(
                cfg.targets["spark"].clone(),
                "qwen",
                "nope",
                &json!({}),
                None,
                Some(Arch::X86_64)
            )
            .is_err()
        );
        // Unknown option key.
        assert!(
            cfg.resolve_deploy(
                cfg.targets["spark"].clone(),
                "qwen",
                "llama",
                &json!({"bogus": "1"}),
                None,
                Some(Arch::X86_64)
            )
            .is_err()
        );
        // Arch-specific runner with unprobed target.
        assert!(
            cfg.resolve_deploy(
                cfg.targets["spark"].clone(),
                "qwen",
                "llama",
                &json!({}),
                None,
                None
            )
            .is_err()
        );
        // Arch-agnostic runner is fine without a probe.
        assert!(
            cfg.resolve_deploy(
                cfg.targets["spark"].clone(),
                "qwen",
                "generic",
                &json!({}),
                None,
                None
            )
            .is_ok()
        );
    }
}
