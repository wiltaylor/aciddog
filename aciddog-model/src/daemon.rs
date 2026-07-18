use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use rand::RngCore;
use serde_json::{Value, json};

use crate::{
    cache::BlobCache,
    compose::{ComposeRunner, all_running, render_compose},
    config::{Config, TargetConfig},
    creds::CredStore,
    dirs::Dirs,
    exec::{HostExec, LocalExec},
    model::{DeployDef, DeployStatus, Deployment, PullStatus, trim_slug, valid_slug},
    rc::{RemoteControl, RemoteExec},
    store::Store,
    token,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeState {
    Probing,
    Failed(String),
}

pub struct Shared {
    pub store: Mutex<Store>,
    pub dirs: Dirs,
    pub admin_token: String,
    pub cache: BlobCache,
    pub creds: CredStore,
    pub probes: Mutex<HashMap<String, ProbeState>>,
    /// Cancel flags of in-process pull jobs.
    pub cancels: Mutex<HashMap<String, Arc<AtomicBool>>>,
    /// Runtime handle so blocking workers can spawn async pull jobs.
    pub rt: tokio::runtime::Handle,
}

pub fn run(dirs: Dirs) -> Result<()> {
    dirs.ensure()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "aciddog_model=info".into()),
        )
        .init();
    let _lock = acquire_lock(&dirs)?;
    let store = Store::open(&dirs.database())?;
    let admin_token = ensure_admin_token(&dirs)?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let shared = Arc::new(Shared {
        cache: BlobCache::new(dirs.blobs()),
        creds: CredStore::new(&dirs),
        store: Mutex::new(store),
        dirs,
        admin_token,
        probes: Mutex::new(HashMap::new()),
        cancels: Mutex::new(HashMap::new()),
        rt: rt.handle().clone(),
    });
    rt.block_on(async move {
        crate::pull::reconcile(&shared);
        crate::import::reconcile(&shared);
        reconcile(&shared);
        tokio::spawn(health_loop(shared.clone()));
        crate::socket::serve(shared).await
    })
}

fn ensure_admin_token(dirs: &Dirs) -> Result<String> {
    if let Ok(v) = std::fs::read_to_string(dirs.admin_token())
        && !v.trim().is_empty()
    {
        return Ok(v.trim().into());
    }
    let token = token::random_token();
    crate::dirs::write_private(&dirs.admin_token(), format!("{token}\n").as_bytes())?;
    Ok(token)
}

#[cfg(unix)]
fn acquire_lock(dirs: &Dirs) -> Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dirs.lock_file())?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        bail!("another aciddog-model daemon is already running")
    }
    Ok(file)
}
#[cfg(not(unix))]
fn acquire_lock(_dirs: &Dirs) -> Result<std::fs::File> {
    bail!("the model daemon is only supported on Unix hosts")
}

impl Shared {
    /// Effective config: the WCL file plus API-managed model/runner presets
    /// (file wins on a name collision, matching targets). Never call while
    /// holding the store lock.
    pub fn config(&self) -> Result<Config> {
        let mut config = Config::load(&self.dirs.config_file())?;
        let store = self.store.lock().unwrap();
        for preset in store.model_presets()? {
            config.models.entry(preset.name.clone()).or_insert(preset);
        }
        for preset in store.runner_presets()? {
            config.runners.entry(preset.name.clone()).or_insert(preset);
        }
        Ok(config)
    }

    /// The raw WCL file config, for source attribution.
    fn file_config(&self) -> Result<Config> {
        Config::load(&self.dirs.config_file())
    }

    fn host_exec(&self, target: &TargetConfig) -> Result<Box<dyn HostExec>> {
        if target.machine == "local" {
            return Ok(Box::new(LocalExec));
        }
        Ok(Box::new(RemoteExec {
            rc: RemoteControl::resolve()?,
            machine: target.machine.clone(),
        }))
    }

    fn compose_runner(&self, config: &Config) -> ComposeRunner {
        ComposeRunner::new(config.docker_bin.clone(), config.compose_timeout_secs)
    }

    /// Resolve a target: WCL-config targets first, then API-managed stored
    /// targets (config wins on a name collision — target.save refuses those).
    pub fn target(&self, config: &Config, name: &str) -> Result<TargetConfig> {
        if let Some(t) = config.targets.get(name) {
            return Ok(t.clone());
        }
        self.store
            .lock()
            .unwrap()
            .stored_target(name)?
            .with_context(|| format!("unknown target {name:?}"))
    }

    pub fn dispatch(self: &Arc<Self>, auth: &str, method: &str, p: &Value) -> Result<Value> {
        if method == "info" {
            return Ok(json!({"version": env!("CARGO_PKG_VERSION")}));
        }
        if token::token_hash(auth) != token::token_hash(&self.admin_token) {
            bail!("unauthorized")
        }
        self.admin_dispatch(method, p)
    }

