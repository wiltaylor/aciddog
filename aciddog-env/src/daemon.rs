use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use rand::RngCore;
use serde_json::{Value, json};

use crate::{
    config::Config,
    dirs::Dirs,
    model::{Capability, EnvGrant, EnvRecord, EnvStatus, ResolvedSpec, valid_slug},
    providers::{
        ConnectSpec, HostExec, LocalExec, Provider, docker::DockerProvider, vmlab::VmlabProvider,
    },
    rc::{RemoteControl, RemoteExec},
    store::Store,
    token,
};

pub struct Shared {
    pub store: Mutex<Store>,
    pub dirs: Dirs,
    pub admin_token: String,
    pub rc: RemoteControl,
}

pub fn run(dirs: Dirs) -> Result<()> {
    dirs.ensure()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "aciddog_env=info".into()),
        )
        .init();
    let _lock = acquire_lock(&dirs)?;
    let store = Store::open(&dirs.database())?;
    let admin_token = ensure_admin_token(&dirs)?;
    let rc = RemoteControl::resolve()?;
    let shared = Arc::new(Shared {
        store: Mutex::new(store),
        dirs,
        admin_token,
        rc,
    });
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        reconcile(&shared);
        tokio::spawn(reaper(shared.clone()));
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
        bail!("another aciddog-env daemon is already running")
    }
    Ok(file)
}
#[cfg(not(unix))]
fn acquire_lock(_dirs: &Dirs) -> Result<std::fs::File> {
    bail!("the env daemon is only supported on Unix hosts")
}

impl Shared {
    pub fn config(&self) -> Result<Config> {
        Config::load(&self.dirs.config_file())
    }

    fn provider(&self, backend: &str, config: &Config) -> Result<Box<dyn Provider>> {
        Ok(match backend {
            "docker" => Box::new(DockerProvider::new(config.docker_bin.clone())),
            "vmlab" => Box::new(VmlabProvider::new(
                config.vmlab_bin.clone(),
                self.dirs.envs(),
            )),
            other => bail!("unknown backend {other:?}"),
        })
    }

    fn host_exec(&self, host: &str, config: &Config) -> Result<Box<dyn HostExec>> {
        if host == "local" {
            return Ok(Box::new(LocalExec));
        }
        let cfg = config
            .hosts
            .get(host)
            .with_context(|| format!("unknown host {host:?}"))?;
        Ok(Box::new(RemoteExec {
            rc: self.rc.clone(),
            machine: cfg.machine.clone(),
        }))
    }

    pub fn dispatch(self: &Arc<Self>, auth: &str, method: &str, p: &Value) -> Result<Value> {
        let admin = token::token_hash(auth) == token::token_hash(&self.admin_token);
        if method == "info" {
            return Ok(json!({"version": env!("CARGO_PKG_VERSION")}));
        }
        if admin {
            return self.admin_dispatch(method, p);
        }
        let cap = self.store.lock().unwrap().capability(auth)?;
        self.agent_dispatch(&cap, method, p)
    }

    fn admin_dispatch(self: &Arc<Self>, method: &str, p: &Value) -> Result<Value> {
        Ok(match method {
            "template.list" => {
                let config = self.config()?;
                json!({"templates": template_list(&config, None)})
            }
            "host.list" => {
                let config = self.config()?;
                json!({"hosts": config.hosts.iter().map(|(name, h)| json!({
                    "name": name, "machine": h.machine, "docker": h.docker, "vmlab": h.vmlab,
                })).collect::<Vec<_>>()})
            }
            "env.list" => {
                let envs = self.store.lock().unwrap().envs()?;
                json!({"environments": envs})
            }
            "env.destroy" => {
                let id = strp(p, "env")?;
                self.spawn_destroy(id.to_string())?;
                json!({"destroying": true})
            }
            "session.issue" => {
                let grant: EnvGrant =
                    serde_json::from_value(p.get("grant").cloned().context("grant is required")?)?;
                let config = self.config()?;
                for t in &grant.templates {
                    if !config.templates.contains_key(t) {
                        bail!("unknown environment template {t:?}")
                    }
                }
                let token = self.store.lock().unwrap().issue(
                    strp(p, "workspace")?,
                    strp(p, "agent")?,
                    p.get("instance").and_then(Value::as_str).map(str::to_owned),
                    grant,
                )?;
                json!({"token": token})
            }
            "session.revoke_agent" => {
                let workspace = strp(p, "workspace")?;
                let agent = strp(p, "agent")?;
                let revoked = self
                    .store
                    .lock()
                    .unwrap()
                    .revoke_agent_tokens(workspace, agent)?;
                let owned = self
                    .store
                    .lock()
                    .unwrap()
                    .owned_live(workspace, agent, None)?;
                for env in owned {
                    self.spawn_destroy(env.id)?;
                }
                json!({"revoked": revoked})
            }
            "session.revoke" => {
                let token = strp(p, "token")?;
                let cap = self.store.lock().unwrap().revoke_token(token)?;
                if let Some(cap) = &cap {
                    let owned = self.store.lock().unwrap().owned_live(
                        &cap.workspace,
                        &cap.agent,
                        cap.instance.as_deref(),
                    )?;
                    for env in owned {
                        self.spawn_destroy(env.id)?;
                    }
                }
                json!({"revoked": cap.is_some()})
            }
            _ => bail!("unknown administrator method {method}"),
        })
    }

