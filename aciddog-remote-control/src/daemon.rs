#![cfg_attr(windows, allow(dead_code))]

use std::{
    collections::{HashMap, VecDeque},
    fs::OpenOptions,
    io::Write,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, bail};
use base64::Engine;
use chrono::Utc;
use regex::Regex;
use serde_json::{Value, json};
use tokio::{
    net::TcpListener,
    sync::{Notify, mpsc},
};
use tokio_tungstenite::accept_async;

use crate::{
    cli::DaemonArgs,
    crypto::{self, MasterKey},
    dirs::Dirs,
    endpoint,
    model::{Capability, CommandConfig, Grant, MachineKind, ShellSnapshot, SshConfig, VncEndpoint},
    protocol::{Message, PairCode},
    pty,
    store::Store,
    vnc,
};

pub struct Shared {
    pub store: Mutex<Store>,
    pub dirs: Dirs,
    pub admin_token: String,
    /// Why the daemon is running locked despite a configured master key
    /// (malformed value / unreadable key file). Surfaced via `info` so the
    /// Settings UI can explain — a config typo must degrade to locked mode,
    /// not a crash loop that never writes admin.token.
    key_error: Option<String>,
    daemon_private: Vec<u8>,
    daemon_public: Vec<u8>,
    public_url: String,
    active: Mutex<HashMap<String, mpsc::UnboundedSender<Message>>>,
    elevated_active: Mutex<HashMap<String, mpsc::UnboundedSender<Message>>>,
    active_platform: Mutex<HashMap<String, String>>,
    outbound: Mutex<HashMap<String, String>>,
    shells: Mutex<HashMap<String, ShellState>>,
    local_ptys: pty::Ptys,
    changed: Notify,
}

struct ShellState {
    snapshot: ShellSnapshot,
    owner: String,
    buffer: VecDeque<u8>,
    base_cursor: u64,
    transcript: PathBuf,
    privilege_secret_sent: bool,
}

pub fn run(dirs: Dirs, args: DaemonArgs) -> Result<()> {
    dirs.ensure()?;
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "aciddog_remote_control=info".into()),
        )
        .init();
    let (master, key_error) = match MasterKey::from_env() {
        Ok(master) => (master, None),
        Err(error) => {
            tracing::error!("invalid remote-control master key — running locked: {error:#}");
            (None, Some(format!("{error:#}")))
        }
    };
    let mut store = Store::open(&dirs.database(), master)?;
    let (private, public) = daemon_keys(&mut store)?;
    let admin_token = ensure_admin_token(&dirs)?;
    let shared = Arc::new(Shared {
        store: Mutex::new(store),
        dirs: dirs.clone(),
        admin_token,
        key_error,
        daemon_private: private,
        daemon_public: public,
        public_url: args.public_url,
        active: Mutex::new(HashMap::new()),
        elevated_active: Mutex::new(HashMap::new()),
        active_platform: Mutex::new(HashMap::new()),
        outbound: Mutex::new(HashMap::new()),
        shells: Mutex::new(HashMap::new()),
        local_ptys: pty::map(),
        changed: Notify::new(),
    });
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let (events_tx, events_rx) = mpsc::unbounded_channel();
        tokio::spawn(pty_events(shared.clone(), events_rx));
        let local = crate::local::serve(shared.clone(), events_tx.clone());
        let native = serve_native(shared.clone(), args.native_listen);
        tokio::select! {r=local=>r,r=native=>r}
    })
}

fn daemon_keys(store: &mut Store) -> Result<(Vec<u8>, Vec<u8>)> {
    if store.locked() {
        return Ok((Vec::new(), Vec::new()));
    }
    if let Some(bytes) = store.encrypted_setting("daemon_noise_key")?
        && bytes.len() == 64
    {
        return Ok((bytes[..32].to_vec(), bytes[32..].to_vec()));
    }
    let pair = snow::Builder::new(crate::protocol::NOISE.parse()?).generate_keypair()?;
    let mut all = pair.private.clone();
    all.extend(&pair.public);
    store.set_encrypted_setting("daemon_noise_key", &all)?;
    Ok((pair.private, pair.public))
}
fn ensure_admin_token(dirs: &Dirs) -> Result<String> {
    if let Ok(v) = std::fs::read_to_string(dirs.admin_token())
        && !v.trim().is_empty()
    {
        return Ok(v.trim().into());
    }
    let token = crypto::random_token();
    crypto::write_private(&dirs.admin_token(), format!("{token}\n").as_bytes())?;
    Ok(token)
}