    fn admin_dispatch(self: &Arc<Self>, method: &str, p: &Value) -> Result<Value> {
        Ok(match method {
            // --- targets ---------------------------------------------------
            "target.list" => {
                let config = self.config()?;
                let store = self.store.lock().unwrap();
                let probes = self.probes.lock().unwrap();
                // Config targets first; API-managed ones fill in around them.
                let mut merged: Vec<(TargetConfig, &str)> = Vec::new();
                let mut names: Vec<&String> = config.targets.keys().collect();
                names.sort();
                for name in names {
                    merged.push((config.targets[name].clone(), "config"));
                }
                for t in store.stored_targets()? {
                    if !config.targets.contains_key(&t.name) {
                        merged.push((t, "api"));
                    }
                }
                merged.sort_by(|a, b| a.0.name.cmp(&b.0.name));
                let mut targets: Vec<Value> = Vec::new();
                for (t, source) in merged {
                    let hardware = store.hardware(&t.name).unwrap_or(None);
                    let (probing, probe_error) = match probes.get(&t.name) {
                        Some(ProbeState::Probing) => (true, None),
                        Some(ProbeState::Failed(e)) => (false, Some(e.clone())),
                        None => (false, None),
                    };
                    targets.push(json!({
                        "name": t.name,
                        "machine": t.machine,
                        "model_dir": t.model_dir,
                        "deploy_dir": t.deploy_dir,
                        "source": source,
                        "hardware": hardware,
                        "probing": probing,
                        "probe_error": probe_error,
                    }));
                }
                json!({"targets": targets})
            }
            "target.save" => {
                let name = strp(p, "name")?;
                if !valid_slug(name) {
                    bail!("target name must be a kebab-case slug");
                }
                if self.config()?.targets.contains_key(name) {
                    bail!("target {name:?} is defined in the daemon config; edit it there");
                }
                let machine = strp(p, "machine")?.trim().to_string();
                if machine.is_empty() {
                    bail!("machine is required (a remote-control machine name, or \"local\")");
                }
                let model_dir = strp(p, "model_dir")?.trim().to_string();
                let deploy_dir = strp(p, "deploy_dir")?.trim().to_string();
                if !model_dir.starts_with('/') || !deploy_dir.starts_with('/') {
                    bail!("model_dir and deploy_dir must be absolute paths");
                }
                let target = self.store.lock().unwrap().save_target(&TargetConfig {
                    name: name.to_string(),
                    machine,
                    model_dir,
                    deploy_dir,
                    unified_memory: p.get("unified_memory").and_then(Value::as_bool),
                })?;
                json!({"target": {
                    "name": target.name, "machine": target.machine,
                    "model_dir": target.model_dir, "deploy_dir": target.deploy_dir,
                    "unified_memory": target.unified_memory, "source": "api",
                }})
            }
            "target.delete" => {
                let name = strp(p, "name")?;
                if self.config()?.targets.contains_key(name) {
                    bail!("target {name:?} is defined in the daemon config; remove it there");
                }
                let live: Vec<String> = self
                    .store
                    .lock()
                    .unwrap()
                    .live_deploys()?
                    .into_iter()
                    .filter(|d| d.target == name)
                    .map(|d| d.name)
                    .collect();
                if !live.is_empty() {
                    bail!("target {name:?} has live deployments: {}", live.join(", "));
                }
                if !self.store.lock().unwrap().delete_target(name)? {
                    bail!("no such target");
                }
                json!({"deleted": true})
            }
            "target.probe" => {
                let name = strp(p, "target")?.to_string();
                let config = self.config()?;
                let target = self.target(&config, &name)?;
                {
                    let mut probes = self.probes.lock().unwrap();
                    if probes.get(&name) == Some(&ProbeState::Probing) {
                        return Ok(json!({"probing": true}));
                    }
                    probes.insert(name.clone(), ProbeState::Probing);
                }
                let shared = self.clone();
                tokio::task::spawn_blocking(move || {
                    let result = shared
                        .host_exec(&target)
                        .and_then(|exec| crate::probe::probe(exec.as_ref(), &target));
                    let mut probes = shared.probes.lock().unwrap();
                    match result {
                        Ok(hw) => {
                            let _ = shared.store.lock().unwrap().set_hardware(&name, &hw);
                            probes.remove(&name);
                        }
                        Err(error) => {
                            tracing::warn!(target=%name, "probe failed: {error:#}");
                            probes.insert(name.clone(), ProbeState::Failed(format!("{error:#}")));
                        }
                    }
                });
                json!({"probing": true})
            }
            // --- presets ---------------------------------------------------
            "runner.list" => {
                let config = self.config()?;
                let file = self.file_config()?;
                let mut runners: Vec<Value> = config
                    .runners
                    .values()
                    .map(|r| {
                        json!({
                            "name": r.name,
                            "image": r.image,
                            "image_aarch64": r.image_aarch64,
                            "description": r.description,
                            "port": r.port,
                            "gpus": r.gpus,
                            "args": r.args,
                            "env": r.env,
                            "shm_size": r.shm_size,
                            "devices": r.devices,
                            "ipc": r.ipc,
                            "security_opt": r.security_opt,
                            "source": if file.runners.contains_key(&r.name) { "config" } else { "api" },
                            "options": r.options.iter().map(|o| json!({
                                "name": o.name, "flag": o.flag, "env": o.env,
                                "default": o.default, "description": o.description,
                            })).collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                runners.sort_by_key(|r| r["name"].as_str().unwrap_or("").to_string());
                json!({"runners": runners})
            }
            "runner.save" => {
                let preset: crate::config::RunnerPreset =
                    serde_json::from_value(p.clone()).context("invalid runner preset")?;
                if !valid_slug(&preset.name) {
                    bail!("runner name must be a kebab-case slug");
                }
                if self.file_config()?.runners.contains_key(&preset.name) {
                    bail!(
                        "runner {:?} is defined in the daemon config; edit it there",
                        preset.name
                    );
                }
                if preset.image.trim().is_empty() {
                    bail!("runner image is required");
                }
                if preset.port == 0 {
                    bail!("runner port is required");
                }
                let mut seen = std::collections::HashSet::new();
                for option in &preset.options {
                    if option.name.trim().is_empty() || !seen.insert(option.name.clone()) {
                        bail!("runner option names must be non-empty and unique");
                    }
                    if option.flag.is_none() && option.env.is_none() {
                        bail!("runner option {:?} needs a flag or an env var", option.name);
                    }
                }
                self.store.lock().unwrap().save_runner_preset(&preset)?;
                json!({"saved": true})
            }
            "runner.delete" => {
                let name = strp(p, "name")?;
                if self.file_config()?.runners.contains_key(name) {
                    bail!("runner {name:?} is defined in the daemon config; remove it there");
                }
                let store = self.store.lock().unwrap();
                if let Some(def) = store.deploy_defs()?.iter().find(|d| d.runner == name) {
                    bail!("runner {name:?} is used by deployment {:?}", def.name);
                }
                if !store.delete_runner_preset(name)? {
                    bail!("no such runner preset");
                }
                json!({"deleted": true})
            }
            "model.list" => {
                let config = self.config()?;
                let file_config = self.file_config()?;
                let installed = self.store.lock().unwrap().target_models(None)?;
                let mut models: Vec<Value> = config
                    .models
                    .values()
                    .map(|m| {
                        json!({
                            "name": m.name,
                            "reference": m.reference,
                            "file": m.file,
                            "context": m.context,
                            "quant": m.quant,
                            "family": m.family,
                            "source": if file_config.models.contains_key(&m.name) { "config" } else { "api" },
                            "installed_on": installed
                                .iter()
                                .filter(|i| i.reference == m.reference)
                                .map(|i| i.target.clone())
                                .collect::<Vec<_>>(),
                        })
                    })
                    .collect();
                models.sort_by_key(|m| m["name"].as_str().unwrap_or("").to_string());
                json!({"models": models})
            }
            "model.save" => {
                let preset: crate::config::ModelPreset =
                    serde_json::from_value(p.clone()).context("invalid model preset")?;
                if !valid_slug(&preset.name) {
                    bail!("model name must be a kebab-case slug");
                }
                if self.file_config()?.models.contains_key(&preset.name) {
                    bail!(
                        "model {:?} is defined in the daemon config; edit it there",
                        preset.name
                    );
                }
                crate::oci::Reference::parse(&preset.reference)?;
                if preset.file.trim().is_empty() {
                    bail!("model file is required (the entry file inside the artifact)");
                }
                self.store.lock().unwrap().save_model_preset(&preset)?;
                json!({"saved": true})
            }
            "model.delete" => {
                let name = strp(p, "name")?;
                if self.file_config()?.models.contains_key(name) {
                    bail!("model {name:?} is defined in the daemon config; remove it there");
                }
                let store = self.store.lock().unwrap();
                if let Some(def) = store.deploy_defs()?.iter().find(|d| d.model == name) {
                    bail!("model {name:?} is used by deployment {:?}", def.name);
                }
                if !store.delete_model_preset(name)? {
                    bail!("no such model preset");
                }
                json!({"deleted": true})
            }
            // --- registry credentials ---------------------------------------
            "regcred.save" => {
                self.creds.save(
                    strp(p, "name")?,
                    strp(p, "kind")?,
                    p.get("username").and_then(Value::as_str),
                    strp(p, "secret")?,
                )?;
                json!({"saved": true})
            }
            "regcred.list" => {
                json!({
                    "credentials": self.creds.list()?,
                    "assignments": self.creds.assignments()?,
                })
            }
            "regcred.delete" => {
                self.creds.delete(strp(p, "name")?)?;
                json!({"deleted": true})
            }
            "regcred.assign" => {
                self.creds.assign(
                    strp(p, "host")?,
                    p.get("credential").and_then(Value::as_str),
                )?;
                json!({"assigned": true})
            }
            // --- registries (where runner images + model weights live) ------
            "registry.save" => {
                let name = strp(p, "name")?;
                if !valid_slug(name) {
                    bail!("registry name must be a kebab-case slug");
                }
                let host = strp(p, "host")?.trim().to_string();
                if host.is_empty() || host.contains('/') || host.contains(' ') {
                    bail!("registry host must be a bare host[:port]");
                }
                let insecure = p.get("insecure").and_then(Value::as_bool).unwrap_or(false);
                let registry = self
                    .store
                    .lock()
                    .unwrap()
                    .save_registry(name, &host, insecure)?;
                json!({"registry": registry})
            }
            "registry.list" => {
                json!({"registries": self.store.lock().unwrap().registries()?})
            }
            "registry.delete" => {
                let deleted = self
                    .store
                    .lock()
                    .unwrap()
                    .delete_registry(strp(p, "name")?)?;
                if !deleted {
                    bail!("no such registry");
                }
                json!({"deleted": true})
            }
            // --- registry browsing -------------------------------------------
            "registry.catalog" => {
                let name = strp(p, "registry")?;
                let registry = self
                    .store
                    .lock()
                    .unwrap()
                    .registry(name)?
                    .with_context(|| format!("unknown registry {name:?}"))?;
                let q = p
                    .get("q")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_lowercase();
                // Namespace convention: models live under `models/`, runner
                // images under `runners/` — the UI browses each via prefix.
                let prefix = p
                    .get("prefix")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string();
                let auth = self.creds.auth_for(&registry.host)?;
                let shared = self.clone();
                let repositories = tokio::task::block_in_place(|| {
                    shared.rt.block_on(async {
                        crate::oci::RegistryClient::new()?
                            .catalog(&registry.host, registry.insecure, auth.as_ref())
                            .await
                    })
                })?;
                let repositories: Vec<String> = repositories
                    .into_iter()
                    .filter(|r| prefix.is_empty() || r.starts_with(&prefix))
                    .filter(|r| q.is_empty() || r.to_lowercase().contains(&q))
                    .collect();
                json!({"repositories": repositories})
            }
            "registry.tags" => {
                let name = strp(p, "registry")?;
                let registry = self
                    .store
                    .lock()
                    .unwrap()
                    .registry(name)?
                    .with_context(|| format!("unknown registry {name:?}"))?;
                let repository = strp(p, "repository")?.trim();
                if repository.is_empty()
                    || repository.contains(' ')
                    || repository.starts_with('/')
                    || repository.contains("..")
                {
                    bail!("invalid repository {repository:?}")
                }
                let repository = repository.to_string();
                let auth = self.creds.auth_for(&registry.host)?;
                let shared = self.clone();
                let tags = tokio::task::block_in_place(|| {
                    shared.rt.block_on(async {
                        crate::oci::RegistryClient::new()?
                            .tags(
                                &registry.host,
                                registry.insecure,
                                &repository,
                                auth.as_ref(),
                            )
                            .await
                    })
                })?;
                json!({"tags": tags})
            }
            "registry.files" => {
                let name = strp(p, "registry")?;
                let registry = self
                    .store
                    .lock()
                    .unwrap()
                    .registry(name)?
                    .with_context(|| format!("unknown registry {name:?}"))?;
                let repository = strp(p, "repository")?.trim();
                if repository.is_empty()
                    || repository.contains(' ')
                    || repository.starts_with('/')
                    || repository.contains("..")
                {
                    bail!("invalid repository {repository:?}")
                }
                let tag = strp(p, "tag")?.trim();
                if !crate::model::valid_oci_tag(tag) {
                    bail!("invalid tag {tag:?}")
                }
                let mut reference =
                    crate::oci::Reference::parse(&format!("{}/{repository}:{tag}", registry.host))?;
                if registry.insecure {
                    reference.insecure = true;
                }
                let auth = self.creds.auth_for(&registry.host)?;
                let shared = self.clone();
                let resolved = tokio::task::block_in_place(|| {
                    shared.rt.block_on(async {
                        crate::oci::RegistryClient::new()?
                            .resolve(&reference, auth.as_ref())
                            .await
                    })
                })?;
                json!({
                    "reference": resolved.reference,
                    "total_bytes": resolved.total_bytes,
                    "files": resolved.files.iter().map(|f| json!({
                        "filename": f.filename, "size": f.size,
                    })).collect::<Vec<_>>(),
                })
            }
            "registry.runner_manifest" => {
                let name = strp(p, "registry")?;
                let registry = self
                    .store
                    .lock()
                    .unwrap()
                    .registry(name)?
                    .with_context(|| format!("unknown registry {name:?}"))?;
                let repository = strp(p, "repository")?.trim();
                if repository.is_empty()
                    || repository.contains(' ')
                    || repository.starts_with('/')
                    || repository.contains("..")
                {
                    bail!("invalid repository {repository:?}")
                }
                let tag = strp(p, "tag")?.trim();
                if !crate::model::valid_oci_tag(tag) {
                    bail!("invalid tag {tag:?}")
                }
                let mut reference =
                    crate::oci::Reference::parse(&format!("{}/{repository}:{tag}", registry.host))?;
                if registry.insecure {
                    reference.insecure = true;
                }
                let auth = self.creds.auth_for(&registry.host)?;
                let shared = self.clone();
                let raw = tokio::task::block_in_place(|| {
                    shared.rt.block_on(async {
                        crate::oci::RegistryClient::new()?
                            .runner_manifest(&reference, auth.as_ref())
                            .await
                    })
                })?;
                let Some(raw) = raw else {
                    bail!(
                        "image {}/{repository}:{tag} carries no dev.aciddog.runner label",
                        registry.host
                    )
                };
                match raw.get("schema").and_then(Value::as_u64) {
                    Some(1) => {}
                    other => bail!(
                        "unsupported runner manifest schema {} (this daemon supports schema 1)",
                        other.map_or_else(|| raw["schema"].to_string(), |n| n.to_string())
                    ),
                }
                let manifest: crate::config::RunnerManifest = serde_json::from_value(raw)
                    .context("invalid runner manifest (schema 1 requires port and args)")?;
                json!({"manifest": manifest})
            }
            // --- Hugging Face imports ----------------------------------------
            "import.hf_search" => {
                let q = strp(p, "q")?.trim().to_string();
                let limit = p
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(20)
                    .clamp(1, 50);
                let shared = self.clone();
                let models = tokio::task::block_in_place(|| {
                    shared
                        .rt
                        .block_on(async { crate::hf::search(&q, limit).await })
                })?;
                json!({"models": models})
            }
            "import.hf_files" => {
                let repo = strp(p, "repo")?.trim().to_string();
                let shared = self.clone();
                let files = tokio::task::block_in_place(|| {
                    shared.rt.block_on(async { crate::hf::files(&repo).await })
                })?;
                json!({"files": files})
            }
            "import.start" => {
                let files: Vec<String> = p
                    .get("files")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                let job = crate::import::start(
                    self,
                    strp(p, "registry")?,
                    strp(p, "hf_repo")?,
                    files,
                    strp(p, "repository")?,
                    p.get("tag").and_then(Value::as_str).unwrap_or("latest"),
                )?;
                json!({"import": job})
            }
            "import.list" => {
                json!({"imports": self.store.lock().unwrap().imports()?})
            }
            "import.cancel" => {
                json!({"canceled": crate::import::cancel(self, strp(p, "import")?)?})
            }
            // --- pulls -------------------------------------------------------
            "pull.start" => {
                let job = crate::pull::start(self, strp(p, "target")?, strp(p, "model")?)?;
                json!({"pull": job})
            }
            "pull.list" => {
                let pulls = self
                    .store
                    .lock()
                    .unwrap()
                    .pulls(p.get("target").and_then(Value::as_str))?;
                json!({"pulls": pulls})
            }
            "pull.get" => {
                let job = self
                    .store
                    .lock()
                    .unwrap()
                    .pull(strp(p, "pull")?)?
                    .context("unknown pull")?;
                json!({"pull": job})
            }
            "pull.cancel" => {
                json!({"canceled": crate::pull::cancel(self, strp(p, "pull")?)?})
            }
            "pull.retry" => {
                let job = crate::pull::retry(self, strp(p, "pull")?)?;
                json!({"pull": job})
            }
            // --- installed models + gc ----------------------------------------
            "model.installed" => {
                let models = self
                    .store
                    .lock()
                    .unwrap()
                    .target_models(p.get("target").and_then(Value::as_str))?;
                json!({"installed": models})
            }
            "model.gc" => self.gc(p)?,
            // --- deployments -----------------------------------------------------
            "deploy.create" => self.deploy_create(p)?,
            "deploy.list" => {
                json!({"deployments": self.store.lock().unwrap().deploys()?})
            }
            "deploy.status" => {
                let deploy = self
                    .store
                    .lock()
                    .unwrap()
                    .deploy(strp(p, "deploy")?)?
                    .context("unknown deployment")?;
                json!({"deployment": deploy})
            }
            "deploy.logs" => {
                let deploy = self
                    .store
                    .lock()
                    .unwrap()
                    .deploy(strp(p, "deploy")?)?
                    .context("unknown deployment")?;
                let tail = p.get("tail").and_then(Value::as_u64).unwrap_or(200) as u32;
                let config = self.config()?;
                let target = self.target(&config, &deploy.target)?;
                let runner = self.compose_runner(&config);
                let shared = self.clone();
                let logs = tokio::task::block_in_place(move || -> Result<String> {
                    let exec = shared.host_exec(&target)?;
                    runner.logs(
                        exec.as_ref(),
                        &deploy.compose_path,
                        &deploy.compose_project,
                        tail,
                    )
                })?;
                json!({"logs": logs})
            }
            "deploy.destroy" => {
                let deploy = self
                    .store
                    .lock()
                    .unwrap()
                    .deploy(strp(p, "deploy")?)?
                    .context("unknown deployment")?;
                self.spawn_destroy(deploy)?;
                json!({"destroying": true})
            }
            // --- deployment definitions (target + model + runner combos) ----
            "deploydef.save" => {
                let name = strp(p, "name")?;
                if !valid_slug(name) {
                    bail!("deployment name must be a kebab-case slug");
                }
                let config = self.config()?;
                let target = strp(p, "target")?;
                let model = strp(p, "model")?;
                let runner = strp(p, "runner")?;
                let overrides = p.get("options").cloned().unwrap_or(Value::Null);
                let port = p.get("port").and_then(Value::as_u64).map(|n| n as u16);
                // Full validation now: unknown target/model/runner/option
                // keys fail at save, not at activation. An arch-specific
                // runner on an unprobed target is fine to SAVE — activation
                // resolves against the real probed arch.
                let target_cfg = self.target(&config, target)?;
                if let Err(error) =
                    config.resolve_deploy(target_cfg, model, runner, &overrides, port, None)
                    && !error.to_string().contains("probe the target first")
                {
                    return Err(error);
                }
                let options_json = match &overrides {
                    Value::Null => "{}".to_string(),
                    v => serde_json::to_string(v)?,
                };
                let def = self.store.lock().unwrap().save_deploy_def(&DeployDef {
                    name: name.to_string(),
                    target: target.to_string(),
                    model: model.to_string(),
                    runner: runner.to_string(),
                    options_json,
                    api_port: port,
                    created_at: String::new(),
                })?;
                json!({"def": deploy_def_json(&def)})
            }
            "deploydef.list" => {
                let store = self.store.lock().unwrap();
                let live = store.live_deploys()?;
                let defs: Vec<Value> = store
                    .deploy_defs()?
                    .iter()
                    .map(|def| {
                        let mut v = deploy_def_json(def);
                        if let Some(active) = live.iter().find(|d| d.name == def.name) {
                            v["active"] = json!({
                                "id": active.id,
                                "status": active.status.as_str(),
                                "api_port": active.api_port,
                            });
                        }
                        v
                    })
                    .collect();
                json!({"defs": defs})
            }
            "deploydef.delete" => {
                let name = strp(p, "name")?;
                let store = self.store.lock().unwrap();
                if store.live_deploys()?.iter().any(|d| d.name == name) {
                    bail!("deployment {name:?} is active; deactivate it first");
                }
                if !store.delete_deploy_def(name)? {
                    bail!("no such deployment definition");
                }
                json!({"deleted": true})
            }
            "deploydef.activate" => {
                let name = strp(p, "name")?;
                let def = self
                    .store
                    .lock()
                    .unwrap()
                    .deploy_def(name)?
                    .with_context(|| format!("unknown deployment definition {name:?}"))?;
                if self
                    .store
                    .lock()
                    .unwrap()
                    .live_deploys()?
                    .iter()
                    .any(|d| d.name == def.name)
                {
                    bail!("deployment {name:?} is already active");
                }
                let mut params = json!({
                    "name": def.name,
                    "target": def.target,
                    "model": def.model,
                    "runner": def.runner,
                    "options": serde_json::from_str::<Value>(&def.options_json)
                        .unwrap_or(Value::Null),
                });
                if let Some(port) = def.api_port {
                    params["port"] = json!(port);
                }
                self.deploy_create(&params)?
            }
            "deploydef.deactivate" => {
                let name = strp(p, "name")?;
                let deploy = self
                    .store
                    .lock()
                    .unwrap()
                    .live_deploys()?
                    .into_iter()
                    .find(|d| d.name == name)
                    .with_context(|| format!("deployment {name:?} is not active"))?;
                self.spawn_destroy(deploy)?;
                json!({"deactivating": true})
            }
            _ => bail!("unknown administrator method {method}"),
        })
    }

    fn deploy_create(self: &Arc<Self>, p: &Value) -> Result<Value> {
        let config = self.config()?;
        let target_name = strp(p, "target")?;
        let model_name = strp(p, "model")?;
        let runner_name = strp(p, "runner")?;
        let arch = self
            .store
            .lock()
            .unwrap()
            .hardware(target_name)?
            .map(|hw| hw.arch);
        let port = p.get("port").and_then(Value::as_u64).map(|n| n as u16);
        let overrides = p.get("options").cloned().unwrap_or(Value::Null);
        // Merged lookup so API-managed targets deploy like config ones.
        let target_cfg = self.target(&config, target_name)?;
        let input =
            config.resolve_deploy(target_cfg, model_name, runner_name, &overrides, port, arch)?;
        // One live deployment per (target, host port).
        {
            let store = self.store.lock().unwrap();
            if store
                .live_deploys()?
                .iter()
                .any(|d| d.target == input.target.name && d.api_port == input.api_port)
            {
                bail!(
                    "port {} on target {:?} is already used by a live deployment",
                    input.api_port,
                    input.target.name
                )
            }
        }
        let mut suffix = [0u8; 2];
        rand::rng().fill_bytes(&mut suffix);
        let id = format!(
            "m{:02x}{:02x}{}",
            suffix[0],
            suffix[1],
            Utc::now().timestamp_micros() % 1_000_000
        );
        let name = match p.get("name").and_then(Value::as_str) {
            Some(n) => {
                if !valid_slug(n) {
                    bail!("deployment name must be a kebab-case slug")
                }
                n.to_string()
            }
            None => trim_slug(&format!("{model_name}-{runner_name}-{}", &id[1..5])),
        };
        let installed = self
            .store
            .lock()
            .unwrap()
            .installed(target_name, &input.model.reference)?;
        let deploy = Deployment {
            id: id.clone(),
            name,
            target: target_name.to_string(),
            model: model_name.to_string(),
            runner: runner_name.to_string(),
            overrides_json: serde_json::to_string(&json!({
                "options": overrides, "port": port,
            }))?,
            compose_project: format!("aciddog-model-{id}"),
            compose_path: format!("{}/{id}/compose.yaml", input.target.deploy_dir),
            api_port: input.api_port,
            model_path: installed
                .as_ref()
                .map(|m| m.dest_dir.clone())
                .unwrap_or_default(),
            status: if installed.is_some() {
                DeployStatus::Pending
            } else {
                DeployStatus::Pulling
            },
            error: None,
            created_at: Utc::now().to_rfc3339(),
            stopped_at: None,
        };
        self.store.lock().unwrap().insert_deploy(&deploy)?;
        let shared = self.clone();
        let deploy_clone = deploy.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = shared.run_deploy(&deploy_clone, input) {
                tracing::warn!(deploy=%deploy_clone.id, "deployment failed: {error:#}");
                let _ = shared.mark_deploy_error(&deploy_clone.id, &format!("{error:#}"));
            }
        });
        Ok(json!({"deployment": deploy}))
    }

    /// The blocking deployment flow: ensure weights → write compose → up →
    /// verify. Runs on the blocking pool.
    fn run_deploy(
        self: &Arc<Self>,
        deploy: &Deployment,
        input: crate::config::RenderInput,
    ) -> Result<()> {
        let config = self.config()?;
        // Weights first (may take hours; status stays `pulling`).
        // NB: bind before matching — a guard in the match scrutinee would be
        // held for the whole pull-wait loop and deadlock the daemon.
        let installed = {
            let store = self.store.lock().unwrap();
            store.installed(&deploy.target, &input.model.reference)?
        };
        let model_path = match installed {
            Some(m) => m.dest_dir,
            None => {
                let job = crate::pull::start(self, &deploy.target, &deploy.model)?;
                loop {
                    std::thread::sleep(Duration::from_secs(2));
                    let job = self
                        .store
                        .lock()
                        .unwrap()
                        .pull(&job.id)?
                        .context("pull job vanished")?;
                    match job.status {
                        PullStatus::Ready => {
                            break job.dest_dir.context("ready pull has no dest dir")?;
                        }
                        PullStatus::Error => {
                            bail!(
                                "weight pull failed: {}",
                                job.error.as_deref().unwrap_or("unknown error")
                            )
                        }
                        PullStatus::Canceled => bail!("weight pull was canceled"),
                        _ => {}
                    }
                    // Deployment destroyed while pulling?
                    if let Some(current) = self.store.lock().unwrap().deploy(&deploy.id)?
                        && !current.status.is_live()
                    {
                        bail!("deployment stopped while pulling")
                    }
                }
            }
        };
        {
            let store = self.store.lock().unwrap();
            let mut updated = store.deploy(&deploy.id)?.context("deployment vanished")?;
            if !updated.status.is_live() {
                return Ok(());
            }
            updated.model_path = model_path.clone();
            updated.status = DeployStatus::Starting;
            store.update_deploy(&updated)?;
        }
        let yaml = render_compose(&input, &deploy.id, &deploy.compose_project, &model_path)?;
        let runner = self.compose_runner(&config);
        let exec = self.host_exec(&input.target)?;
        runner.write_file(exec.as_ref(), &deploy.compose_path, yaml.as_bytes())?;
        runner.up(exec.as_ref(), &deploy.compose_path, &deploy.compose_project)?;
        let entries = runner.ps(exec.as_ref(), &deploy.compose_path, &deploy.compose_project)?;
        if !all_running(&entries) {
            let states: Vec<String> = entries
                .iter()
                .map(|e| format!("{}={}", e.name, e.state))
                .collect();
            bail!("compose came up unhealthy: [{}]", states.join(", "))
        }
        let store = self.store.lock().unwrap();
        let mut updated = store.deploy(&deploy.id)?.context("deployment vanished")?;
        updated.status = DeployStatus::Running;
        store.update_deploy(&updated)?;
        Ok(())
    }

    fn mark_deploy_error(&self, id: &str, message: &str) -> Result<()> {
        let store = self.store.lock().unwrap();
        let Some(mut deploy) = store.deploy(id)? else {
            return Ok(());
        };
        deploy.status = DeployStatus::Error;
        deploy.error = Some(message.into());
        store.update_deploy(&deploy)?;
        Ok(())
    }

    fn spawn_destroy(self: &Arc<Self>, mut deploy: Deployment) -> Result<()> {
        if deploy.status == DeployStatus::Stopped {
            return Ok(());
        }
        deploy.status = DeployStatus::Stopping;
        self.store.lock().unwrap().update_deploy(&deploy)?;
        let shared = self.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = shared.run_destroy(&deploy) {
                tracing::warn!(deploy=%deploy.id, "destroy failed: {error:#}");
                let _ = shared.mark_deploy_error(&deploy.id, &format!("destroy failed: {error:#}"));
            }
        });
        Ok(())
    }

