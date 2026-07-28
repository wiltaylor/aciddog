use anyhow::{Context, Result, bail};
use base64::Engine;
use futures::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use snow::TransportState;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::mpsc,
};
use tokio_tungstenite::{
    WebSocketStream, accept_async, connect_async, tungstenite::Message as WsMessage,
};

use crate::{
    cli::EndpointCommand,
    crypto,
    dirs::Dirs,
    protocol::{Message, NOISE, PairCode},
    pty,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
struct EndpointConfig {
    name: String,
    daemon_url: String,
    daemon_public_key: String,
}

pub fn run(dirs: Dirs, command: EndpointCommand) -> Result<()> {
    dirs.ensure()?;
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    match command {
        EndpointCommand::Pair { code, name } => rt.block_on(pair(&dirs, &code, &name)),
        EndpointCommand::Connect {
            url,
            elevation_helper,
        } => rt.block_on(connect_loop(&dirs, url, elevation_helper)),
        EndpointCommand::Listen {
            addr,
            elevation_helper,
        } => rt.block_on(listen(&dirs, &addr, elevation_helper)),
        EndpointCommand::InstallService => install_service(),
        EndpointCommand::Info => {
            let (private, public) = endpoint_keys(&dirs)?;
            let _ = private;
            let cfg = load_config(&dirs).ok();
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &serde_json::json!({"public_key":base64::engine::general_purpose::STANDARD.encode(&public),"fingerprint":crypto::fingerprint(&public),"config":cfg})
                )?
            );
            Ok(())
        }
    }
}

fn endpoint_keys(dirs: &Dirs) -> Result<(Vec<u8>, Vec<u8>)> {
    if dirs.endpoint_key().exists() {
        let private = std::fs::read(dirs.endpoint_key())?;
        if private.len() == 64 {
            return Ok((private[..32].to_vec(), private[32..].to_vec()));
        }
    }
    let pair = snow::Builder::new(NOISE.parse()?).generate_keypair()?;
    let mut stored = pair.private.clone();
    stored.extend(&pair.public);
    crypto::write_private(&dirs.endpoint_key(), &stored)?;
    Ok((pair.private, pair.public))
}
fn load_config(dirs: &Dirs) -> Result<EndpointConfig> {
    Ok(serde_json::from_slice(&std::fs::read(
        dirs.endpoint_config(),
    )?)?)
}
fn save_config(dirs: &Dirs, cfg: &EndpointConfig) -> Result<()> {
    crypto::write_private(&dirs.endpoint_config(), &serde_json::to_vec_pretty(cfg)?)
}

// systemd is the Linux install path only; Windows registers a scheduled task
// instead, so both of these are unix-gated or they read as dead code there.
#[cfg(unix)]
const SERVICE_NAME: &str = "aciddog-endpoint.service";

/// Render the systemd unit for a persistent `endpoint connect`. Pure so the
/// content is unit-testable. `run_as` adds a `User=` line: a system unit
/// installed via sudo must still connect as the invoking user, whose home
/// holds the pairing config.
#[cfg(unix)]
fn systemd_unit(exec: &str, run_as: Option<&str>, system_scope: bool) -> String {
    let mut unit = String::from(
        "[Unit]\nDescription=aciddog remote-control endpoint\nAfter=network-online.target\nWants=network-online.target\n\n[Service]\n",
    );
    if let Some(user) = run_as {
        unit.push_str(&format!("User={user}\n"));
    }
    unit.push_str(&format!(
        "ExecStart={exec} endpoint connect\nRestart=always\nRestartSec=3\n\n[Install]\nWantedBy={}\n",
        if system_scope {
            "multi-user.target"
        } else {
            "default.target"
        }
    ));
    unit
}