async fn serve_native(shared: Arc<Shared>, addr: String) -> Result<()> {
    let listener = TcpListener::bind(&addr).await?;
    tracing::info!(%addr,"native endpoint listener");
    loop {
        let (stream, peer) = listener.accept().await?;
        let shared = shared.clone();
        tokio::spawn(async move {
            if let Err(e) = native_connection(shared, stream).await {
                tracing::warn!(%peer,"native endpoint: {e:#}")
            }
        });
    }
}
async fn native_connection(shared: Arc<Shared>, stream: tokio::net::TcpStream) -> Result<()> {
    if shared.daemon_private.is_empty() {
        bail!("daemon is locked")
    }
    let mut ws = accept_async(stream).await?;
    let (mut noise, remote) =
        endpoint::responder_handshake(&mut ws, &shared.daemon_private).await?;
    let remote_b64 = base64::engine::general_purpose::STANDARD.encode(&remote);
    match endpoint::recv_encrypted(&mut ws, &mut noise).await? {
        Message::Pair { token, name, .. } => {
            let machine = {
                let store = shared.store.lock().unwrap();
                store.consume_pairing(&token)?;
                store.upsert_native(&name, &remote_b64)?
            };
            endpoint::send_encrypted(&mut ws, &mut noise, &Message::Accepted).await?;
            tracing::info!(machine=%machine.name,fingerprint=%crypto::fingerprint(&remote),"endpoint awaiting approval");
            Ok(())
        }
        Message::Connect {
            name,
            platform,
            elevation_helper,
            ..
        } => {
            let machine = {
                let store = shared.store.lock().unwrap();
                let machine = store
                    .machine_by_key(&remote_b64)?
                    .context("unregistered endpoint key")?;
                if machine.name != name || !machine.approved {
                    bail!("endpoint is not approved")
                };
                store.touch(&name)?;
                machine
            };
            let (tx, mut rx) = mpsc::unbounded_channel();
            let selected = if elevation_helper {
                &shared.elevated_active
            } else {
                &shared.active
            };
            {
                let mut active = selected.lock().unwrap();
                if active.contains_key(&name) {
                    bail!("endpoint already connected")
                }
                active.insert(name.clone(), tx);
            }
            if !elevation_helper {
                shared
                    .active_platform
                    .lock()
                    .unwrap()
                    .insert(name.clone(), platform);
            }
            endpoint::send_encrypted(&mut ws, &mut noise, &Message::Accepted).await?;
            shared.changed.notify_waiters();
            let result=async{loop{tokio::select!{Some(out)=rx.recv()=>endpoint::send_encrypted(&mut ws,&mut noise,&out).await?,incoming=endpoint::recv_encrypted(&mut ws,&mut noise)=>handle_native_event(&shared,&machine.name,incoming?).await?}}#[allow(unreachable_code)]Ok::<(),anyhow::Error>(())}.await;
            selected.lock().unwrap().remove(&name);
            if !elevation_helper {
                shared.active_platform.lock().unwrap().remove(&name);
            }
            shared.changed.notify_waiters();
            result
        }
        _ => bail!("expected pair or connect hello"),
    }
}
async fn outbound_connection(shared: Arc<Shared>, name: &str, url: &str) -> Result<()> {
    let machine = shared
        .store
        .lock()
        .unwrap()
        .machine(name)?
        .context("unknown machine")?;
    if machine.kind != MachineKind::Native || !machine.approved {
        bail!("machine is not an approved native endpoint")
    }
    let remote = base64::engine::general_purpose::STANDARD.decode(
        machine
            .public_key
            .as_deref()
            .context("native machine has no public key")?,
    )?;
    let (ws, _) = tokio_tungstenite::connect_async(url).await?;
    let (mut ws, mut noise) =
        endpoint::initiator_handshake(ws, &shared.daemon_private, &remote).await?;
    let (platform, elevation_helper) = match endpoint::recv_encrypted(&mut ws, &mut noise).await? {
        Message::Connect {
            name: hello,
            platform,
            elevation_helper,
            ..
        } if hello == name => (platform, elevation_helper),
        _ => bail!("unexpected endpoint identity"),
    };
    let (tx, mut rx) = mpsc::unbounded_channel();
    let selected = if elevation_helper {
        &shared.elevated_active
    } else {
        &shared.active
    };
    {
        let mut active = selected.lock().unwrap();
        if active.contains_key(name) {
            bail!("endpoint already connected")
        }
        active.insert(name.into(), tx);
    }
    if !elevation_helper {
        shared
            .active_platform
            .lock()
            .unwrap()
            .insert(name.into(), platform);
    }
    endpoint::send_encrypted(&mut ws, &mut noise, &Message::Accepted).await?;
    shared.changed.notify_waiters();
    let result=async{loop{tokio::select!{Some(out)=rx.recv()=>endpoint::send_encrypted(&mut ws,&mut noise,&out).await?,incoming=endpoint::recv_encrypted(&mut ws,&mut noise)=>handle_native_event(&shared,name,incoming?).await?}}#[allow(unreachable_code)]Ok::<(),anyhow::Error>(())}.await;
    selected.lock().unwrap().remove(name);
    if !elevation_helper {
        shared.active_platform.lock().unwrap().remove(name);
    }
    shared.changed.notify_waiters();
    result
}
async fn handle_native_event(shared: &Arc<Shared>, machine: &str, message: Message) -> Result<()> {
    match message {
        Message::Output { shell, data } => append_output(shared, &shell, &data)?,
        Message::Exit { shell, code } => mark_exit(shared, &shell, code)?,
        Message::Error { message } => tracing::warn!(%machine,%message),
        _ => {}
    }
    Ok(())
}

async fn pty_events(shared: Arc<Shared>, mut events: mpsc::UnboundedReceiver<pty::PtyEvent>) {
    while let Some(event) = events.recv().await {
        match event {
            pty::PtyEvent::Output { shell, data } => {
                let _ = maybe_inject_privilege_secret(&shared, &shell, &data);
                let data = match redact_output(&shared, &shell, &data) {
                    Ok(redacted) => redacted,
                    Err(error) => {
                        tracing::warn!(%shell, "could not redact shell output: {error:#}");
                        data
                    }
                };
                let _ = append_output(&shared, &shell, &data);
            }
            pty::PtyEvent::Exit { shell, code } => {
                shared.local_ptys.lock().unwrap().remove(&shell);
                let _ = mark_exit(&shared, &shell, code);
                prune_transcripts(&shared);
            }
        }
    }
}
fn redact_output(shared: &Shared, shell: &str, input: &[u8]) -> Result<Vec<u8>> {
    let mut data = input.to_vec();
    let machine_name = match shared.shells.lock().unwrap().get(shell) {
        Some(state) => state.snapshot.machine.clone(),
        None => return Ok(data),
    };
    let machine = shared
        .store
        .lock()
        .unwrap()
        .machine(&machine_name)?
        .context("machine removed")?;
    if machine.kind != MachineKind::Ssh {
        return Ok(data);
    }
    for name in ["password", "passphrase", "elevation_secret"] {
        if let Some(secret) = shared.store.lock().unwrap().secret(&machine.id, name)?
            && !secret.is_empty()
        {
            data = replace_bytes(&data, &secret, b"[REDACTED]");
        }
    }
    Ok(data)
}
fn replace_bytes(input: &[u8], needle: &[u8], replacement: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(input.len());
    let mut cursor = 0;
    while cursor < input.len() {
        if input[cursor..].starts_with(needle) {
            output.extend_from_slice(replacement);
            cursor += needle.len();
        } else {
            output.push(input[cursor]);
            cursor += 1;
        }
    }
    output
}
fn maybe_inject_privilege_secret(shared: &Shared, shell: &str, data: &[u8]) -> Result<()> {
    let (machine_name, elevated, already) = {
        let shells = shared.shells.lock().unwrap();
        let Some(s) = shells.get(shell) else {
            return Ok(());
        };
        (
            s.snapshot.machine.clone(),
            s.snapshot.elevated,
            s.privilege_secret_sent,
        )
    };
    if !elevated || already {
        return Ok(());
    }
    let machine = shared
        .store
        .lock()
        .unwrap()
        .machine(&machine_name)?
        .context("machine removed")?;
    let Some(cfg) = machine.ssh.as_ref() else {
        return Ok(());
    };
    let text = String::from_utf8_lossy(data);
    let prompt = match cfg.elevation_profile.as_deref() {
        Some("sudo") => "[aciddog-sudo]".to_string(),
        Some("enable") => cfg
            .enable_prompt
            .clone()
            .unwrap_or_else(|| "(?i)password[: ]".into()),
        _ => return Ok(()),
    };
    let matched = if cfg.elevation_profile.as_deref() == Some("sudo") {
        text.contains(&prompt)
    } else {
        Regex::new(&prompt)?.is_match(&text)
    };
    if !matched {
        return Ok(());
    }
    let secret = shared
        .store
        .lock()
        .unwrap()
        .secret(&machine.id, "elevation_secret")?
        .context("elevation secret missing")?;
    if let Some(handle) = shared.local_ptys.lock().unwrap().get(shell) {
        let mut line = secret;
        line.push(b'\n');
        handle.input(&line)?;
        shared
            .shells
            .lock()
            .unwrap()
            .get_mut(shell)
            .unwrap()
            .privilege_secret_sent = true;
    }
    Ok(())
}
fn append_output(shared: &Shared, shell: &str, data: &[u8]) -> Result<()> {
    let mut shells = shared.shells.lock().unwrap();
    let Some(state) = shells.get_mut(shell) else {
        return Ok(());
    };
    append_transcript(&state.transcript, "output", data)?;
    state.buffer.extend(data);
    while state.buffer.len() > 1024 * 1024 {
        state.buffer.pop_front();
        state.base_cursor += 1;
    }
    state.snapshot.cursor = state.base_cursor + state.buffer.len() as u64;
    shared.changed.notify_waiters();
    Ok(())
}
fn mark_exit(shared: &Shared, shell: &str, code: Option<i32>) -> Result<()> {
    let mut shells = shared.shells.lock().unwrap();
    if let Some(state) = shells.get_mut(shell) {
        state.snapshot.exited = true;
        state.snapshot.exit_code = code;
        append_transcript(
            &state.transcript,
            "exit",
            serde_json::to_string(&code)?.as_bytes(),
        )?;
    }
    shared.changed.notify_waiters();
    Ok(())
}
fn append_transcript(path: &PathBuf, kind: &str, data: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    writeln!(
        file,
        "{}",
        json!({"at":Utc::now().to_rfc3339(),"kind":kind,"data":base64::engine::general_purpose::STANDARD.encode(data)})
    )?;
    Ok(())
}

impl Shared {
    pub fn dispatch(
        self: &Arc<Self>,
        auth: &str,
        method: &str,
        p: &Value,
        events: &mpsc::UnboundedSender<pty::PtyEvent>,
    ) -> Result<Value> {
        let admin = crypto::token_hash(auth) == crypto::token_hash(&self.admin_token);
        if method == "info" {
            return Ok(
                json!({"version":env!("CARGO_PKG_VERSION"),"locked":self.store.lock().unwrap().locked(),"key_error":self.key_error,"fingerprint":if self.daemon_public.is_empty(){None}else{Some(crypto::fingerprint(&self.daemon_public))},"public_key":base64::engine::general_purpose::STANDARD.encode(&self.daemon_public)}),
            );
        }
        if admin {
            return self.admin_dispatch(method, p);
        }
        let cap = self.store.lock().unwrap().capability(auth)?;
        self.agent_dispatch(auth, &cap, method, p, events)
    }
    fn admin_dispatch(self: &Arc<Self>, method: &str, p: &Value) -> Result<Value> {
        Ok(match method {
            "pair.create" => {
                let (token, expires_at) = self.store.lock().unwrap().create_pairing()?;
                let url = p
                    .get("url")
                    .and_then(Value::as_str)
                    .unwrap_or(&self.public_url);
                let parsed = url::Url::parse(url)?;
                if !matches!(parsed.scheme(), "ws" | "wss") {
                    bail!("pairing URL must use ws or wss")
                };
                let code = PairCode {
                    url: url.into(),
                    public_key: base64::engine::general_purpose::STANDARD
                        .encode(&self.daemon_public),
                    token,
                    expires_at,
                };
                json!({"code":base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(serde_json::to_vec(&code)?),"expires_at":expires_at,"fingerprint":crypto::fingerprint(&self.daemon_public)})
            }
            // Non-consuming validation for the bridge's endpoint-binary
            // download route; `endpoint pair` still consumes the token.
            "pair.check" => {
                self.store
                    .lock()
                    .unwrap()
                    .check_pairing(strp(p, "token")?)?;
                json!({"ok":true})
            }
            "pair.approve" => {
                self.store.lock().unwrap().approve(strp(p, "machine")?)?;
                json!({"approved":true})
            }
            // One-shot SSH push-install of a native endpoint: download the
            // binary from the bridge, pair, install the systemd service, and
            // auto-approve the endpoint on success. The password only ever
            // reaches ssh through the askpass env — never argv, never logs.
            "endpoint.install_ssh" => {
                let request = SshInstallRequest {
                    host: strp(p, "host")?.into(),
                    port: p.get("port").and_then(Value::as_u64).unwrap_or(22) as u16,
                    username: strp(p, "username")?.into(),
                    password: strp(p, "password")?.into(),
                    host_key: strp(p, "host_key")?.into(),
                    name: strp(p, "name")?.into(),
                    download_url: strp(p, "download_url")?.into(),
                    code: strp(p, "code")?.into(),
                    service: p.get("service").and_then(Value::as_bool).unwrap_or(true),
                };
                if !crate::model::valid_slug(&request.name) {
                    bail!("machine name must be a kebab-case slug")
                }
                validate_host_key(&request.host_key)?;
                let name = request.name.clone();
                let outcome =
                    tokio::task::block_in_place(|| run_ssh_install(&self.dirs, &request))?;
                if outcome.paired {
                    self.store.lock().unwrap().approve(&name)?;
                    self.changed.notify_waiters();
                }
                json!({"paired":outcome.paired,"output_tail":outcome.tail})
            }
            "machine.list" => json!({"machines":self.machine_list()?}),
            "machine.delete" => {
                let machine = strp(p, "machine")?;
                self.outbound.lock().unwrap().remove(machine);
                self.active.lock().unwrap().remove(machine);
                self.elevated_active.lock().unwrap().remove(machine);
                self.active_platform.lock().unwrap().remove(machine);
                let shells = self
                    .shells
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, state)| state.snapshot.machine == machine)
                    .map(|(id, _)| id.clone())
                    .collect::<Vec<_>>();
                for shell in shells {
                    self.close_shell(&shell);
                }
                {
                    let store = self.store.lock().unwrap();
                    store.remove_grants_for_machine(machine)?;
                    store.delete_machine(machine)?;
                }
                json!({"deleted":true})
            }
            "machine.connect" => {
                let name = strp(p, "machine")?.to_string();
                let url = strp(p, "url")?.to_string();
                let already_connecting = self
                    .outbound
                    .lock()
                    .unwrap()
                    .insert(name.clone(), url.clone())
                    .as_ref()
                    == Some(&url);
                if already_connecting {
                    return Ok(json!({"connecting":true,"already_connecting":true}));
                }
                let shared = self.clone();
                tokio::spawn(async move {
                    loop {
                        if shared.outbound.lock().unwrap().get(&name) != Some(&url) {
                            break;
                        }
                        let registered = shared
                            .store
                            .lock()
                            .unwrap()
                            .machine(&name)
                            .ok()
                            .flatten()
                            .is_some_and(|machine| {
                                machine.kind == MachineKind::Native && machine.approved
                            });
                        if !registered {
                            break;
                        }
                        if let Err(error) = outbound_connection(shared.clone(), &name, &url).await {
                            tracing::warn!(machine=%name,"outbound endpoint: {error:#}")
                        }
                        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                    }
                    if shared.outbound.lock().unwrap().get(&name) == Some(&url) {
                        shared.outbound.lock().unwrap().remove(&name);
                    }
                });
                json!({"connecting":true})
            }
            "machine.probe_ssh" => probe_ssh(
                strp(p, "host")?,
                p.get("port").and_then(Value::as_u64).unwrap_or(22) as u16,
            )?,
            "machine.add_ssh" => {
                let cfg: SshConfig =
                    serde_json::from_value(p.get("ssh").cloned().context("ssh is required")?)?;
                validate_host_key(&cfg.host_key)?;
                let blocked = strings(p, "blocked_commands")?;
                for pattern in &blocked {
                    Regex::new(pattern)?;
                }
                let mut secrets = Vec::new();
                for k in ["password", "private_key", "passphrase", "elevation_secret"] {
                    if let Some(v) = p.get(k).and_then(Value::as_str).filter(|v| !v.is_empty()) {
                        secrets.push((k.to_string(), v.to_string()));
                    }
                }
                let machine = self.store.lock().unwrap().add_ssh(
                    strp(p, "name")?,
                    p.get("display_name")
                        .and_then(Value::as_str)
                        .unwrap_or(strp(p, "name")?),
                    &cfg,
                    &secrets,
                    &blocked,
                )?;
                serde_json::to_value(machine)?
            }
            "machine.add_command" => {
                let cfg: CommandConfig = serde_json::from_value(
                    p.get("command").cloned().context("command is required")?,
                )?;
                if let Some(via) = &cfg.via {
                    let host = self
                        .store
                        .lock()
                        .unwrap()
                        .machine(via)?
                        .with_context(|| format!("via machine {via} not found"))?;
                    if host.kind != MachineKind::Ssh {
                        bail!("via machine must be an SSH machine")
                    }
                }
                for (key, _) in &cfg.env {
                    if key.is_empty()
                        || !key.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                    {
                        bail!("invalid environment variable name {key:?}")
                    }
                }
                let vnc: Option<VncEndpoint> = p
                    .get("vnc")
                    .filter(|v| !v.is_null())
                    .cloned()
                    .map(serde_json::from_value)
                    .transpose()?;
                if vnc.is_some() && cfg.via.is_some() {
                    bail!("VNC endpoints on remote (via) machines are not supported")
                }
                let machine = self.store.lock().unwrap().add_command(
                    strp(p, "name")?,
                    p.get("display_name")
                        .and_then(Value::as_str)
                        .unwrap_or(strp(p, "name")?),
                    &cfg,
                    vnc.as_ref(),
                    &strings(p, "blocked_commands")?,
                )?;
                serde_json::to_value(machine)?
            }
            "session.grant" => {
                let grant: Grant =
                    serde_json::from_value(p.get("grant").cloned().context("grant is required")?)?;
                let granted = self.store.lock().unwrap().append_grant(
                    strp(p, "workspace")?,
                    strp(p, "agent")?,
                    p.get("instance").and_then(Value::as_str),
                    grant,
                )?;
                json!({"granted":granted})
            }
            "session.issue" => {
                let grants: Vec<Grant> =
                    serde_json::from_value(p.get("grants").cloned().unwrap_or_else(|| json!([])))?;
                let token = self.store.lock().unwrap().issue(
                    strp(p, "workspace")?,
                    strp(p, "agent")?,
                    p.get("instance").and_then(Value::as_str).map(str::to_owned),
                    grants,
                )?;
                json!({"token":token})
            }
            "session.revoke_agent" => {
                let hashes = self
                    .store
                    .lock()
                    .unwrap()
                    .revoke_agent_tokens(strp(p, "workspace")?, strp(p, "agent")?)?;
                let shells = self
                    .shells
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, state)| hashes.contains(&state.owner))
                    .map(|(id, _)| id.clone())
                    .collect::<Vec<_>>();
                for shell in shells {
                    self.close_shell(&shell);
                }
                json!({"revoked":hashes.len()})
            }
            "session.revoke" => {
                json!({"revoked":self.store.lock().unwrap().revoke_token(strp(p,"token")?)?})
            }
            "transcript.list" => json!({"transcripts":self.transcript_list()?}),
            "transcript.read" => {
                let id = strp(p, "id")?;
                uuid::Uuid::parse_str(id).context("invalid transcript id")?;
                let path = self.dirs.transcripts().join(format!("{id}.jsonl"));
                json!({"id":id,"content":std::fs::read_to_string(path)?})
            }
            "transcript.delete" => {
                let id = strp(p, "id")?;
                uuid::Uuid::parse_str(id).context("invalid transcript id")?;
                if self
                    .shells
                    .lock()
                    .unwrap()
                    .get(id)
                    .is_some_and(|state| !state.snapshot.exited)
                {
                    bail!("active shell transcripts cannot be deleted")
                }
                let removed =
                    match std::fs::remove_file(self.dirs.transcripts().join(format!("{id}.jsonl")))
                    {
                        Ok(()) => true,
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
                        Err(error) => return Err(error.into()),
                    };
                json!({"deleted":removed})
            }
            _ => bail!("unknown administrator method {method}"),
        })
    }
    fn agent_dispatch(
        &self,
        auth: &str,
        cap: &Capability,
        method: &str,
        p: &Value,
        events: &mpsc::UnboundedSender<pty::PtyEvent>,
    ) -> Result<Value> {
        Ok(match method {
            "machine.list" => {
                let allowed = cap
                    .grants
                    .iter()
                    .map(|g| g.machine.as_str())
                    .collect::<std::collections::HashSet<_>>();
                json!({"machines":self.machine_list()?.into_iter().filter(|m|allowed.contains(m["name"].as_str().unwrap_or(""))).collect::<Vec<_>>()})
            }
            "shell.open" => self.open_shell(auth, cap, p, events)?,
            "shell.exec" => {
                let shell = strp(p, "shell")?;
                let command = strp(p, "command")?;
                self.authorize_shell(auth, shell)?;
                let (machine, grant) = self.shell_grant(cap, shell)?;
                if let Err(error) = self.check_command(&machine, &grant, command) {
                    self.audit_input(shell, command.as_bytes(), "blocked")?;
                    return Err(error);
                }
                let input = if p.get("close").and_then(Value::as_bool).unwrap_or(false) {
                    format!(
                        "{command}; __rc=$?; printf '\\n[aciddog-exit:%s]\\n' \"$__rc\"; exit \"$__rc\"\n"
                    )
                } else {
                    format!("{command}\n")
                };
                self.send_input(shell, input.as_bytes())?;
                self.audit_input(shell, command.as_bytes(), "command")?;
                json!({"accepted":true})
            }
            "shell.send" => {
                let shell = strp(p, "shell")?;
                self.authorize_shell(auth, shell)?;
                let (_, grant) = self.shell_grant(cap, shell)?;
                if p.get("raw").and_then(Value::as_bool).unwrap_or(false) && !grant.interactive {
                    bail!("raw interactive PTY access is not granted")
                };
                let data = base64::engine::general_purpose::STANDARD.decode(strp(p, "data")?)?;
                if !p.get("raw").and_then(Value::as_bool).unwrap_or(false) {
                    let machine = self
                        .shells
                        .lock()
                        .unwrap()
                        .get(shell)
                        .context("unknown shell")?
                        .snapshot
                        .machine
                        .clone();
                    let m = self
                        .store
                        .lock()
                        .unwrap()
                        .machine(&machine)?
                        .context("machine removed")?;
                    let text = String::from_utf8_lossy(&data);
                    if let Err(error) = self.check_command(&m, &grant, text.trim_end()) {
                        self.audit_input(shell, &data, "blocked")?;
                        return Err(error);
                    }
                }
                self.send_input(shell, &data)?;
                self.audit_input(shell, &data, "input")?;
                json!({"accepted":true})
            }
            "shell.read" => self.read_shell(
                auth,
                strp(p, "shell")?,
                p.get("cursor").and_then(Value::as_u64).unwrap_or(0),
            )?,
            "shell.resize" => {
                let shell = strp(p, "shell")?;
                self.authorize_shell(auth, shell)?;
                let cols = u16p(p, "cols")?;
                let rows = u16p(p, "rows")?;
                self.resize(shell, cols, rows)?;
                self.audit_input(shell, format!("{cols}x{rows}").as_bytes(), "resize")?;
                json!({"resized":true})
            }
            "shell.close" => {
                let shell = strp(p, "shell")?;
                self.authorize_shell(auth, shell)?;
                self.audit_input(shell, b"", "close")?;
                self.close_shell(shell);
                json!({"closed":true})
            }
            "vnc.screenshot" => {
                let machine = self.vnc_machine(cap, strp(p, "machine")?)?;
                let endpoint = machine.vnc.context("machine has no VNC endpoint")?;
                let mut client = vnc::VncClient::connect(&endpoint)?;
                let rgb = client.screenshot()?;
                let (width, height) = (client.width, client.height);
                let dir = self.dirs.screenshots();
                std::fs::create_dir_all(&dir)?;
                let path = dir.join(format!(
                    "{}-{}.png",
                    machine.name,
                    Utc::now().format("%Y%m%dT%H%M%S%3f")
                ));
                write_png(&path, width, height, &rgb)?;
                json!({"path":path.display().to_string(),"width":width,"height":height})
            }
            "vnc.input" => {
                let machine = self.vnc_machine(cap, strp(p, "machine")?)?;
                let endpoint = machine.vnc.context("machine has no VNC endpoint")?;
                let events_list = p
                    .get("events")
                    .and_then(Value::as_array)
                    .context("events is required")?;
                let mut client = vnc::VncClient::connect(&endpoint)?;
                for event in events_list {
                    apply_vnc_event(&mut client, event)?;
                }
                json!({"done":true,"events":events_list.len()})
            }
            _ => bail!("unknown agent method {method}"),
        })
    }
    fn machine_list(&self) -> Result<Vec<Value>> {
        let online = self
            .active
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        let elevation_online = self
            .elevated_active
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect::<std::collections::HashSet<_>>();
        Ok(self
            .store
            .lock()
            .unwrap()
            .machines()?
            .into_iter()
            .map(|mut m| {
                m.online = online.contains(&m.name) || m.kind != MachineKind::Native;
                let elevated = elevation_online.contains(&m.name);
                let mut value = serde_json::to_value(m).unwrap_or(Value::Null);
                value["elevation_online"] = json!(elevated);
                value
            })
            .collect())
    }
    fn open_shell(
        &self,
        auth: &str,
        cap: &Capability,
        p: &Value,
        events: &mpsc::UnboundedSender<pty::PtyEvent>,
    ) -> Result<Value> {
        let machine_name = strp(p, "machine")?;
        let grant = cap
            .grants
            .iter()
            .find(|g| g.machine == machine_name)
            .cloned()
            .context("machine is not granted to this agent")?;
        let elevated = p.get("elevated").and_then(Value::as_bool).unwrap_or(false);
        if elevated && !grant.elevation {
            bail!("elevation is not granted")
        };
        let machine = self
            .store
            .lock()
            .unwrap()
            .machine(machine_name)?
            .context("machine not found")?;
        let shell = uuid::Uuid::new_v4().to_string();
        let transcript = self.dirs.transcripts().join(format!("{shell}.jsonl"));
        let snapshot = ShellSnapshot {
            id: shell.clone(),
            machine: machine.name.clone(),
            agent: cap.agent.clone(),
            elevated,
            interactive: grant.interactive,
            cursor: 0,
            exited: false,
            exit_code: None,
            created_at: Utc::now().to_rfc3339(),
        };
        append_transcript(
            &transcript,
            "open",
            serde_json::to_string(&snapshot)?.as_bytes(),
        )?;
        self.shells.lock().unwrap().insert(
            shell.clone(),
            ShellState {
                snapshot: snapshot.clone(),
                owner: crypto::token_hash(auth),
                buffer: VecDeque::new(),
                base_cursor: 0,
                transcript,
                privilege_secret_sent: false,
            },
        );
        let cols = p.get("cols").and_then(Value::as_u64).unwrap_or(120) as u16;
        let rows = p.get("rows").and_then(Value::as_u64).unwrap_or(40) as u16;
        let spawn = match machine.kind {
            MachineKind::Native => {
                let sender = self.native_sender(&machine.name, elevated)?;
                sender
                    .send(Message::Open {
                        shell: shell.clone(),
                        cols,
                        rows,
                        elevated,
                    })
                    .map_err(|_| anyhow::anyhow!("machine disconnected"))
            }
            MachineKind::Ssh => self.spawn_ssh(&machine, &shell, cols, rows, elevated, events),
            MachineKind::Command => {
                self.spawn_command(&machine, &shell, cols, rows, elevated, events)
            }
        };
        if let Err(e) = spawn {
            self.shells.lock().unwrap().remove(&shell);
            return Err(e);
        }
        Ok(json!({"shell":snapshot}))
    }
    fn spawn_ssh(
        &self,
        machine: &crate::model::Machine,
        shell: &str,
        cols: u16,
        rows: u16,
        elevated: bool,
        events: &mpsc::UnboundedSender<pty::PtyEvent>,
    ) -> Result<()> {
        let cfg = machine.ssh.as_ref().context("missing SSH configuration")?;
        let (mut args, env) = self.ssh_invocation(machine, cfg, shell)?;
        if elevated && cfg.elevation_profile.as_deref() == Some("sudo") {
            args.push("sudo -S -p '[aciddog-sudo]' -- sh -l".into())
        }
        let handle = pty::spawn(shell, "ssh", &args, None, &env, cols, rows, events.clone())?;
        if elevated && cfg.elevation_profile.as_deref() == Some("enable") {
            handle.input(
                format!("{}\n", cfg.enable_command.as_deref().unwrap_or("enable")).as_bytes(),
            )?;
        }
        self.local_ptys.lock().unwrap().insert(shell.into(), handle);
        Ok(())
    }
    /// Build the base `ssh` argv (through `user@host`) and env for a machine.
    #[allow(clippy::type_complexity)]
    fn ssh_invocation(
        &self,
        machine: &crate::model::Machine,
        cfg: &SshConfig,
        shell: &str,
    ) -> Result<(Vec<String>, Vec<(String, String)>)> {
        let dir = self.dirs.runtime.join(format!("ssh-{shell}"));
        std::fs::create_dir_all(&dir)?;
        let known = dir.join("known_hosts");
        let host = if cfg.port == 22 {
            cfg.host.clone()
        } else {
            format!("[{}]:{}", cfg.host, cfg.port)
        };
        crypto::write_private(&known, format!("{host} {}\n", cfg.host_key).as_bytes())?;
        let mut args = vec![
            "-tt".into(),
            "-p".into(),
            cfg.port.to_string(),
            "-o".into(),
            format!("UserKnownHostsFile={}", known.display()),
            "-o".into(),
            "StrictHostKeyChecking=yes".into(),
        ];
        let mut env = Vec::new();
        if cfg.auth_kind == "key" {
            let key = dir.join("identity");
            let secret = self
                .store
                .lock()
                .unwrap()
                .secret(&machine.id, "private_key")?
                .context("SSH private key missing")?;
            crypto::write_private(&key, &secret)?;
            args.extend(["-i".into(), key.display().to_string()]);
            if let Some(pass) = self
                .store
                .lock()
                .unwrap()
                .secret(&machine.id, "passphrase")?
            {
                prepare_askpass(&dir, &mut env, &pass)?;
            }
        } else {
            let pass = self
                .store
                .lock()
                .unwrap()
                .secret(&machine.id, "password")?
                .context("SSH password missing")?;
            prepare_askpass(&dir, &mut env, &pass)?;
        }
        args.push(format!("{}@{}", cfg.username, cfg.host));
        Ok((args, env))
    }
    /// PTY for a command machine: spawn its argv locally, or wrapped in ssh
    /// on the `via` machine.
    fn spawn_command(
        &self,
        machine: &crate::model::Machine,
        shell: &str,
        cols: u16,
        rows: u16,
        elevated: bool,
        events: &mpsc::UnboundedSender<pty::PtyEvent>,
    ) -> Result<()> {
        if elevated {
            bail!("elevation is not supported on command machines")
        }
        let cfg = machine
            .command
            .as_ref()
            .context("missing command configuration")?;
        if cfg.argv.is_empty() {
            bail!("command machine has an empty argv")
        }
        let handle = match &cfg.via {
            None => pty::spawn(
                shell,
                &cfg.argv[0],
                &cfg.argv[1..],
                cfg.cwd.as_deref().map(std::path::Path::new),
                &cfg.env,
                cols,
                rows,
                events.clone(),
            )?,
            Some(via) => {
                let host = self
                    .store
                    .lock()
                    .unwrap()
                    .machine(via)?
                    .with_context(|| format!("via machine {via} not found"))?;
                if host.kind != MachineKind::Ssh {
                    bail!("via machine must be an SSH machine")
                }
                let host_cfg = host.ssh.as_ref().context("missing SSH configuration")?;
                let (mut args, env) = self.ssh_invocation(&host, host_cfg, shell)?;
                args.push(remote_command(cfg));
                pty::spawn(shell, "ssh", &args, None, &env, cols, rows, events.clone())?
            }
        };
        self.local_ptys.lock().unwrap().insert(shell.into(), handle);
        Ok(())
    }
    fn vnc_machine(&self, cap: &Capability, name: &str) -> Result<crate::model::Machine> {
        let grant = cap
            .grants
            .iter()
            .find(|g| g.machine == name)
            .context("machine is not granted to this agent")?;
        if !grant.vnc {
            bail!("VNC control is not granted")
        }
        self.store
            .lock()
            .unwrap()
            .machine(name)?
            .context("machine not found")
    }
    fn authorize_shell(&self, auth: &str, shell: &str) -> Result<()> {
        let shells = self.shells.lock().unwrap();
        let state = shells.get(shell).context("unknown shell")?;
        if state.owner != crypto::token_hash(auth) {
            bail!("shell is not owned by this agent instance")
        }
        Ok(())
    }
    fn shell_grant(&self, cap: &Capability, shell: &str) -> Result<(crate::model::Machine, Grant)> {
        let name = self
            .shells
            .lock()
            .unwrap()
            .get(shell)
            .context("unknown shell")?
            .snapshot
            .machine
            .clone();
        let machine = self
            .store
            .lock()
            .unwrap()
            .machine(&name)?
            .context("machine removed")?;
        let grant = cap
            .grants
            .iter()
            .find(|g| g.machine == name)
            .cloned()
            .context("machine grant was revoked")?;
        Ok((machine, grant))
    }
    fn check_command(&self, m: &crate::model::Machine, g: &Grant, command: &str) -> Result<()> {
        for pattern in m.blocked_commands.iter().chain(&g.blocked_commands) {
            if Regex::new(pattern)?.is_match(command) {
                bail!("command blocked by policy pattern {pattern:?}")
            }
        }
        Ok(())
    }
    fn send_input(&self, shell: &str, data: &[u8]) -> Result<()> {
        let snapshot = self
            .shells
            .lock()
            .unwrap()
            .get(shell)
            .context("unknown shell")?
            .snapshot
            .clone();
        if let Some(p) = self.local_ptys.lock().unwrap().get(shell) {
            return p.input(data);
        }
        let sender = self.native_sender(&snapshot.machine, snapshot.elevated)?;
        sender
            .send(Message::Input {
                shell: shell.into(),
                data: data.to_vec(),
            })
            .map_err(|_| anyhow::anyhow!("machine disconnected"))
    }
    fn audit_input(&self, shell: &str, data: &[u8], kind: &str) -> Result<()> {
        let path = self
            .shells
            .lock()
            .unwrap()
            .get(shell)
            .context("unknown shell")?
            .transcript
            .clone();
        append_transcript(&path, kind, data)
    }
    fn read_shell(&self, auth: &str, shell: &str, cursor: u64) -> Result<Value> {
        self.authorize_shell(auth, shell)?;
        let shells = self.shells.lock().unwrap();
        let s = shells.get(shell).unwrap();
        let start = cursor.max(s.base_cursor);
        let offset = (start - s.base_cursor) as usize;
        let data = s.buffer.iter().skip(offset).copied().collect::<Vec<_>>();
        Ok(
            json!({"shell":s.snapshot,"cursor":s.snapshot.cursor,"data":base64::engine::general_purpose::STANDARD.encode(data)}),
        )
    }
    fn resize(&self, shell: &str, cols: u16, rows: u16) -> Result<()> {
        let snapshot = self
            .shells
            .lock()
            .unwrap()
            .get(shell)
            .context("unknown shell")?
            .snapshot
            .clone();
        if let Some(p) = self.local_ptys.lock().unwrap().get(shell) {
            return p.resize(cols, rows);
        }
        self.native_sender(&snapshot.machine, snapshot.elevated)?
            .send(Message::Resize {
                shell: shell.into(),
                cols,
                rows,
            })
            .map_err(|_| anyhow::anyhow!("machine disconnected"))
    }
    fn close_shell(&self, shell: &str) {
        if let Some(p) = self.local_ptys.lock().unwrap().remove(shell) {
            p.close();
            return;
        }
        if let Some(snapshot) = self
            .shells
            .lock()
            .unwrap()
            .get(shell)
            .map(|s| s.snapshot.clone())
            && let Ok(tx) = self.native_sender(&snapshot.machine, snapshot.elevated)
        {
            let _ = tx.send(Message::Close {
                shell: shell.into(),
            });
        }
    }
    fn native_sender(
        &self,
        machine: &str,
        elevated: bool,
    ) -> Result<mpsc::UnboundedSender<Message>> {
        if elevated {
            if let Some(sender) = self.elevated_active.lock().unwrap().get(machine).cloned() {
                return Ok(sender);
            }
            if self
                .active_platform
                .lock()
                .unwrap()
                .get(machine)
                .is_some_and(|platform| platform == "windows")
            {
                bail!(
                    "Windows elevation helper is offline; start endpoint connect --elevation-helper with UAC approval"
                )
            }
        }
        self.active
            .lock()
            .unwrap()
            .get(machine)
            .cloned()
            .context("machine is offline")
    }
    fn transcript_list(&self) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(self.dirs.transcripts())?.flatten() {
            if e.path().extension().and_then(|v| v.to_str()) == Some("jsonl") {
                let meta = e.metadata()?;
                out.push(json!({"id":e.path().file_stem().and_then(|v|v.to_str()),"bytes":meta.len(),"modified":meta.modified().ok().and_then(|t|chrono::DateTime::<Utc>::from(t).to_rfc3339().into())}));
            }
        }
        Ok(out)
    }
}