    fn run_destroy(self: &Arc<Self>, deploy: &Deployment) -> Result<()> {
        let config = self.config()?;
        let target = self.target(&config, &deploy.target)?;
        let runner = self.compose_runner(&config);
        let exec = self.host_exec(&target)?;
        runner.down(exec.as_ref(), &deploy.compose_path, &deploy.compose_project)?;
        let store = self.store.lock().unwrap();
        let mut updated = store.deploy(&deploy.id)?.context("deployment vanished")?;
        updated.status = DeployStatus::Stopped;
        updated.stopped_at = Some(Utc::now().to_rfc3339());
        store.update_deploy(&updated)?;
        Ok(())
    }

    /// GC: drop unreferenced cache blobs, and with a `target` param also
    /// remove unreferenced model dirs on that target.
    fn gc(self: &Arc<Self>, p: &Value) -> Result<Value> {
        // Cache: keep blobs of every model still installed somewhere or
        // actively pulling.
        let (installed, active) = {
            let store = self.store.lock().unwrap();
            (store.target_models(None)?, store.live_pulls()?)
        };
        let mut referenced = std::collections::HashSet::new();
        {
            let store = self.store.lock().unwrap();
            for digest in installed
                .iter()
                .map(|m| m.manifest_digest.clone())
                .chain(active.iter().filter_map(|j| j.manifest_digest.clone()))
            {
                if let Some(resolved) = store.resolved_model(&digest)? {
                    for file in resolved.files {
                        referenced.insert(file.digest);
                    }
                }
            }
        }
        let freed = self.cache.gc(&referenced)?;
        let mut removed_dirs: Vec<String> = Vec::new();
        if let Some(target_name) = p.get("target").and_then(Value::as_str) {
            if active.iter().any(|j| j.target == target_name) {
                bail!("a pull is active on {target_name:?}; retry gc when it finishes")
            }
            let config = self.config()?;
            let target = self.target(&config, target_name)?;
            let keep: std::collections::HashSet<String> = {
                let store = self.store.lock().unwrap();
                let mut keep: std::collections::HashSet<String> = store
                    .target_models(Some(target_name))?
                    .into_iter()
                    .map(|m| m.dest_dir)
                    .collect();
                for deploy in store.live_deploys()? {
                    if deploy.target == target_name && !deploy.model_path.is_empty() {
                        keep.insert(deploy.model_path);
                    }
                }
                keep
            };
            let shared = self.clone();
            removed_dirs = tokio::task::block_in_place(move || -> Result<Vec<String>> {
                let exec = shared.host_exec(&target)?;
                let out = exec
                    .run(
                        &[
                            "sh".into(),
                            "-c".into(),
                            format!(
                                "ls -1d {}/*@sha256-* 2>/dev/null || true",
                                crate::exec::shell_quote(&target.model_dir)
                            ),
                        ],
                        None,
                        Duration::from_secs(60),
                    )?
                    .success_stdout("list model dirs")?;
                let mut removed = Vec::new();
                for line in out.lines() {
                    let dir = line.trim_end_matches('\r').trim();
                    if dir.is_empty() || !dir.starts_with('/') || keep.contains(dir) {
                        continue;
                    }
                    exec.run(
                        &[
                            "sh".into(),
                            "-c".into(),
                            format!("rm -rf {}", crate::exec::shell_quote(dir)),
                        ],
                        None,
                        Duration::from_secs(300),
                    )?;
                    removed.push(dir.to_string());
                }
                // Stale partials older than a week.
                let _ = exec.run(
                    &[
                        "sh".into(),
                        "-c".into(),
                        format!(
                            "find {}/.tmp -mindepth 1 -maxdepth 1 -mtime +7 -exec rm -rf {{}} + 2>/dev/null || true",
                            crate::exec::shell_quote(&target.model_dir)
                        ),
                    ],
                    None,
                    Duration::from_secs(300),
                );
                Ok(removed)
            })?;
            // Drop store rows for removed dirs.
            let store = self.store.lock().unwrap();
            for model in store.target_models(Some(target_name))? {
                if removed_dirs.contains(&model.dest_dir) {
                    let _ = store.remove_target_model(target_name, &model.manifest_digest);
                }
            }
        }
        Ok(json!({"cache_bytes_freed": freed, "removed_dirs": removed_dirs}))
    }
}

