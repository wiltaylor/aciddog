use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::io::AsRawFd;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use rand::RngCore;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

use crate::dirs::{Dirs, private_dir};
use crate::embed::LocalEmbedder;
use crate::model::{Access, VaultScope};
use crate::store::Store;

struct Lock(std::fs::File);
impl Lock {
    fn acquire(dirs: &Dirs) -> Result<Self> {
        private_dir(&dirs.data)?;
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dirs.lock())?;
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            bail!("another memory daemon is running")
        }
        Ok(Self(file))
    }
}

#[derive(Deserialize)]
struct Request {
    id: Option<Value>,
    method: String,
    #[serde(default)]
    params: Value,
    #[serde(default)]
    auth: String,
}

pub fn run(dirs: Dirs) -> Result<i32> {
    let lock = Lock::acquire(&dirs)?;
    let _ = &lock.0;
    private_dir(&dirs.config)?;
    private_dir(&dirs.state)?;
    private_dir(&dirs.runtime)?;
    let admin = ensure_admin_token(&dirs)?;
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dirs.log())?;
    tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(Arc::new(log))
        .init();
    let embedder = LocalEmbedder::load(&dirs.model_cache())?;
    let store = Arc::new(Mutex::new(Store::load(dirs.clone(), Box::new(embedder))?));
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let socket = dirs.socket();
        if socket.exists() {
            std::fs::remove_file(&socket)?;
        }
        let listener =
            UnixListener::bind(&socket).with_context(|| format!("bind {}", socket.display()))?;
        println!("aciddog-memory daemon listening on {}", socket.display());
        let serving = async {
            loop {
                let (stream, _) = listener.accept().await?;
                let store = store.clone();
                let admin = admin.clone();
                tokio::spawn(async move {
                    if let Err(e) = serve(stream, store, &admin).await {
                        tracing::warn!("client: {e:#}")
                    }
                });
            }
            #[allow(unreachable_code)]
            Ok::<(), anyhow::Error>(())
        };
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        tokio::select! { result=serving=>result?, _=tokio::signal::ctrl_c()=>{}, _=term.recv()=>{} }
        let _ = std::fs::remove_file(socket);
        Ok::<(), anyhow::Error>(())
    })?;
    Ok(0)
}

fn ensure_admin_token(dirs: &Dirs) -> Result<String> {
    match std::fs::read_to_string(dirs.admin_token()) {
        Ok(v) if !v.trim().is_empty() => Ok(v.trim().into()),
        _ => {
            let mut bytes = [0u8; 32];
            rand::rng().fill_bytes(&mut bytes);
            let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .write(true)
                .mode(0o600)
                .open(dirs.admin_token())?;
            writeln!(file, "{token}")?;
            Ok(token)
        }
    }
}

async fn serve(stream: UnixStream, store: Arc<Mutex<Store>>, admin: &str) -> Result<()> {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    while let Some(line) = lines.next_line().await? {
        let response = match serde_json::from_str::<Request>(&line) {
            Ok(req) => match dispatch(&mut store.lock().unwrap(), admin, &req) {
                Ok(result) => json!({"jsonrpc":"2.0","id":req.id,"result":result}),
                Err(e) => {
                    json!({"jsonrpc":"2.0","id":req.id,"error":{"code":-32000,"message":format!("{e:#}")}})
                }
            },
            Err(e) => {
                json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":e.to_string()}})
            }
        };
        write.write_all(format!("{response}\n").as_bytes()).await?;
    }
    Ok(())
}

fn dispatch(store: &mut Store, admin: &str, req: &Request) -> Result<Value> {
    let p = &req.params;
    let agent = !matches!(
        req.method.as_str(),
        "vault.list"
            | "vault.create"
            | "vault.remove"
            | "session.issue"
            | "session.revoke"
            | "session.revoke_agent"
            | "info"
    );
    if (!agent && req.auth != admin) || req.auth.is_empty() {
        bail!("unauthorized")
    }
    let token = req.auth.as_str();
    Ok(match req.method.as_str() {
        "info" => json!({"version":env!("CARGO_PKG_VERSION")}),
        "vault.list" => serde_json::to_value(store.vaults())?,
        "vault.create" => serde_json::to_value(store.create_vault(
            strp(p, "name")?,
            match strp(p, "scope")? {
                "global" => VaultScope::Global,
                "workspace" => VaultScope::Workspace,
                _ => bail!("scope must be global or workspace"),
            },
            p["workspace"].as_str().map(str::to_owned),
            p["path"].as_str().map(Into::into),
        )?)?,
        "vault.remove" => {
            serde_json::to_value(store.remove_vault(strp(p, "vault")?, p["workspace"].as_str())?)?
        }
        "session.issue" => {
            let grants = p["grants"]
                .as_array()
                .context("grants must be an array")?
                .iter()
                .map(|g| {
                    Ok((
                        strp(g, "vault")?.into(),
                        match strp(g, "access")? {
                            "read" => Access::Read,
                            "write" => Access::Write,
                            _ => bail!("access must be read or write"),
                        },
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            serde_json::to_value(store.issue(
                strp(p, "agent")?.into(),
                strp(p, "workspace")?.into(),
                grants,
                p["ttl_secs"].as_i64().unwrap_or(86400),
            )?)?
        }
        "session.revoke" => json!({"revoked":store.revoke(strp(p,"token")?)?}),
        "session.revoke_agent" => {
            json!({"revoked":store.revoke_agent(strp(p,"agent")?,strp(p,"workspace")?)?})
        }
        "access.list" => serde_json::to_value(store.accessible(token)?)?,
        "memory.add" => serde_json::to_value(store.add_node(
            token,
            strp(p, "vault")?,
            strp(p, "name")?,
            strp(p, "content")?,
        )?)?,
        "memory.get" => {
            serde_json::to_value(store.get_node(token, strp(p, "vault")?, strp(p, "name")?)?)?
        }
        "memory.list" => serde_json::to_value(store.list_nodes(token, strp(p, "vault")?)?)?,
        "memory.edit" => serde_json::to_value(store.edit_node(
            token,
            strp(p, "vault")?,
            strp(p, "name")?,
            p["new_name"].as_str(),
            p["content"].as_str(),
        )?)?,
        "memory.remove" => {
            store.remove_node(token, strp(p, "vault")?, strp(p, "name")?)?;
            json!({"removed":true})
        }
        "link.add" => serde_json::to_value(store.add_link(
            token,
            strp(p, "vault")?,
            strp(p, "source")?,
            strp(p, "relation")?,
            strp(p, "target")?,
        )?)?,
        "link.remove" => {
            store.remove_link(
                token,
                strp(p, "vault")?,
                strp(p, "source")?,
                strp(p, "relation")?,
                strp(p, "target")?,
            )?;
            json!({"removed":true})
        }
        "link.list" => serde_json::to_value(store.links(
            token,
            strp(p, "vault")?,
            strp(p, "node")?,
            p["direction"].as_str().unwrap_or("both"),
        )?)?,
        "traverse" => store.traverse(
            token,
            strp(p, "vault")?,
            strp(p, "name")?,
            p["direction"].as_str().unwrap_or("both"),
            p["depth"].as_u64().unwrap_or(1) as usize,
        )?,
        "search" => serde_json::to_value(store.search(
            token,
            p["vault"].as_str(),
            strp(p, "query")?,
            p["limit"].as_u64().unwrap_or(10) as usize,
        )?)?,
        _ => bail!("unknown method {}", req.method),
    })
}
fn strp<'a>(v: &'a Value, key: &str) -> Result<&'a str> {
    v[key].as_str().with_context(|| format!("missing {key}"))
}