fn prepare_askpass(
    dir: &std::path::Path,
    env: &mut Vec<(String, String)>,
    secret: &[u8],
) -> Result<()> {
    let script = dir.join("askpass.sh");
    crypto::write_private(
        &script,
        b"#!/bin/sh\nprintf '%s\\n' \"$ACIDDOG_SSH_SECRET\"\n",
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o700))?;
    }
    env.extend([
        ("SSH_ASKPASS".into(), script.display().to_string()),
        ("SSH_ASKPASS_REQUIRE".into(), "force".into()),
        ("DISPLAY".into(), "aciddog:0".into()),
        (
            "ACIDDOG_SSH_SECRET".into(),
            String::from_utf8(secret.to_vec())?,
        ),
    ]);
    Ok(())
}
struct SshInstallRequest {
    host: String,
    port: u16,
    username: String,
    password: String,
    host_key: String,
    name: String,
    download_url: String,
    code: String,
    service: bool,
}
struct SshInstallOutcome {
    paired: bool,
    tail: String,
}
/// Printed by `endpoint pair` on success; the install run greps for it so a
/// late `install-service` failure still reports (and approves) the pairing.
const PAIRED_MARKER: &str = "paired endpoint";
const SSH_INSTALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);

/// The script piped to `sh -s` on the target machine (stdin, so neither the
/// pairing code nor anything else lands in the local ssh argv).
fn install_script(download_url: &str, code: &str, name: &str, service: bool) -> String {
    let url = format!(
        "{}/$(uname -m)?code={}",
        download_url.trim_end_matches('/'),
        code
    );
    let mut script = format!(
        "set -eu\ndir=$(mktemp -d)\ncd \"$dir\"\ncurl -fsSL \"{url}\" -o aciddog-remote-control\nchmod +x aciddog-remote-control\n./aciddog-remote-control endpoint pair {} --name {}\n",
        shell_quote(code),
        shell_quote(name),
    );
    if service {
        // Prefer a system service (passwordless sudo); fall back to a user
        // service otherwise. install-service prints which scope it used.
        script.push_str(
            "sudo -n ./aciddog-remote-control endpoint install-service || ./aciddog-remote-control endpoint install-service\n",
        );
    }
    script
}