/// Startup reconcile: deployments are long-lived, so re-adopt what still
/// runs, mark what is gone as stopped, and fail anything stuck mid-create.
fn reconcile(shared: &Arc<Shared>) {
    let deploys = match shared.store.lock().unwrap().live_deploys() {
        Ok(deploys) => deploys,
        Err(_) => return,
    };
    for deploy in deploys {
        let shared = shared.clone();
        std::thread::spawn(move || {
            let result = check_deploy(&shared, &deploy);
            if let Err(error) = result {
                tracing::warn!(deploy=%deploy.id, "reconcile failed: {error:#}");
            }
        });
    }
}

fn check_deploy(shared: &Arc<Shared>, deploy: &Deployment) -> Result<()> {
    match deploy.status {
        DeployStatus::Running | DeployStatus::Unhealthy | DeployStatus::Stopping => {
            let config = shared.config()?;
            let target = shared.target(&config, &deploy.target)?;
            let runner = shared.compose_runner(&config);
            let exec = shared.host_exec(&target)?;
            let entries = runner.ps(exec.as_ref(), &deploy.compose_path, &deploy.compose_project);
            let store = shared.store.lock().unwrap();
            let mut updated = store.deploy(&deploy.id)?.context("deployment vanished")?;
            match entries {
                Ok(entries) if all_running(&entries) => {
                    tracing::info!(deploy=%deploy.id, "re-adopted running deployment");
                    updated.status = DeployStatus::Running;
                }
                Ok(entries) if entries.is_empty() => {
                    updated.status = DeployStatus::Stopped;
                    updated.stopped_at = Some(Utc::now().to_rfc3339());
                }
                Ok(_) => updated.status = DeployStatus::Unhealthy,
                Err(error) => {
                    tracing::warn!(deploy=%deploy.id, "reconcile ps failed: {error:#}");
                    updated.status = DeployStatus::Unhealthy;
                }
            }
            store.update_deploy(&updated)?;
        }
        DeployStatus::Pending | DeployStatus::Pulling | DeployStatus::Starting => {
            // Mid-create work does not survive a restart.
            let store = shared.store.lock().unwrap();
            let mut updated = store.deploy(&deploy.id)?.context("deployment vanished")?;
            updated.status = DeployStatus::Error;
            updated.error = Some("daemon restarted mid-deploy; destroy and re-create".into());
            store.update_deploy(&updated)?;
        }
        _ => {}
    }
    Ok(())
}

