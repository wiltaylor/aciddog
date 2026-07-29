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
use crate::store::{Caller, Store};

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
    let is_admin = crate::store::ct_eq(&req.auth, admin);
    if (!agent && !is_admin) || req.auth.is_empty() {
        bail!("unauthorized")
    }
    let token = req.auth.as_str();
    // Node/link methods take either an agent capability or the admin token.
    // Admin resolves the vault by selector (+ `workspace` for workspace-scoped
    // ones) instead of by grant, which is how the web bridge — which holds only
    // the admin token — backs the vault viewer without minting capabilities.
    let caller = if is_admin {
        Caller::Admin {
            workspace: p["workspace"].as_str(),
        }
    } else {
        Caller::Capability(token)
    };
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
            caller,
            strp(p, "vault")?,
            strp(p, "name")?,
            strp(p, "content")?,
        )?)?,
        "memory.get" => {
            serde_json::to_value(store.get_node(caller, strp(p, "vault")?, strp(p, "name")?)?)?
        }
        "memory.list" => serde_json::to_value(store.list_nodes(caller, strp(p, "vault")?)?)?,
        // Whole-vault fetch: isolated nodes and disjoint components included.
        "memory.graph" => store.graph(caller, strp(p, "vault")?)?,
        "memory.edit" => serde_json::to_value(store.edit_node(
            caller,
            strp(p, "vault")?,
            strp(p, "name")?,
            p["new_name"].as_str(),
            p["content"].as_str(),
        )?)?,
        "memory.remove" => {
            store.remove_node(caller, strp(p, "vault")?, strp(p, "name")?)?;
            json!({"removed":true})
        }
        "link.add" => serde_json::to_value(store.add_link(
            caller,
            strp(p, "vault")?,
            strp(p, "source")?,
            strp(p, "relation")?,
            strp(p, "target")?,
        )?)?,
        "link.remove" => {
            store.remove_link(
                caller,
                strp(p, "vault")?,
                strp(p, "source")?,
                strp(p, "relation")?,
                strp(p, "target")?,
            )?;
            json!({"removed":true})
        }
        "link.list" => serde_json::to_value(store.links(
            caller,
            strp(p, "vault")?,
            strp(p, "node")?,
            p["direction"].as_str().unwrap_or("both"),
        )?)?,
        "traverse" => store.traverse(
            caller,
            strp(p, "vault")?,
            strp(p, "name")?,
            p["direction"].as_str().unwrap_or("both"),
            p["depth"].as_u64().unwrap_or(1) as usize,
        )?,
        "search" => serde_json::to_value(store.search(
            caller,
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::TestEmbedder;

    const ADMIN: &str = "admin-token";

    fn req(method: &str, params: Value, auth: &str) -> Request {
        Request {
            id: None,
            method: method.into(),
            params,
            auth: auth.into(),
        }
    }

    fn setup() -> (tempfile::TempDir, Dirs, Store, String) {
        let temp = tempfile::tempdir().unwrap();
        let dirs = Dirs {
            config: temp.path().join("c"),
            data: temp.path().join("d"),
            state: temp.path().join("s"),
            runtime: temp.path().join("r"),
        };
        let mut store = Store::load(dirs.clone(), Box::new(TestEmbedder)).unwrap();
        let vault = store
            .create_vault("notes", VaultScope::Global, None, None)
            .unwrap();
        let cap = store
            .issue(
                "agent".into(),
                "ws".into(),
                vec![(vault.selector(), Access::Write)],
                3600,
            )
            .unwrap();
        (temp, dirs, store, cap.token)
    }

    #[test]
    fn admin_methods_reject_capability_and_empty_auth() {
        let (_t, _dirs, mut s, cap) = setup();
        for method in [
            "vault.list",
            "vault.create",
            "vault.remove",
            "session.issue",
            "session.revoke",
            "session.revoke_agent",
        ] {
            for auth in [cap.as_str(), ""] {
                let err = dispatch(&mut s, ADMIN, &req(method, json!({}), auth)).unwrap_err();
                assert!(err.to_string().contains("unauthorized"), "{method}: {err}");
            }
        }
        // Empty auth is refused on capability methods too.
        let err = dispatch(
            &mut s,
            ADMIN,
            &req("memory.list", json!({"vault":"notes"}), ""),
        )
        .unwrap_err();
        assert!(err.to_string().contains("unauthorized"), "{err}");
        // The admin token itself passes the gate.
        assert!(dispatch(&mut s, ADMIN, &req("vault.list", json!({}), ADMIN)).is_ok());
    }

    #[test]
    fn capability_works_on_granted_vault_only() {
        let (_t, _dirs, mut s, cap) = setup();
        dispatch(
            &mut s,
            ADMIN,
            &req(
                "vault.create",
                json!({"name":"secret","scope":"global"}),
                ADMIN,
            ),
        )
        .unwrap();
        let node = dispatch(
            &mut s,
            ADMIN,
            &req(
                "memory.add",
                json!({"vault":"notes","name":"alpha","content":"first"}),
                &cap,
            ),
        )
        .unwrap();
        assert_eq!(node["name"], "alpha");
        let got = dispatch(
            &mut s,
            ADMIN,
            &req("memory.get", json!({"vault":"notes","name":"alpha"}), &cap),
        )
        .unwrap();
        assert_eq!(got["content"], "first");
        let err = dispatch(
            &mut s,
            ADMIN,
            &req(
                "memory.add",
                json!({"vault":"secret","name":"x","content":"y"}),
                &cap,
            ),
        )
        .unwrap_err();
        assert!(err.to_string().contains("not accessible"), "{err}");
    }

    #[test]
    fn read_only_grant_rejects_writes_but_allows_reads() {
        let (_t, _dirs, mut s, writer) = setup();
        for (name, content) in [("alpha", "first"), ("beta", "second")] {
            dispatch(
                &mut s,
                ADMIN,
                &req(
                    "memory.add",
                    json!({"vault":"notes","name":name,"content":content}),
                    &writer,
                ),
            )
            .unwrap();
        }
        dispatch(
            &mut s,
            ADMIN,
            &req(
                "link.add",
                json!({"vault":"notes","source":"alpha","relation":"related-to","target":"beta"}),
                &writer,
            ),
        )
        .unwrap();
        let reader = s
            .issue(
                "reader".into(),
                "ws".into(),
                vec![("notes".into(), Access::Read)],
                3600,
            )
            .unwrap()
            .token;
        // Reads are fine…
        let listed = dispatch(
            &mut s,
            ADMIN,
            &req("memory.list", json!({"vault":"notes"}), &reader),
        )
        .unwrap();
        assert_eq!(listed.as_array().unwrap().len(), 2);
        let links = dispatch(
            &mut s,
            ADMIN,
            &req(
                "link.list",
                json!({"vault":"notes","node":"alpha"}),
                &reader,
            ),
        )
        .unwrap();
        assert_eq!(links.as_array().unwrap().len(), 1);
        assert!(
            dispatch(
                &mut s,
                ADMIN,
                &req("traverse", json!({"vault":"notes","name":"alpha"}), &reader),
            )
            .is_ok()
        );
        // …writes are not.
        for (method, params) in [
            (
                "memory.add",
                json!({"vault":"notes","name":"gamma","content":"x"}),
            ),
            (
                "memory.edit",
                json!({"vault":"notes","name":"alpha","content":"x"}),
            ),
            ("memory.remove", json!({"vault":"notes","name":"alpha"})),
            (
                "link.add",
                json!({"vault":"notes","source":"alpha","relation":"r","target":"beta"}),
            ),
            (
                "link.remove",
                json!({"vault":"notes","source":"alpha","relation":"related-to","target":"beta"}),
            ),
        ] {
            let err = dispatch(&mut s, ADMIN, &req(method, params, &reader)).unwrap_err();
            assert!(err.to_string().contains("read-only"), "{method}: {err}");
        }
    }

    #[test]
    fn expired_capability_is_rejected() {
        let (_t, dirs, s, cap) = setup();
        drop(s);
        // Backdate the capability on disk and reload — issue() clamps TTLs to
        // at least a minute, so expiry can't be produced through the API.
        let registry = dirs.registry();
        let mut raw: Value =
            serde_json::from_str(&std::fs::read_to_string(&registry).unwrap()).unwrap();
        raw["capabilities"][0]["expires_at"] = json!(chrono::Utc::now().timestamp() - 1);
        std::fs::write(&registry, serde_json::to_vec(&raw).unwrap()).unwrap();
        let mut s = Store::load(dirs, Box::new(TestEmbedder)).unwrap();
        let err = dispatch(
            &mut s,
            ADMIN,
            &req("memory.list", json!({"vault":"notes"}), &cap),
        )
        .unwrap_err();
        assert!(err.to_string().contains("expired"), "{err}");
    }

    /// The admin token holds no grants, so before this it died in
    /// `Store::capability()` on every node/link method. It now resolves the
    /// vault by selector instead — that is what lets the web bridge, which has
    /// only this token, back the vault viewer.
    #[test]
    fn admin_token_reaches_nodes_and_links() {
        let (_t, _dirs, mut s, _cap) = setup();
        let mut call = |method: &str, params: Value| {
            dispatch(&mut s, ADMIN, &req(method, params, ADMIN)).unwrap()
        };
        for (name, content) in [("alpha", "first"), ("beta", "second")] {
            let node = call(
                "memory.add",
                json!({"vault":"global/notes","name":name,"content":content}),
            );
            assert_eq!(node["name"], name);
        }
        assert_eq!(
            call("memory.get", json!({"vault":"notes","name":"alpha"}))["content"],
            "first"
        );
        assert_eq!(
            call("memory.list", json!({"vault":"notes"}))
                .as_array()
                .unwrap()
                .len(),
            2
        );
        call(
            "link.add",
            json!({"vault":"notes","source":"alpha","relation":"related-to","target":"beta"}),
        );
        assert_eq!(
            call("link.list", json!({"vault":"notes","node":"alpha"}))
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let edited = call(
            "memory.edit",
            json!({"vault":"notes","name":"alpha","new_name":"gamma","content":"rewritten"}),
        );
        assert_eq!(edited["name"], "gamma");
        assert_eq!(edited["content"], "rewritten");
        assert!(
            !call("search", json!({"vault":"notes","query":"rewritten"}))
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert!(
            !call("traverse", json!({"vault":"notes","name":"gamma"}))["nodes"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        call(
            "link.remove",
            json!({"vault":"notes","source":"gamma","relation":"related-to","target":"beta"}),
        );
        assert!(
            call("link.list", json!({"vault":"notes","node":"gamma"}))
                .as_array()
                .unwrap()
                .is_empty()
        );
        call("memory.remove", json!({"vault":"notes","name":"beta"}));
        assert_eq!(
            call("memory.list", json!({"vault":"notes"}))
                .as_array()
                .unwrap()
                .len(),
            1
        );
    }

    /// A whole-vault fetch has to show what `traverse` structurally cannot:
    /// nodes with no links at all, and components not reachable from any one
    /// start node.
    #[test]
    fn graph_includes_isolated_nodes_and_disjoint_components() {
        let (_t, _dirs, mut s, cap) = setup();
        for name in ["alpha", "beta", "lonely", "island-a", "island-b"] {
            dispatch(
                &mut s,
                ADMIN,
                &req(
                    "memory.add",
                    json!({"vault":"notes","name":name,"content":name}),
                    ADMIN,
                ),
            )
            .unwrap();
        }
        for (source, target) in [("alpha", "beta"), ("island-a", "island-b")] {
            dispatch(
                &mut s,
                ADMIN,
                &req(
                    "link.add",
                    json!({"vault":"notes","source":source,"relation":"related-to","target":target}),
                    ADMIN,
                ),
            )
            .unwrap();
        }
        let graph = dispatch(
            &mut s,
            ADMIN,
            &req("memory.graph", json!({"vault":"notes"}), ADMIN),
        )
        .unwrap();
        let names: Vec<&str> = graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["alpha", "beta", "island-a", "island-b", "lonely"]);
        assert_eq!(graph["links"].as_array().unwrap().len(), 2);
        assert_eq!(graph["links"][0]["source"], "alpha");
        assert_eq!(graph["links"][0]["relation"], "related-to");
        assert_eq!(graph["links"][0]["target"], "beta");
        assert_eq!(graph["vault"], "global/notes");
        // `traverse` from one end reaches its own component and nothing else,
        // which is precisely why the new RPC exists.
        let reached = dispatch(
            &mut s,
            ADMIN,
            &req(
                "traverse",
                json!({"vault":"notes","name":"alpha","depth":32}),
                ADMIN,
            ),
        )
        .unwrap();
        assert_eq!(reached["nodes"].as_array().unwrap().len(), 2);
        // A capability reads the graph the same way an agent reads anything.
        let graph = dispatch(
            &mut s,
            ADMIN,
            &req("memory.graph", json!({"vault":"notes"}), &cap),
        )
        .unwrap();
        assert_eq!(graph["nodes"].as_array().unwrap().len(), 5);
        // …and a token that is neither is still refused.
        let err = dispatch(
            &mut s,
            ADMIN,
            &req("memory.graph", json!({"vault":"notes"}), "not-a-token"),
        )
        .unwrap_err();
        assert!(err.to_string().contains("capability"), "{err}");
        // Empty auth never reaches the store at all.
        let err = dispatch(
            &mut s,
            ADMIN,
            &req("memory.graph", json!({"vault":"notes"}), ""),
        )
        .unwrap_err();
        assert!(err.to_string().contains("unauthorized"), "{err}");
    }

    /// Two workspaces may hold same-named vaults, so an admin call naming a
    /// `workspace/<name>` selector must be narrowed by its `workspace` param —
    /// the same rule `vault.remove` follows.
    #[test]
    fn admin_narrows_workspace_selectors_by_workspace() {
        let (temp, _dirs, mut s, _cap) = setup();
        for workspace in ["one", "two"] {
            s.create_vault(
                "local",
                VaultScope::Workspace,
                Some(workspace.into()),
                Some(temp.path().join(format!("{workspace}.sqlite3"))),
            )
            .unwrap();
        }
        dispatch(
            &mut s,
            ADMIN,
            &req(
                "memory.add",
                json!({"vault":"workspace/local","workspace":"one","name":"only-in-one","content":"x"}),
                ADMIN,
            ),
        )
        .unwrap();
        let graph = dispatch(
            &mut s,
            ADMIN,
            &req(
                "memory.graph",
                json!({"vault":"workspace/local","workspace":"two"}),
                ADMIN,
            ),
        )
        .unwrap();
        assert!(graph["nodes"].as_array().unwrap().is_empty());
        // Without the workspace the selector matches both and must not guess.
        let err = dispatch(
            &mut s,
            ADMIN,
            &req("memory.graph", json!({"vault":"workspace/local"}), ADMIN),
        )
        .unwrap_err();
        assert!(err.to_string().contains("ambiguous"), "{err}");
    }
}