/// One-shot ssh run of the install script under a hard timeout. Blocking
/// (call via the blocking pool). The combined output is captured, bounded,
/// and password-redacted before it goes anywhere.
fn run_ssh_install(dirs: &Dirs, request: &SshInstallRequest) -> Result<SshInstallOutcome> {
    use std::io::Read as _;
    let dir = dirs
        .runtime
        .join(format!("install-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir)?;
    let result = (|| {
        let known = dir.join("known_hosts");
        let host_entry = if request.port == 22 {
            request.host.clone()
        } else {
            format!("[{}]:{}", request.host, request.port)
        };
        crypto::write_private(
            &known,
            format!("{host_entry} {}\n", request.host_key).as_bytes(),
        )?;
        let mut env = Vec::new();
        prepare_askpass(&dir, &mut env, request.password.as_bytes())?;
        let mut command = std::process::Command::new("ssh");
        command
            .args([
                "-T",
                "-p",
                &request.port.to_string(),
                "-o",
                &format!("UserKnownHostsFile={}", known.display()),
                "-o",
                "StrictHostKeyChecking=yes",
                "-o",
                "ConnectTimeout=15",
                "-o",
                "NumberOfPasswordPrompts=1",
                &format!("{}@{}", request.username, request.host),
                "sh -s",
            ])
            .envs(env)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut child = command.spawn().context("spawn ssh")?;
        let script = install_script(
            &request.download_url,
            &request.code,
            &request.name,
            request.service,
        );
        {
            let mut stdin = child.stdin.take().context("ssh stdin")?;
            std::io::Write::write_all(&mut stdin, script.as_bytes())?;
        } // drop closes stdin so `sh -s` sees EOF
        let mut stdout = child.stdout.take().context("ssh stdout")?;
        let mut stderr = child.stderr.take().context("ssh stderr")?;
        let out_reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stdout.read_to_end(&mut buf);
            buf
        });
        let err_reader = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf);
            buf
        });
        let deadline = std::time::Instant::now() + SSH_INSTALL_TIMEOUT;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break Some(status);
            }
            if std::time::Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        };
        let mut output = out_reader.join().unwrap_or_default();
        output.extend(err_reader.join().unwrap_or_default());
        // Belt and braces: the password never goes to the remote command
        // line, but redact it from the captured output regardless.
        let output = replace_bytes(&output, request.password.as_bytes(), b"[REDACTED]");
        let text = String::from_utf8_lossy(&output);
        let tail = text
            .chars()
            .rev()
            .take(4000)
            .collect::<String>()
            .chars()
            .rev()
            .collect::<String>();
        let paired = text.contains(PAIRED_MARKER);
        let Some(status) = status else {
            bail!(
                "ssh install timed out after {}s: {tail}",
                SSH_INSTALL_TIMEOUT.as_secs()
            )
        };
        if !status.success() && !paired {
            bail!("ssh install failed ({status}): {tail}")
        }
        Ok(SshInstallOutcome { paired, tail })
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

