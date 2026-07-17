//! Admin configuration for the env daemon, loaded from WCL.
//!
//! ```wcl
//! env {
//!   docker_bin = "docker"
//!   vmlab_bin  = "vmlab"
//!   max_environments = 8
//!   default_ttl_minutes = 240
//!
//!   host "gpu-box" { machine = "gpu-box"  docker = true  vmlab = false }
//!
//!   template "dev-shell" {
//!     backend = "docker"  host = "local"  image = "fedora:41"  shell = "/bin/bash"
//!     mounts = ["/data:/work"]  env = ["FOO=bar"]  memory = "2g"  cpus = 2
//!     network = "bridge"  vnc_port = 5901  ttl_minutes = 240  blocked_commands = []
//!   }
//!   template "ad-lab" {
//!     backend = "vmlab"  lab_dir = "/labs/ad"  vm = "client"  shell = "/bin/sh"
//!     vnc = true  ttl_minutes = 480
//!   }
//! }
//! ```

use std::collections::HashMap;
use std::path::Path;

use aciddog_common::wcl::{value_as_bool, value_as_string, value_as_u64};
use anyhow::{Context, Result, bail};
use wcl_lang::{Block, Document, Value};

use crate::model::ResolvedSpec;

#[derive(Debug, Clone)]
pub struct Config {
    pub docker_bin: String,
    pub vmlab_bin: String,
    pub max_environments: u32,
    pub default_ttl_minutes: Option<u64>,
    pub hosts: HashMap<String, HostConfig>,
    pub templates: HashMap<String, Template>,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            docker_bin: "docker".into(),
            vmlab_bin: "vmlab".into(),
            max_environments: 8,
            default_ttl_minutes: Some(240),
            hosts: HashMap::new(),
            templates: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct HostConfig {
    pub machine: String,
    pub docker: bool,
    pub vmlab: bool,
}

#[derive(Debug, Clone)]
pub struct Template {
    pub name: String,
    pub backend: String,
    pub host: String,
    pub image: Option<String>,
    pub shell: Option<String>,
    pub mounts: Vec<String>,
    pub env: Vec<String>,
    pub memory: Option<String>,
    pub cpus: Option<f64>,
    pub network: Option<String>,
    pub vnc_port: Option<u16>,
    pub lab_dir: Option<String>,
    pub vm: Option<String>,
    pub vnc: bool,
    pub blocked_commands: Vec<String>,
    pub ttl_minutes: Option<u64>,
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
        let Some(env) = doc.get("env") else {
            return Ok(cfg);
        };
        for (key, slot) in [
            ("docker_bin", &mut cfg.docker_bin),
            ("vmlab_bin", &mut cfg.vmlab_bin),
        ] {
            if let Some(v) = env.child(key).and_then(|r| r.value().ok())
                && let Some(s) = value_as_string(&v)
            {
                *slot = s;
            }
        }
        if let Some(v) = env.child("max_environments").and_then(|r| r.value().ok())
            && let Some(n) = value_as_u64(&v)
        {
            cfg.max_environments = n as u32;
        }
        if let Some(v) = env
            .child("default_ttl_minutes")
            .and_then(|r| r.value().ok())
        {
            cfg.default_ttl_minutes = value_as_u64(&v);
        }
        let Some(block) = env.as_block() else {
            return Ok(cfg);
        };
        for sub in block.blocks() {
            match sub.kind() {
                "host" => {
                    let Some(name) = label(&sub) else { continue };
                    let mut host = HostConfig {
                        machine: name.clone(),
                        docker: false,
                        vmlab: false,
                    };
                    for f in sub.fields() {
                        let Ok(v) = f.value() else { continue };
                        match f.name() {
                            "machine" => {
                                if let Some(s) = value_as_string(v) {
                                    host.machine = s;
                                }
                            }
                            "docker" => host.docker = value_as_bool(v).unwrap_or(false),
                            "vmlab" => host.vmlab = value_as_bool(v).unwrap_or(false),
                            _ => {}
                        }
                    }
                    cfg.hosts.insert(name, host);
                }
                "template" => {
                    let Some(name) = label(&sub) else { continue };
                    let mut t = Template {
                        name: name.clone(),
                        backend: "docker".into(),
                        host: "local".into(),
                        image: None,
                        shell: None,
                        mounts: vec![],
                        env: vec![],
                        memory: None,
                        cpus: None,
                        network: None,
                        vnc_port: None,
                        lab_dir: None,
                        vm: None,
                        vnc: false,
                        blocked_commands: vec![],
                        ttl_minutes: None,
                    };
                    for f in sub.fields() {
                        let Ok(v) = f.value() else { continue };
                        match f.name() {
                            "backend" => {
                                if let Some(s) = value_as_string(v) {
                                    t.backend = s;
                                }
                            }
                            "host" => {
                                if let Some(s) = value_as_string(v) {
                                    t.host = s;
                                }
                            }
                            "image" => t.image = value_as_string(v),
                            "shell" => t.shell = value_as_string(v),
                            "mounts" => t.mounts = value_as_list(v),
                            "env" => t.env = value_as_list(v),
                            "memory" => t.memory = value_as_string(v),
                            "cpus" => t.cpus = value_as_f64(v),
                            "network" => t.network = value_as_string(v),
                            "vnc_port" => t.vnc_port = value_as_u64(v).map(|n| n as u16),
                            "lab_dir" => t.lab_dir = value_as_string(v),
                            "vm" => t.vm = value_as_string(v),
                            "vnc" => t.vnc = value_as_bool(v).unwrap_or(false),
                            "blocked_commands" => t.blocked_commands = value_as_list(v),
                            "ttl_minutes" => t.ttl_minutes = value_as_u64(v),
                            _ => {}
                        }
                    }
                    cfg.templates.insert(name, t);
                }
                _ => {}
            }
        }
        Ok(cfg)
    }