/// Periodic health check of running deployments.
async fn health_loop(shared: Arc<Shared>) {
    loop {
        let interval = shared
            .config()
            .map(|c| c.health_interval_secs)
            .unwrap_or(60)
            .max(10);
        tokio::time::sleep(Duration::from_secs(interval)).await;
        let deploys = {
            let store = shared.store.lock().unwrap();
            match store.deploys() {
                Ok(deploys) => deploys
                    .into_iter()
                    .filter(|d| matches!(d.status, DeployStatus::Running | DeployStatus::Unhealthy))
                    .collect::<Vec<_>>(),
                Err(_) => continue,
            }
        };
        for deploy in deploys {
            let shared = shared.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let result = (|| -> Result<()> {
                    let config = shared.config()?;
                    let target = shared.target(&config, &deploy.target)?;
                    let runner = shared.compose_runner(&config);
                    let exec = shared.host_exec(&target)?;
                    let entries =
                        runner.ps(exec.as_ref(), &deploy.compose_path, &deploy.compose_project)?;
                    let store = shared.store.lock().unwrap();
                    let mut updated = store.deploy(&deploy.id)?.context("deployment vanished")?;
                    if !matches!(
                        updated.status,
                        DeployStatus::Running | DeployStatus::Unhealthy
                    ) {
                        return Ok(());
                    }
                    updated.status = if all_running(&entries) {
                        DeployStatus::Running
                    } else if entries.is_empty() {
                        updated.stopped_at = Some(Utc::now().to_rfc3339());
                        DeployStatus::Stopped
                    } else {
                        DeployStatus::Unhealthy
                    };
                    store.update_deploy(&updated)?;
                    Ok(())
                })();
                if let Err(error) = result {
                    tracing::debug!(deploy=%deploy.id, "health check failed: {error:#}");
                }
            })
            .await;
        }
    }
}

fn deploy_def_json(def: &crate::model::DeployDef) -> Value {
    json!({
        "name": def.name,
        "target": def.target,
        "model": def.model,
        "runner": def.runner,
        "options": serde_json::from_str::<Value>(&def.options_json).unwrap_or(Value::Null),
        "api_port": def.api_port,
        "created_at": def.created_at,
    })
}

fn strp<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p.get(k)
        .and_then(Value::as_str)
        .with_context(|| format!("{k} is required"))
}