fn validate_host_key(value: &str) -> Result<()> {
    let mut parts = value.split_whitespace();
    let alg = parts.next().unwrap_or("");
    let key = parts.next().unwrap_or("");
    if !alg.starts_with("ssh-") && !alg.starts_with("ecdsa-") {
        bail!("host_key must be '<algorithm> <base64-key>'")
    };
    base64::engine::general_purpose::STANDARD.decode(key)?;
    Ok(())
}
fn probe_ssh(host: &str, port: u16) -> Result<Value> {
    let output = std::process::Command::new("ssh-keyscan")
        .args(["-T", "5", "-p", &port.to_string(), host])
        .output()
        .context("run ssh-keyscan")?;
    if !output.status.success() && output.stdout.is_empty() {
        bail!(
            "ssh-keyscan failed: {}",
            String::from_utf8_lossy(&output.stderr)
        )
    }
    let keys = parse_keyscan(&String::from_utf8_lossy(&output.stdout));
    if keys.is_empty() {
        bail!("ssh-keyscan returned no host keys")
    }
    Ok(json!({
        "keys": keys
            .into_iter()
            .map(|(key, fingerprint)| json!({"key": key, "fingerprint": fingerprint}))
            .collect::<Vec<_>>()
    }))
}

/// Extract `(algorithm base64-key, fingerprint)` pairs from ssh-keyscan
/// stdout. Some OpenSSH builds print `# host banner` comment lines to stdout
/// — those (and anything else that isn't a decodable host key) are skipped
/// rather than failing the whole probe.
fn parse_keyscan(stdout: &str) -> Vec<(String, String)> {
    let mut keys = Vec::new();
    for line in stdout.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let parts = line.split_whitespace().collect::<Vec<_>>();
        if parts.len() < 3 || (!parts[1].starts_with("ssh-") && !parts[1].starts_with("ecdsa-")) {
            continue;
        }
        let Ok(decoded) = base64::engine::general_purpose::STANDARD.decode(parts[2]) else {
            continue;
        };
        keys.push((
            format!("{} {}", parts[1], parts[2]),
            crypto::fingerprint(&decoded),
        ));
    }
    keys
}
fn prune_transcripts(shared: &Shared) {
    let Ok(entries) = std::fs::read_dir(shared.dirs.transcripts()) else {
        return;
    };
    let active = shared
        .shells
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, s)| !s.snapshot.exited)
        .map(|(_, s)| s.transcript.clone())
        .collect::<std::collections::HashSet<_>>();
    let now = std::time::SystemTime::now();
    let mut files = entries
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            if active.contains(&e.path()) {
                return None;
            }
            Some((e.path(), m.modified().ok()?, m.len()))
        })
        .collect::<Vec<_>>();
    for (path, modified, _) in &files {
        if now
            .duration_since(*modified)
            .is_ok_and(|age| age.as_secs() > 30 * 86400)
        {
            let _ = std::fs::remove_file(path);
        }
    }
    files.retain(|(p, _, _)| p.exists());
    files.sort_by_key(|(_, modified, _)| *modified);
    let mut total: u64 = files.iter().map(|(_, _, size)| *size).sum();
    for (path, _, size) in files {
        if total <= 1024 * 1024 * 1024 {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total = total.saturating_sub(size);
        }
    }
}
/// Render a CommandConfig as a single ssh remote command:
/// `cd <cwd> && K=V ... exec <argv...>` with everything shell-quoted.
fn remote_command(cfg: &CommandConfig) -> String {
    let mut parts = Vec::new();
    if let Some(cwd) = &cfg.cwd {
        parts.push(format!("cd {} &&", shell_quote(cwd)));
    }
    for (key, value) in &cfg.env {
        parts.push(format!("{key}={}", shell_quote(value)));
    }
    parts.push("exec".into());
    parts.extend(cfg.argv.iter().map(|a| shell_quote(a)));
    parts.join(" ")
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
fn apply_vnc_event(client: &mut vnc::VncClient, event: &Value) -> Result<()> {
    match event
        .get("type")
        .and_then(Value::as_str)
        .context("event type is required")?
    {
        "key" => {
            let chord = vnc::parse_chord(strp(event, "key")?)?;
            match event.get("down").and_then(Value::as_bool) {
                Some(down) => {
                    for &keysym in &chord {
                        client.key(keysym, down)?;
                    }
                }
                None => client.chord(&chord)?,
            }
        }
        "text" => client.text(strp(event, "text")?)?,
        "move" => client.pointer(i64p(event, "x")?, i64p(event, "y")?, 0)?,
        "click" => client.click(
            i64p(event, "x")?,
            i64p(event, "y")?,
            vnc::button_mask(
                event
                    .get("button")
                    .and_then(Value::as_str)
                    .unwrap_or("left"),
            )?,
        )?,
        "scroll" => client.scroll(
            i64p(event, "x")?,
            i64p(event, "y")?,
            event.get("delta").and_then(Value::as_i64).unwrap_or(1),
        )?,
        other => bail!("unknown vnc input event type {other:?}"),
    }
    Ok(())
}
fn write_png(path: &std::path::Path, width: u16, height: u16, rgb: &[u8]) -> Result<()> {
    let file = std::fs::File::create(path)?;
    let mut encoder = png::Encoder::new(
        std::io::BufWriter::new(file),
        u32::from(width),
        u32::from(height),
    );
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header()?.write_image_data(rgb)?;
    Ok(())
}
fn i64p(p: &Value, k: &str) -> Result<i64> {
    p.get(k)
        .and_then(Value::as_i64)
        .with_context(|| format!("{k} is required"))
}
fn strp<'a>(p: &'a Value, k: &str) -> Result<&'a str> {
    p.get(k)
        .and_then(Value::as_str)
        .with_context(|| format!("{k} is required"))
}
fn strings(p: &Value, k: &str) -> Result<Vec<String>> {
    Ok(p.get(k)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default())
}
fn u16p(p: &Value, k: &str) -> Result<u16> {
    u16::try_from(
        p.get(k)
            .and_then(Value::as_u64)
            .context(format!("{k} is required"))?,
    )
    .context(format!("invalid {k}"))
}