    /// Merge a template into a resolved spec, applying the daemon default TTL.
    pub fn resolve_template(&self, name: &str) -> Result<ResolvedSpec> {
        let t = self
            .templates
            .get(name)
            .with_context(|| format!("unknown environment template {name:?}"))?;
        Ok(ResolvedSpec {
            backend: t.backend.clone(),
            host: t.host.clone(),
            image: t.image.clone(),
            shell: t.shell.clone(),
            mounts: t.mounts.clone(),
            env: t.env.clone(),
            memory: t.memory.clone(),
            cpus: t.cpus,
            network: t.network.clone(),
            vnc_port: t.vnc_port,
            lab_dir: t.lab_dir.clone(),
            vm: t.vm.clone(),
            vnc: t.vnc,
            blocked_commands: t.blocked_commands.clone(),
            ttl_minutes: t.ttl_minutes.or(self.default_ttl_minutes),
        })
    }

    /// Validate and resolve an agent-supplied arbitrary spec. Mounts are
    /// admin-only, so they are stripped here.
    pub fn resolve_arbitrary(&self, spec: &serde_json::Value) -> Result<ResolvedSpec> {
        let mut resolved: ResolvedSpec =
            serde_json::from_value(spec.clone()).context("invalid environment spec")?;
        if !resolved.mounts.is_empty() {
            bail!("mounts are not allowed in arbitrary specs; use a template")
        }
        if resolved.host == "local" || self.hosts.contains_key(&resolved.host) {
            // ok
        } else {
            bail!("unknown host {:?}", resolved.host)
        }
        match resolved.backend.as_str() {
            "docker" => {
                if resolved.image.as_deref().unwrap_or("").is_empty() {
                    bail!("docker specs require an image")
                }
            }
            "vmlab" => {
                if resolved.lab_dir.as_deref().unwrap_or("").is_empty() {
                    bail!("vmlab specs require a lab_dir")
                }
            }
            other => bail!("unknown backend {other:?}"),
        }
        if resolved.ttl_minutes.is_none() {
            resolved.ttl_minutes = self.default_ttl_minutes;
        }
        Ok(resolved)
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
fn value_as_f64(v: &Value) -> Option<f64> {
    match v {
        Value::F32(n) => Some(f64::from(*n)),
        Value::F64(n) => Some(*n),
        other => value_as_u64(other).map(|n| n as f64),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn parse(src: &str) -> Config {
        let mut f = tempfile::NamedTempFile::with_suffix(".wcl").unwrap();
        f.write_all(src.as_bytes()).unwrap();
        Config::load(f.path()).unwrap()
    }

    #[test]
    fn defaults_apply_without_a_config() {
        let cfg = Config::default();
        assert_eq!(cfg.docker_bin, "docker");
        assert_eq!(cfg.max_environments, 8);
    }

    #[test]
    fn templates_and_hosts_parse() {
        let cfg = parse(
            r#"
            env {
              docker_bin = "podman"
              max_environments = 3
              host "gpu" { machine = "gpu-box"  docker = true }
              template "dev" {
                backend = "docker"  image = "fedora:41"  shell = "/bin/bash"
                mounts = ["/a:/b"]  env = ["K=V"]  cpus = 2  vnc_port = 5901
                blocked_commands = ["rm -rf /"]  ttl_minutes = 30
              }
              template "lab" {
                backend = "vmlab"  lab_dir = "/labs/x"  vm = "client"  vnc = true
              }
            }
            "#,
        );
        assert_eq!(cfg.docker_bin, "podman");
        assert_eq!(cfg.max_environments, 3);
        assert_eq!(cfg.hosts["gpu"].machine, "gpu-box");
        assert!(cfg.hosts["gpu"].docker);
        let dev = cfg.resolve_template("dev").unwrap();
        assert_eq!(dev.image.as_deref(), Some("fedora:41"));
        assert_eq!(dev.mounts, vec!["/a:/b"]);
        assert_eq!(dev.cpus, Some(2.0));
        assert_eq!(dev.vnc_port, Some(5901));
        assert_eq!(dev.ttl_minutes, Some(30));
        let lab = cfg.resolve_template("lab").unwrap();
        assert_eq!(lab.backend, "vmlab");
        assert!(lab.vnc);
        // TTL falls back to the daemon default.
        assert_eq!(lab.ttl_minutes, Some(240));
    }

    #[test]
    fn arbitrary_specs_reject_mounts_and_unknown_backends() {
        let cfg = Config::default();
        let with_mount = serde_json::json!({"backend":"docker","host":"local","image":"x","mounts":["/etc:/etc"]});
        assert!(cfg.resolve_arbitrary(&with_mount).is_err());
        let ok = serde_json::json!({"backend":"docker","host":"local","image":"x"});
        assert!(cfg.resolve_arbitrary(&ok).is_ok());
        let bad_backend = serde_json::json!({"backend":"lxc","host":"local"});
        assert!(cfg.resolve_arbitrary(&bad_backend).is_err());
        let bad_host = serde_json::json!({"backend":"docker","host":"nope","image":"x"});
        assert!(cfg.resolve_arbitrary(&bad_host).is_err());
    }
}