    fn agent_dispatch(
        self: &Arc<Self>,
        cap: &Capability,
        method: &str,
        p: &Value,
    ) -> Result<Value> {
        Ok(match method {
            "env.templates" => {
                let config = self.config()?;
                json!({"templates": template_list(&config, Some(&cap.grant))})
            }
            "env.create" => self.create_env(cap, p)?,
            "env.list" => {
                let envs = self.store.lock().unwrap().owned_live(
                    &cap.workspace,
                    &cap.agent,
                    cap.instance.as_deref(),
                )?;
                json!({"environments": envs})
            }
            "env.status" => {
                let env = self.owned_env(cap, strp(p, "env")?)?;
                json!({"environment": env})
            }
            "env.destroy" => {
                let env = self.owned_env(cap, strp(p, "env")?)?;
                self.spawn_destroy(env.id)?;
                json!({"destroying": true})
            }
            _ => bail!("unknown agent method {method}"),
        })
    }

    /// An env owned by this capability's identity, matched by id or name.
    fn owned_env(&self, cap: &Capability, key: &str) -> Result<EnvRecord> {
        let store = self.store.lock().unwrap();
        let envs = store.envs()?;
        envs.into_iter()
            .filter(|e| {
                e.owner_workspace == cap.workspace
                    && e.owner_agent == cap.agent
                    && (cap.instance.is_none() || e.owner_instance == cap.instance)
            })
            .find(|e| e.id == key || e.name == key)
            .with_context(|| format!("unknown environment {key:?}"))
    }