#[cfg(unix)]
fn install_service() -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let system_scope = unsafe { libc::geteuid() } == 0;
    let exe = std::env::current_exe().context("resolve the current executable")?;
    let (bin_dir, unit_path) = if system_scope {
        (
            std::path::PathBuf::from("/usr/local/bin"),
            std::path::PathBuf::from("/etc/systemd/system").join(SERVICE_NAME),
        )
    } else {
        let home = dirs::home_dir().context("no home directory")?;
        (
            home.join(".local/bin"),
            home.join(".config/systemd/user").join(SERVICE_NAME),
        )
    };
    std::fs::create_dir_all(&bin_dir).with_context(|| format!("create {}", bin_dir.display()))?;
    let dest = bin_dir.join("aciddog-remote-control");
    if std::fs::canonicalize(&exe).ok() != std::fs::canonicalize(&dest).ok() {
        // Unlink first: copying over a running binary fails with ETXTBSY.
        let _ = std::fs::remove_file(&dest);
        std::fs::copy(&exe, &dest)
            .with_context(|| format!("copy {} to {}", exe.display(), dest.display()))?;
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755))?;
    }
    println!("installed binary at {}", dest.display());
    if !std::path::Path::new("/run/systemd/system").exists() {
        bail!(
            "systemd is not running on this host; the binary is installed at {} — run `{} endpoint connect` under your own supervisor",
            dest.display(),
            dest.display()
        )
    }
    let run_as = if system_scope {
        std::env::var("SUDO_USER")
            .ok()
            .filter(|user| !user.is_empty() && user != "root")
    } else {
        None
    };
    let unit = systemd_unit(&dest.display().to_string(), run_as.as_deref(), system_scope);
    if let Some(parent) = unit_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&unit_path, unit).with_context(|| format!("write {}", unit_path.display()))?;
    let scope_args: &[&str] = if system_scope { &[] } else { &["--user"] };
    systemctl(scope_args, &["daemon-reload"])?;
    systemctl(scope_args, &["enable", "--now", SERVICE_NAME])?;
    println!(
        "enabled {SERVICE_NAME} ({} scope)",
        if system_scope { "system" } else { "user" }
    );
    if !system_scope {
        println!(
            "hint: run `loginctl enable-linger $USER` so the user service starts at boot without a login session"
        );
    }
    Ok(())
}
#[cfg(windows)]
fn install_service() -> Result<()> {
    bail!(
        "endpoint install-service requires a systemd host; on Windows run `endpoint connect` under a service manager of your choice"
    )
}