#[cfg(test)]
mod tests {
    use super::{install_script, parse_keyscan};

    #[test]
    fn keyscan_output_skips_comment_and_noise_lines() {
        // Some OpenSSH builds emit the banner comments on stdout; they must
        // not fail the probe (the real bug: base64-decoding "SSH-2.0-…").
        let out = "# 127.0.0.1:2224 SSH-2.0-OpenSSH_9.2p1 Debian-2+deb12u10\n\
                   [127.0.0.1]:2224 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIGRl\n\
                   [127.0.0.1]:2224 bogus-alg AAAA\n\
                   [127.0.0.1]:2224 ssh-rsa not-base64!\n";
        let keys = parse_keyscan(out);
        assert_eq!(keys.len(), 1);
        assert!(keys[0].0.starts_with("ssh-ed25519 AAAAC3"));
        assert!(keys[0].1.starts_with("SHA256:"));
    }

    #[test]
    fn install_script_downloads_pairs_and_installs() {
        let script = install_script(
            "https://forge.example/api/remote-control/endpoint-binary/",
            "abc-CODE_123",
            "build-host",
            true,
        );
        assert!(script.contains(
            "curl -fsSL \"https://forge.example/api/remote-control/endpoint-binary/$(uname -m)?code=abc-CODE_123\""
        ));
        assert!(script.contains("endpoint pair abc-CODE_123 --name build-host"));
        assert!(script.contains("sudo -n ./aciddog-remote-control endpoint install-service || ./aciddog-remote-control endpoint install-service"));
        let no_service = install_script("http://h", "c", "n", false);
        assert!(!no_service.contains("install-service"));
    }
}