    fn create_env(self: &Arc<Self>, cap: &Capability, p: &Value) -> Result<Value> {
        let config = self.config()?;
        let template = p.get("template").and_then(Value::as_str);
        let spec = match (template, p.get("spec")) {
            (Some(name), None) => {
                if !cap.grant.templates.iter().any(|t| t == name) {
                    bail!("template {name:?} is not granted to this agent")
                }
                config.resolve_template(name)?
            }
            (None, Some(raw)) => {
                if !cap.grant.arbitrary {
                    bail!("arbitrary environment specs are not granted to this agent")
                }
                config.resolve_arbitrary(raw)?
            }
            _ => bail!("env.create takes either a template or a spec"),
        };
        if spec.host != "local" {
            let host = config
                .hosts
                .get(&spec.host)
                .with_context(|| format!("unknown host {:?}", spec.host))?;
            let supported = match spec.backend.as_str() {
                "docker" => host.docker,
                "vmlab" => host.vmlab,
                _ => false,
            };
            if !supported {
                bail!("host {:?} does not provide {}", spec.host, spec.backend)
            }
            if spec.vnc || spec.vnc_port.is_some() {
                bail!("VNC endpoints on remote hosts are not supported")
            }
        }
        // Concurrency caps.
        {
            let store = self.store.lock().unwrap();
            let owned = store.owned_live(&cap.workspace, &cap.agent, cap.instance.as_deref())?;
            if owned.len() as u32 >= cap.grant.max_environments {
                bail!(
                    "environment limit reached ({} live)",
                    cap.grant.max_environments
                )
            }
            let live = store.live_envs()?;
            if live.len() as u32 >= config.max_environments {
                bail!(
                    "global environment limit reached ({})",
                    config.max_environments
                )
            }
            // vmlab labs collide on lab name — one live env per template.
            if spec.backend == "vmlab"
                && let Some(t) = template
                && live
                    .iter()
                    .any(|e| e.template.as_deref() == Some(t) && e.host == spec.host)
            {
                bail!("a live environment for vmlab template {t:?} already exists")
            }
        }
        let requested = p.get("name").and_then(Value::as_str);
        let name = match requested {
            Some(n) => {
                if !valid_slug(n) {
                    bail!("environment name must be a kebab-case slug")
                }
                n.to_string()
            }
            None => template.unwrap_or(&spec.backend).to_string(),
        };
        let mut suffix = [0u8; 2];
        rand::rng().fill_bytes(&mut suffix);
        let id = format!(
            "e{:02x}{:02x}{}",
            suffix[0],
            suffix[1],
            Utc::now().timestamp_micros() % 1_000_000
        );
        let ttl = cap
            .grant
            .ttl_minutes
            .into_iter()
            .chain(spec.ttl_minutes)
            .min();
        let env = EnvRecord {
            id: id.clone(),
            name: trim_slug(&format!("env-{name}-{}", &id[1..5])),
            template: template.map(str::to_owned),
            backend: spec.backend.clone(),
            host: spec.host.clone(),
            machine: None,
            spec_json: serde_json::to_string(&spec)?,
            provider_ref: None,
            status: EnvStatus::Creating,
            error: None,
            owner_workspace: cap.workspace.clone(),
            owner_agent: cap.agent.clone(),
            owner_instance: cap.instance.clone(),
            created_at: Utc::now().to_rfc3339(),
            expires_at: ttl.map(|m| Utc::now().timestamp() + (m as i64) * 60),
            destroyed_at: None,
        };
        self.store.lock().unwrap().insert_env(&env)?;
        let shared = self.clone();
        let spec_clone = spec.clone();
        let env_clone = env.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = shared.run_create(&env_clone, &spec_clone) {
                tracing::warn!(env=%env_clone.id, "environment create failed: {error:#}");
                let _ = shared.mark_error(&env_clone.id, &format!("{error:#}"));
            }
        });
        Ok(json!({"environment": env}))
    }

    /// The blocking creation flow: provider create → register machine →
    /// grant it to the owner → mark ready.
    fn run_create(self: &Arc<Self>, env: &EnvRecord, spec: &ResolvedSpec) -> Result<()> {
        let config = self.config()?;
        let provider = self.provider(&spec.backend, &config)?;
        let exec = self.host_exec(&spec.host, &config)?;
        let (provider_ref, connect) = provider.create(exec.as_ref(), env, spec)?;
        {
            let mut updated = env.clone();
            updated.provider_ref = Some(provider_ref.clone());
            self.store.lock().unwrap().update_env(&updated)?;
        }
        if let Err(error) = self.register(env, spec, &provider_ref, connect) {
            // Registration failed — tear the environment back down.
            let _ = provider.destroy(exec.as_ref(), &{
                let mut e = env.clone();
                e.provider_ref = Some(provider_ref);
                e
            });
            return Err(error);
        }
        Ok(())
    }

    fn register(
        self: &Arc<Self>,
        env: &EnvRecord,
        spec: &ResolvedSpec,
        provider_ref: &str,
        connect: ConnectSpec,
    ) -> Result<()> {
        let via = if spec.host == "local" {
            None
        } else {
            Some(self.config()?.hosts[&spec.host].machine.clone())
        };
        self.rc.add_command_machine(
            &env.name,
            &format!("{} ({})", env.name, env.backend),
            &connect.argv,
            connect.cwd.as_deref(),
            &connect.env,
            via.as_deref(),
            connect.vnc.clone(),
            &spec.blocked_commands,
        )?;
        self.rc.session_grant(
            &env.owner_workspace,
            &env.owner_agent,
            env.owner_instance.as_deref(),
            json!({
                "machine": env.name,
                "interactive": true,
                "vnc": connect.vnc.is_some(),
            }),
        )?;
        let mut updated = env.clone();
        updated.machine = Some(env.name.clone());
        updated.provider_ref = Some(provider_ref.to_string());
        updated.status = EnvStatus::Ready;
        self.store.lock().unwrap().update_env(&updated)?;
        Ok(())
    }

    fn mark_error(&self, id: &str, message: &str) -> Result<()> {
        let Some(mut env) = self.store.lock().unwrap().env(id)? else {
            return Ok(());
        };
        env.status = EnvStatus::Error;
        env.error = Some(message.into());
        self.store.lock().unwrap().update_env(&env)?;
        Ok(())
    }

    fn spawn_destroy(self: &Arc<Self>, id: String) -> Result<()> {
        let Some(mut env) = self.store.lock().unwrap().env(&id)? else {
            bail!("unknown environment {id:?}")
        };
        if env.status == EnvStatus::Destroyed {
            return Ok(());
        }
        env.status = EnvStatus::Destroying;
        self.store.lock().unwrap().update_env(&env)?;
        let shared = self.clone();
        tokio::task::spawn_blocking(move || {
            if let Err(error) = shared.run_destroy(&env) {
                tracing::warn!(env=%env.id, "environment destroy failed: {error:#}");
                let _ = shared.mark_error(&env.id, &format!("destroy failed: {error:#}"));
            }
        });
        Ok(())
    }

    pub fn run_destroy(self: &Arc<Self>, env: &EnvRecord) -> Result<()> {
        let config = self.config()?;
        let spec = env.context()?;
        let provider = self.provider(&spec.backend, &config)?;
        let exec = self.host_exec(&spec.host, &config)?;
        provider.destroy(exec.as_ref(), env)?;
        if let Some(machine) = &env.machine
            && let Err(error) = self.rc.delete_machine(machine)
        {
            tracing::warn!(env=%env.id, %machine, "machine delete failed: {error:#}");
        }
        let mut updated = env.clone();
        updated.status = EnvStatus::Destroyed;
        updated.destroyed_at = Some(Utc::now().to_rfc3339());
        self.store.lock().unwrap().update_env(&updated)?;
        Ok(())
    }
}