#[cfg(unix)]
fn systemctl(scope: &[&str], args: &[&str]) -> Result<()> {
    let output = std::process::Command::new("systemctl")
        .args(scope)
        .args(args)
        .output()
        .context("run systemctl (is systemd installed?)")?;
    if !output.status.success() {
        bail!(
            "systemctl {} {} failed: {}",
            scope.join(" "),
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }
    Ok(())
}

async fn pair(dirs: &Dirs, encoded: &str, name: &str) -> Result<()> {
    if !crate::model::valid_slug(name) {
        bail!("endpoint name must be a kebab-case slug")
    }
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(encoded)?;
    let code: PairCode = serde_json::from_slice(&bytes)?;
    if code.expires_at < chrono::Utc::now().timestamp() {
        bail!("pairing code expired")
    }
    let remote = base64::engine::general_purpose::STANDARD.decode(&code.public_key)?;
    let (private, _) = endpoint_keys(dirs)?;
    let (ws, _) = connect_async(&code.url)
        .await
        .with_context(|| format!("connect {}", code.url))?;
    let (mut ws, mut noise) = initiator_handshake(ws, &private, &remote).await?;
    send_encrypted(
        &mut ws,
        &mut noise,
        &Message::Pair {
            token: code.token,
            name: name.into(),
            platform: std::env::consts::OS.into(),
        },
    )
    .await?;
    let reply = recv_encrypted(&mut ws, &mut noise).await?;
    if let Message::Error { message } = reply {
        bail!(message)
    }
    save_config(
        dirs,
        &EndpointConfig {
            name: name.into(),
            daemon_url: code.url,
            daemon_public_key: code.public_key,
        },
    )?;
    println!(
        "paired endpoint {name}; approve its fingerprint in aciddog, then run endpoint connect"
    );
    Ok(())
}

async fn connect_loop(dirs: &Dirs, url: Option<String>, elevation_helper: bool) -> Result<()> {
    let cfg = load_config(dirs).context("endpoint is not paired")?;
    let url = url.unwrap_or(cfg.daemon_url.clone());
    loop {
        match connect_once(dirs, &cfg, &url, elevation_helper).await {
            Ok(()) => {}
            Err(e) => tracing::warn!("endpoint connection: {e:#}"),
        }
        tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    }
}
async fn connect_once(
    dirs: &Dirs,
    cfg: &EndpointConfig,
    url: &str,
    elevation_helper: bool,
) -> Result<()> {
    let (private, _) = endpoint_keys(dirs)?;
    let remote = base64::engine::general_purpose::STANDARD.decode(&cfg.daemon_public_key)?;
    let (ws, _) = connect_async(url).await?;
    let (mut ws, noise) = initiator_handshake(ws, &private, &remote).await?;
    endpoint_session(
        &mut ws,
        noise,
        Message::Connect {
            name: cfg.name.clone(),
            platform: std::env::consts::OS.into(),
            version: 1,
            elevation_helper,
        },
        elevation_helper,
    )
    .await
}
async fn listen(dirs: &Dirs, addr: &str, elevation_helper: bool) -> Result<()> {
    let cfg = load_config(dirs).context("endpoint is not paired")?;
    let daemon_key = base64::engine::general_purpose::STANDARD.decode(&cfg.daemon_public_key)?;
    let listener = TcpListener::bind(addr).await?;
    println!("endpoint listening on {addr}");
    loop {
        let (stream, _) = listener.accept().await?;
        let dirs = dirs.clone();
        let cfg = cfg.clone();
        let daemon_key = daemon_key.clone();
        tokio::spawn(async move {
            if let Err(e) = listen_one(&dirs, &cfg, &daemon_key, stream, elevation_helper).await {
                tracing::warn!("endpoint client: {e:#}")
            }
        });
    }
}
async fn listen_one(
    dirs: &Dirs,
    cfg: &EndpointConfig,
    daemon_key: &[u8],
    stream: TcpStream,
    elevation_helper: bool,
) -> Result<()> {
    let mut ws = accept_async(stream).await?;
    let (noise, remote) = responder_handshake(&mut ws, &endpoint_keys(dirs)?.0).await?;
    if remote != daemon_key {
        bail!("daemon key mismatch")
    }
    endpoint_session(
        &mut ws,
        noise,
        Message::Connect {
            name: cfg.name.clone(),
            platform: std::env::consts::OS.into(),
            version: 1,
            elevation_helper,
        },
        elevation_helper,
    )
    .await
}

async fn endpoint_session<S>(
    ws: &mut WebSocketStream<S>,
    mut noise: TransportState,
    hello: Message,
    elevation_helper: bool,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    send_encrypted(ws, &mut noise, &hello).await?;
    match recv_encrypted(ws, &mut noise).await? {
        Message::Accepted => {}
        Message::Error { message } => bail!(message),
        _ => bail!("unexpected daemon response"),
    }
    let ptys = pty::map();
    let (events_tx, mut events_rx) = mpsc::unbounded_channel();
    loop {
        tokio::select! {incoming=recv_encrypted(ws,&mut noise)=>{match incoming?{
            Message::Open{shell,cols,rows,elevated}=>{
                let wrong_channel = (elevation_helper && !elevated)
                    || (cfg!(windows) && !elevation_helper && elevated);
                if wrong_channel {
                    send_shell_failure(ws, &mut noise, &shell, "shell sent to the wrong privilege channel").await?;
                } else { match pty::spawn_shell(&shell,cols,rows,elevated,events_tx.clone()){
                    Ok(handle)=>{ptys.lock().unwrap().insert(shell,handle);},
                    Err(error)=>send_shell_failure(ws, &mut noise, &shell, &error.to_string()).await?,
                } }
            },
            Message::Input{shell,data}=>if let Some(p)=ptys.lock().unwrap().get(&shell){p.input(&data)?},
            Message::Resize{shell,cols,rows}=>if let Some(p)=ptys.lock().unwrap().get(&shell){p.resize(cols,rows)?},
            Message::Close{shell}=>if let Some(p)=ptys.lock().unwrap().remove(&shell){p.close()},Message::Ping=>send_encrypted(ws,&mut noise,&Message::Pong).await?,_=>{}}},
            Some(event)=events_rx.recv()=>{let msg=match event{pty::PtyEvent::Output{shell,data}=>Message::Output{shell,data},pty::PtyEvent::Exit{shell,code}=>{ptys.lock().unwrap().remove(&shell);Message::Exit{shell,code}}};send_encrypted(ws,&mut noise,&msg).await?;}
        }
    }
}

async fn send_shell_failure<S>(
    ws: &mut WebSocketStream<S>,
    noise: &mut TransportState,
    shell: &str,
    message: &str,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    send_encrypted(
        ws,
        noise,
        &Message::Output {
            shell: shell.into(),
            data: format!("aciddog endpoint: {message}\r\n").into_bytes(),
        },
    )
    .await?;
    send_encrypted(
        ws,
        noise,
        &Message::Exit {
            shell: shell.into(),
            code: None,
        },
    )
    .await
}

pub async fn initiator_handshake<S>(
    mut ws: WebSocketStream<S>,
    private: &[u8],
    remote: &[u8],
) -> Result<(WebSocketStream<S>, TransportState)>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut hs = snow::Builder::new(NOISE.parse()?)
        .local_private_key(private)?
        .remote_public_key(remote)?
        .build_initiator()?;
    let mut buf = vec![0u8; 65535];
    let n = hs.write_message(&[], &mut buf)?;
    ws.send(WsMessage::Binary(buf[..n].to_vec().into())).await?;
    let data = next_binary(&mut ws).await?;
    hs.read_message(&data, &mut buf)?;
    Ok((ws, hs.into_transport_mode()?))
}
pub async fn responder_handshake<S>(
    ws: &mut WebSocketStream<S>,
    private: &[u8],
) -> Result<(TransportState, Vec<u8>)>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let mut hs = snow::Builder::new(NOISE.parse()?)
        .local_private_key(private)?
        .build_responder()?;
    let data = next_binary(ws).await?;
    let mut buf = vec![0u8; 65535];
    hs.read_message(&data, &mut buf)?;
    let remote = hs
        .get_remote_static()
        .context("peer did not provide a static key")?
        .to_vec();
    let n = hs.write_message(&[], &mut buf)?;
    ws.send(WsMessage::Binary(buf[..n].to_vec().into())).await?;
    Ok((hs.into_transport_mode()?, remote))
}
pub async fn send_encrypted<S>(
    ws: &mut WebSocketStream<S>,
    noise: &mut TransportState,
    message: &Message,
) -> Result<()>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let plain = serde_json::to_vec(message)?;
    let mut buf = vec![0u8; plain.len() + 1024];
    let n = noise.write_message(&plain, &mut buf)?;
    ws.send(WsMessage::Binary(buf[..n].to_vec().into())).await?;
    Ok(())
}
pub async fn recv_encrypted<S>(
    ws: &mut WebSocketStream<S>,
    noise: &mut TransportState,
) -> Result<Message>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let encrypted = next_binary(ws).await?;
    let mut buf = vec![0u8; encrypted.len() + 1024];
    let n = noise.read_message(&encrypted, &mut buf)?;
    Ok(serde_json::from_slice(&buf[..n])?)
}
async fn next_binary<S>(ws: &mut WebSocketStream<S>) -> Result<Vec<u8>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    while let Some(msg) = ws.next().await {
        match msg? {
            WsMessage::Binary(data) => return Ok(data.to_vec()),
            WsMessage::Close(_) => bail!("connection closed"),
            _ => {}
        }
    }
    bail!("connection ended")
}

#[cfg(all(test, unix))]
mod tests {
    use super::systemd_unit;

    #[test]
    fn systemd_unit_covers_system_and_user_scopes() {
        let system = systemd_unit("/usr/local/bin/aciddog-remote-control", None, true);
        assert!(
            system.contains("ExecStart=/usr/local/bin/aciddog-remote-control endpoint connect")
        );
        assert!(system.contains("Restart=always"));
        assert!(system.contains("After=network-online.target"));
        assert!(system.contains("WantedBy=multi-user.target"));
        assert!(!system.contains("User="));

        let user = systemd_unit("/home/kim/.local/bin/aciddog-remote-control", None, false);
        assert!(user.contains("WantedBy=default.target"));

        let sudo = systemd_unit("/usr/local/bin/aciddog-remote-control", Some("kim"), true);
        assert!(
            sudo.contains("User=kim\n"),
            "sudo installs must run the service as the invoking user"
        );
    }
}