fn template_list(config: &Config, grant: Option<&EnvGrant>) -> Vec<Value> {
    config
        .templates
        .values()
        .filter(|t| grant.is_none_or(|g| g.templates.iter().any(|n| n == &t.name)))
        .map(|t| {
            json!({
                "name": t.name,
                "backend": t.backend,
                "host": t.host,
                "image": t.image,
                "vm": t.vm,
                "vnc": t.vnc || t.vnc_port.is_some(),
                "ttl_minutes": t.ttl_minutes,
            })
        })
        .collect()
}

/// Reap expired environments every 30 seconds.
async fn reaper(shared: Arc<Shared>) {
    loop {
        tokio::time::sleep(Duration::from_secs(30)).await;
        let now = Utc::now().timestamp();
        let expired = {
            let store = shared.store.lock().unwrap();
            match store.envs() {
                Ok(envs) => envs
                    .into_iter()
                    .filter(|e| e.status.is_live() && e.expires_at.is_some_and(|at| at <= now))
                    .collect::<Vec<_>>(),
                Err(_) => continue,
            }
        };
        for env in expired {
            tracing::info!(env=%env.id, "environment TTL expired");
            let _ = shared.spawn_destroy(env.id);
        }
    }
}

/// Startup reconcile: re-adopt environments whose backing is still alive,
/// destroy the rest (including anything stuck mid-create).
fn reconcile(shared: &Arc<Shared>) {
    let envs = match shared.store.lock().unwrap().live_envs() {
        Ok(envs) => envs,
        Err(_) => return,
    };
    for env in envs {
        let alive = env.status == EnvStatus::Ready
            && shared
                .config()
                .and_then(|config| {
                    let spec = env.context()?;
                    let provider = shared.provider(&spec.backend, &config)?;
                    let exec = shared.host_exec(&spec.host, &config)?;
                    provider.alive(exec.as_ref(), &env)
                })
                .unwrap_or(false);
        if alive {
            tracing::info!(env=%env.id, "re-adopted live environment");
            continue;
        }
        tracing::info!(env=%env.id, status=?env.status, "reconciling stale environment");
        let shared = shared.clone();
        std::thread::spawn(move || {
            let _ = shared.run_destroy(&env);
        });
    }
}

fn trim_slug(value: &str) -> String {
    let cleaned: String = value
        .chars()
        .map(|c| {
            if c.is_ascii_uppercase() {
                c.to_ascii_lowercase()
            } else if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' {
                c
            } else {
                '-'
            }
        })
        .collect();
    cleaned.chars().take(64).collect()
}

fn strp<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p.get(k)
        .and_then(Value::as_str)
        .with_context(|| format!("{k} is required"))
}
