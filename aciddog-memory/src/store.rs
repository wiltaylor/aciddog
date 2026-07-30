use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::Utc;
use rand::RngCore;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::sync::Once;
use uuid::Uuid;

use crate::dirs::{Dirs, private_dir};
use crate::embed::Embedder;
use crate::model::{Access, Capability, Grant, Link, Node, VaultMeta, VaultScope};

#[derive(Default, Serialize, Deserialize)]
struct RegistryFile {
    #[serde(default)]
    vaults: Vec<VaultMeta>,
    #[serde(default)]
    capabilities: Vec<Capability>,
}

/// Who is asking for a node/link operation.
///
/// Agents present a capability token issued by `session.issue`, which names
/// the vaults they may touch and whether they may write. The daemon's **admin**
/// token has no grants at all — it resolves a vault by selector the way
/// `vault.remove` does and may read and write any of them. That is what lets
/// the web bridge, which holds only the admin token, back a human-facing vault
/// viewer without minting itself a capability per request.
#[derive(Clone, Copy, Debug)]
pub enum Caller<'a> {
    /// An agent's issued capability token.
    Capability(&'a str),
    /// The admin token, optionally narrowing `workspace/<name>` selectors to
    /// one workspace (the shape `vault.remove` already uses).
    Admin { workspace: Option<&'a str> },
}

pub struct Store {
    dirs: Dirs,
    registry: RegistryFile,
    embedder: Box<dyn Embedder>,
}

impl Store {
    pub fn load(dirs: Dirs, embedder: Box<dyn Embedder>) -> Result<Self> {
        private_dir(&dirs.data)?;
        private_dir(&dirs.config)?;
        private_dir(&dirs.global_vaults())?;
        let registry = match std::fs::read_to_string(dirs.registry()) {
            Ok(value) => serde_json::from_str(&value).context("parse memory registry")?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => RegistryFile::default(),
            Err(error) => return Err(error.into()),
        };
        Ok(Self {
            dirs,
            registry,
            embedder,
        })
    }

    fn save(&self) -> Result<()> {
        let target = self.dirs.registry();
        let temp = target.with_extension("json.tmp");
        std::fs::write(&temp, serde_json::to_vec_pretty(&self.registry)?)?;
        std::fs::rename(temp, target)?;
        Ok(())
    }

    pub fn vaults(&self) -> Vec<VaultMeta> {
        self.registry.vaults.clone()
    }

    pub fn create_vault(
        &mut self,
        name: &str,
        scope: VaultScope,
        workspace: Option<String>,
        path: Option<PathBuf>,
    ) -> Result<VaultMeta> {
        validate_slug(name)?;
        if scope == VaultScope::Workspace && workspace.as_deref().is_none_or(str::is_empty) {
            bail!("workspace scope requires a workspace id");
        }
        if self
            .registry
            .vaults
            .iter()
            .any(|v| v.name == name && v.scope == scope && v.workspace == workspace)
        {
            bail!("vault already exists");
        }
        let id = Uuid::new_v4().to_string();
        let path = path.unwrap_or_else(|| self.dirs.global_vaults().join(format!("{id}.sqlite3")));
        if let Some(parent) = path.parent() {
            private_dir(parent)?;
        }
        init_db(&path)?;
        let meta = VaultMeta {
            id,
            name: name.into(),
            scope,
            workspace,
            path: path.display().to_string(),
        };
        self.registry.vaults.push(meta.clone());
        self.save()?;
        Ok(meta)
    }

    pub fn remove_vault(&mut self, selector: &str, workspace: Option<&str>) -> Result<VaultMeta> {
        let vault = self.resolve_admin(selector, workspace)?.clone();
        std::fs::remove_file(&vault.path).with_context(|| format!("remove {}", vault.path))?;
        self.registry.vaults.retain(|v| v.id != vault.id);
        for capability in &mut self.registry.capabilities {
            capability.grants.retain(|g| g.vault_id != vault.id);
        }
        self.save()?;
        Ok(vault)
    }

    pub fn issue(
        &mut self,
        agent: String,
        workspace: String,
        grants: Vec<(String, Access)>,
        ttl_secs: i64,
    ) -> Result<Capability> {
        let mut resolved = Vec::new();
        for (selector, access) in grants {
            let vault = self.resolve_admin(&selector, Some(&workspace))?;
            if vault.scope == VaultScope::Workspace
                && vault.workspace.as_deref() != Some(&workspace)
            {
                bail!("workspace vault does not belong to agent workspace");
            }
            resolved.push(Grant {
                vault_id: vault.id.clone(),
                access,
            });
        }
        let mut bytes = [0u8; 32];
        rand::rng().fill_bytes(&mut bytes);
        let token = bytes.iter().map(|b| format!("{b:02x}")).collect();
        let capability = Capability {
            token,
            agent,
            workspace,
            grants: resolved,
            expires_at: Utc::now().timestamp() + ttl_secs.clamp(60, 30 * 24 * 3600),
        };
        self.registry
            .capabilities
            .retain(|c| c.expires_at > Utc::now().timestamp());
        self.registry.capabilities.push(capability.clone());
        self.save()?;
        Ok(capability)
    }

    pub fn revoke(&mut self, token: &str) -> Result<bool> {
        let before = self.registry.capabilities.len();
        self.registry.capabilities.retain(|c| c.token != token);
        let changed = before != self.registry.capabilities.len();
        if changed {
            self.save()?;
        }
        Ok(changed)
    }

    pub fn revoke_agent(&mut self, agent: &str, workspace: &str) -> Result<usize> {
        let before = self.registry.capabilities.len();
        self.registry
            .capabilities
            .retain(|c| c.agent != agent || c.workspace != workspace);
        let removed = before - self.registry.capabilities.len();
        if removed > 0 {
            self.save()?;
        }
        Ok(removed)
    }

    pub fn accessible(&self, token: &str) -> Result<Vec<Value>> {
        let capability = self.capability(token)?;
        Ok(capability.grants.iter().filter_map(|grant| {
            self.registry.vaults.iter().find(|v| v.id == grant.vault_id)
                .map(|v| json!({"selector": v.selector(), "name": v.name, "scope": v.scope, "access": grant.access}))
        }).collect())
    }

    /// Resolve a capability token, distinguishing *aged out* from *gone*.
    ///
    /// The two are different diagnoses and the caller acts on them
    /// differently: an expired capability means a session outlived its TTL, a
    /// missing one means something took the capability away (`session.revoke`,
    /// `session.revoke_agent`) or it was never issued. Folding both into one
    /// "invalid or expired" string sent t-2da26a892357 chasing a 24h TTL that
    /// could not possibly have lapsed in the five minutes the session had been
    /// up — it had in fact been revoked by an agent-definition save.
    fn capability(&self, token: &str) -> Result<&Capability> {
        let now = Utc::now().timestamp();
        match self
            .registry
            .capabilities
            .iter()
            .find(|c| ct_eq(&c.token, token))
        {
            Some(capability) if capability.expires_at > now => Ok(capability),
            Some(_) => bail!("memory capability expired"),
            None => bail!("unknown or revoked memory capability"),
        }
    }

    /// Resolve `selector` to a vault for `caller`, refusing a write the caller
    /// is not entitled to. The admin token resolves by selector alone and is
    /// always allowed to write.
    fn authorized(
        &self,
        caller: Caller<'_>,
        selector: &str,
        write: bool,
    ) -> Result<(&VaultMeta, Access)> {
        let token = match caller {
            Caller::Admin { workspace } => {
                return Ok((self.resolve_admin(selector, workspace)?, Access::Write));
            }
            Caller::Capability(token) => token,
        };
        let cap = self.capability(token)?;
        let candidates: Vec<_> = cap
            .grants
            .iter()
            .filter_map(|g| {
                self.registry
                    .vaults
                    .iter()
                    .find(|v| v.id == g.vault_id)
                    .and_then(|v| {
                        let matches = selector == v.selector() || selector == v.name;
                        matches.then_some((v, g.access.clone()))
                    })
            })
            .collect();
        if candidates.is_empty() {
            bail!("vault is not accessible with this capability");
        }
        if candidates.len() > 1 {
            bail!("vault name is ambiguous; use global/<name> or workspace/<name>");
        }
        let (vault, access) = candidates.into_iter().next().unwrap();
        if write && !access.can_write() {
            bail!("vault grant is read-only");
        }
        Ok((vault, access))
    }

    fn resolve_admin(&self, selector: &str, workspace: Option<&str>) -> Result<&VaultMeta> {
        let candidates: Vec<_> = self
            .registry
            .vaults
            .iter()
            .filter(|vault| match selector.split_once('/') {
                Some(("global", name)) => vault.scope == VaultScope::Global && vault.name == name,
                Some(("workspace", name)) => {
                    vault.scope == VaultScope::Workspace
                        && vault.name == name
                        && workspace.is_none_or(|w| vault.workspace.as_deref() == Some(w))
                }
                Some(_) => false,
                None => {
                    vault.name == selector
                        && (vault.scope == VaultScope::Global
                            || workspace.is_none_or(|w| vault.workspace.as_deref() == Some(w)))
                }
            })
            .collect();
        match candidates.as_slice() {
            [vault] => Ok(vault),
            [] => bail!("vault not found"),
            _ => bail!("vault name is ambiguous; use a scoped selector"),
        }
    }

    pub fn add_node(
        &self,
        caller: Caller<'_>,
        vault: &str,
        name: &str,
        content: &str,
    ) -> Result<Node> {
        validate_name(name)?;
        let (vault, _) = self.authorized(caller, vault, true)?;
        let embedding = self.embedder.embed(&format!("{name}\n{content}"), false)?;
        let connection = open_db(Path::new(&vault.path))?;
        let id = Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        connection.execute(
            "INSERT INTO nodes(id,name,content,created_at,updated_at) VALUES (?1,?2,?3,?4,?4)",
            params![id, name, content, now],
        )?;
        connection.execute(
            "INSERT INTO node_vectors(rowid,embedding) VALUES (?1,?2)",
            params![connection.last_insert_rowid(), floats_to_blob(&embedding)],
        )?;
        get_node_db(&connection, name)
    }

    pub fn get_node(&self, caller: Caller<'_>, vault: &str, name: &str) -> Result<Node> {
        let (vault, _) = self.authorized(caller, vault, false)?;
        get_node_db(&open_db(Path::new(&vault.path))?, name)
    }

    pub fn list_nodes(&self, caller: Caller<'_>, vault: &str) -> Result<Vec<Node>> {
        let (vault, _) = self.authorized(caller, vault, false)?;
        let connection = open_db(Path::new(&vault.path))?;
        let mut statement = connection
            .prepare("SELECT id,name,content,created_at,updated_at FROM nodes ORDER BY name")?;
        Ok(statement
            .query_map([], node_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?)
    }

    pub fn edit_node(
        &self,
        caller: Caller<'_>,
        vault: &str,
        name: &str,
        new_name: Option<&str>,
        content: Option<&str>,
    ) -> Result<Node> {
        let (vault, _) = self.authorized(caller, vault, true)?;
        let connection = open_db(Path::new(&vault.path))?;
        let old = get_node_db(&connection, name)?;
        let new_name = new_name.unwrap_or(&old.name);
        validate_name(new_name)?;
        let content = content.unwrap_or(&old.content);
        let embedding = self
            .embedder
            .embed(&format!("{new_name}\n{content}"), false)?;
        let rowid: i64 =
            connection.query_row("SELECT rowid FROM nodes WHERE id=?1", [&old.id], |r| {
                r.get(0)
            })?;
        connection.execute(
            "UPDATE nodes SET name=?1,content=?2,updated_at=?3 WHERE id=?4",
            params![new_name, content, Utc::now().to_rfc3339(), old.id],
        )?;
        connection.execute(
            "UPDATE node_vectors SET embedding=?1 WHERE rowid=?2",
            params![floats_to_blob(&embedding), rowid],
        )?;
        get_node_db(&connection, new_name)
    }

    pub fn remove_node(&self, caller: Caller<'_>, vault: &str, name: &str) -> Result<()> {
        let (vault, _) = self.authorized(caller, vault, true)?;
        let connection = open_db(Path::new(&vault.path))?;
        let rowid: Option<i64> = connection
            .query_row("SELECT rowid FROM nodes WHERE name=?1", [name], |r| {
                r.get(0)
            })
            .optional()?;
        let Some(rowid) = rowid else {
            bail!("memory node not found");
        };
        connection.execute("DELETE FROM node_vectors WHERE rowid=?1", [rowid])?;
        let changed = connection.execute("DELETE FROM nodes WHERE rowid=?1", [rowid])?;
        if changed == 0 {
            bail!("memory node not found");
        }
        Ok(())
    }

    pub fn add_link(
        &self,
        caller: Caller<'_>,
        vault: &str,
        source: &str,
        relation: &str,
        target: &str,
    ) -> Result<Link> {
        validate_relation(relation)?;
        let (vault, _) = self.authorized(caller, vault, true)?;
        let connection = open_db(Path::new(&vault.path))?;
        let source_id: String = connection
            .query_row("SELECT id FROM nodes WHERE name=?1", [source], |r| r.get(0))
            .context("source node not found")?;
        let target_id: String = connection
            .query_row("SELECT id FROM nodes WHERE name=?1", [target], |r| r.get(0))
            .context("target node not found")?;
        connection.execute(
            "INSERT INTO links(source_id,target_id,relation) VALUES (?1,?2,?3)",
            params![source_id, target_id, relation],
        )?;
        Ok(Link {
            source: source.into(),
            target: target.into(),
            relation: relation.into(),
        })
    }

    pub fn remove_link(
        &self,
        caller: Caller<'_>,
        vault: &str,
        source: &str,
        relation: &str,
        target: &str,
    ) -> Result<()> {
        let (vault, _) = self.authorized(caller, vault, true)?;
        let connection = open_db(Path::new(&vault.path))?;
        let changed = connection.execute("DELETE FROM links WHERE source_id=(SELECT id FROM nodes WHERE name=?1) AND target_id=(SELECT id FROM nodes WHERE name=?2) AND relation=?3", params![source,target,relation])?;
        if changed == 0 {
            bail!("memory link not found");
        }
        Ok(())
    }

    pub fn links(
        &self,
        caller: Caller<'_>,
        vault: &str,
        node: &str,
        direction: &str,
    ) -> Result<Vec<Link>> {
        let (vault, _) = self.authorized(caller, vault, false)?;
        let connection = open_db(Path::new(&vault.path))?;
        links_db(&connection, node, direction)
    }

    /// The whole vault in one read: every node and every link.
    ///
    /// `traverse` only reaches the connected component of its start node, and
    /// `link.list` needs a node to ask about — neither can show an isolated
    /// node or a second component, which is exactly what a graph view has to
    /// draw. One connection, one pass.
    pub fn graph(&self, caller: Caller<'_>, vault: &str) -> Result<Value> {
        let (vault, _) = self.authorized(caller, vault, false)?;
        let connection = open_db(Path::new(&vault.path))?;
        let mut statement = connection
            .prepare("SELECT id,name,content,created_at,updated_at FROM nodes ORDER BY name")?;
        let nodes = statement
            .query_map([], node_row)?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut statement = connection.prepare(
            "SELECT s.name,t.name,l.relation FROM links l JOIN nodes s ON s.id=l.source_id \
             JOIN nodes t ON t.id=l.target_id ORDER BY s.name,l.relation,t.name",
        )?;
        let links = statement
            .query_map([], |r| {
                Ok(Link {
                    source: r.get(0)?,
                    target: r.get(1)?,
                    relation: r.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        Ok(json!({"vault": vault.selector(), "nodes": nodes, "links": links}))
    }

    pub fn traverse(
        &self,
        caller: Caller<'_>,
        vault: &str,
        start: &str,
        direction: &str,
        depth: usize,
    ) -> Result<Value> {
        let (vault, _) = self.authorized(caller, vault, false)?;
        let connection = open_db(Path::new(&vault.path))?;
        get_node_db(&connection, start)?;
        let mut seen = HashSet::from([start.to_string()]);
        let mut queue = VecDeque::from([(start.to_string(), 0usize)]);
        let mut nodes = Vec::new();
        let mut links = Vec::new();
        while let Some((name, level)) = queue.pop_front() {
            nodes.push(json!({"node": get_node_db(&connection, &name)?, "depth": level}));
            if level >= depth.min(32) {
                continue;
            }
            for link in links_db(&connection, &name, direction)? {
                let next = if link.source == name {
                    &link.target
                } else {
                    &link.source
                };
                if seen.insert(next.clone()) {
                    queue.push_back((next.clone(), level + 1));
                }
                links.push(link);
            }
        }
        Ok(json!({"nodes": nodes, "links": links}))
    }

    pub fn search(
        &self,
        caller: Caller<'_>,
        vault_selector: Option<&str>,
        query: &str,
        limit: usize,
    ) -> Result<Vec<Value>> {
        let vaults: Vec<_> = match (vault_selector, caller) {
            (Some(selector), _) => vec![self.authorized(caller, selector, false)?.0],
            // "every vault I can reach" only means something for a capability;
            // the admin token can reach all of them, and searching the whole
            // installation is not a thing any caller has asked for.
            (None, Caller::Admin { .. }) => bail!("a vault selector is required"),
            (None, Caller::Capability(token)) => self
                .capability(token)?
                .grants
                .iter()
                .filter_map(|g| self.registry.vaults.iter().find(|v| v.id == g.vault_id))
                .collect(),
        };
        let query_vector = self.embedder.embed(query, true)?;
        let mut output = Vec::new();
        for vault in vaults {
            let connection = open_db(Path::new(&vault.path))?;
            let lexical = lexical_scores(&connection, query, limit * 4)?;
            let semantic = semantic_scores(&connection, &query_vector, limit * 4)?;
            let mut ids: HashSet<String> = lexical.keys().cloned().collect();
            ids.extend(semantic.keys().cloned());
            for id in ids {
                let node = connection.query_row(
                    "SELECT id,name,content,created_at,updated_at FROM nodes WHERE id=?1",
                    [&id],
                    node_row,
                )?;
                let lexical_score = lexical.get(&id).copied();
                let semantic_score = semantic.get(&id).copied();
                let score =
                    lexical_score.unwrap_or(0.0) * 0.45 + semantic_score.unwrap_or(0.0) * 0.55;
                output.push(json!({"vault": vault.selector(), "node": node, "score": score, "lexical_score": lexical_score, "semantic_score": semantic_score}));
            }
        }
        output.sort_by(|a, b| {
            b["score"]
                .as_f64()
                .partial_cmp(&a["score"].as_f64())
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a["node"]["name"].as_str().cmp(&b["node"]["name"].as_str()))
        });
        output.truncate(limit.clamp(1, 100));
        Ok(output)
    }
}

/// Bump when the vault schema changes and add a migration arm in `migrate`.
const SCHEMA_VERSION: i64 = 1;

fn init_db(path: &Path) -> Result<()> {
    register_vec();
    let connection = Connection::open(path)?;
    connection.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
    migrate(&connection, path)?;
    Ok(())
}
fn open_db(path: &Path) -> Result<Connection> {
    register_vec();
    let c = Connection::open(path)?;
    c.execute_batch("PRAGMA foreign_keys=ON")?;
    migrate(&c, path)?;
    Ok(c)
}
/// Versioned schema (PRAGMA user_version). v0 covers both a fresh file and a
/// pre-versioning vault — the IF NOT EXISTS batch handles either; future
/// versions add `if version < N { … }` arms between the batch and the stamp.
fn migrate(c: &Connection, path: &Path) -> Result<()> {
    let version: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    if version > SCHEMA_VERSION {
        bail!(
            "vault {} has schema v{version}, newer than this build (v{SCHEMA_VERSION}) — update aciddog-memory",
            path.display()
        );
    }
    c.execute_batch("
        CREATE TABLE IF NOT EXISTS nodes(id TEXT PRIMARY KEY,name TEXT NOT NULL UNIQUE,content TEXT NOT NULL,created_at TEXT NOT NULL,updated_at TEXT NOT NULL);
        CREATE TABLE IF NOT EXISTS links(source_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,target_id TEXT NOT NULL REFERENCES nodes(id) ON DELETE CASCADE,relation TEXT NOT NULL,PRIMARY KEY(source_id,target_id,relation));
        CREATE VIRTUAL TABLE IF NOT EXISTS node_vectors USING vec0(embedding float[384] distance_metric=cosine);
        CREATE VIRTUAL TABLE IF NOT EXISTS nodes_fts USING fts5(name,content,content='nodes',content_rowid='rowid');
        CREATE TRIGGER IF NOT EXISTS nodes_ai AFTER INSERT ON nodes BEGIN INSERT INTO nodes_fts(rowid,name,content) VALUES(new.rowid,new.name,new.content); END;
        CREATE TRIGGER IF NOT EXISTS nodes_ad AFTER DELETE ON nodes BEGIN INSERT INTO nodes_fts(nodes_fts,rowid,name,content) VALUES('delete',old.rowid,old.name,old.content); END;
        CREATE TRIGGER IF NOT EXISTS nodes_au AFTER UPDATE ON nodes BEGIN INSERT INTO nodes_fts(nodes_fts,rowid,name,content) VALUES('delete',old.rowid,old.name,old.content); INSERT INTO nodes_fts(rowid,name,content) VALUES(new.rowid,new.name,new.content); END;")?;
    c.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    Ok(())
}
fn node_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Node> {
    Ok(Node {
        id: row.get(0)?,
        name: row.get(1)?,
        content: row.get(2)?,
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
    })
}
fn get_node_db(c: &Connection, name: &str) -> Result<Node> {
    c.query_row(
        "SELECT id,name,content,created_at,updated_at FROM nodes WHERE name=?1",
        [name],
        node_row,
    )
    .optional()?
    .context("memory node not found")
}
fn links_db(c: &Connection, node: &str, direction: &str) -> Result<Vec<Link>> {
    if !matches!(direction, "incoming" | "outgoing" | "both") {
        bail!("direction must be incoming, outgoing, or both");
    }
    let sql = "SELECT s.name,t.name,l.relation FROM links l JOIN nodes s ON s.id=l.source_id JOIN nodes t ON t.id=l.target_id WHERE (?2 IN ('outgoing','both') AND s.name=?1) OR (?2 IN ('incoming','both') AND t.name=?1) ORDER BY l.relation,s.name,t.name";
    let mut q = c.prepare(sql)?;
    Ok(q.query_map(params![node, direction], |r| {
        Ok(Link {
            source: r.get(0)?,
            target: r.get(1)?,
            relation: r.get(2)?,
        })
    })?
    .collect::<rusqlite::Result<Vec<_>>>()?)
}
fn lexical_scores(c: &Connection, q: &str, limit: usize) -> Result<HashMap<String, f64>> {
    let query = q
        .split_whitespace()
        .map(|term| format!("\"{}\"", term.replace('\"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ");
    if query.is_empty() {
        return Ok(HashMap::new());
    }
    let mut s=c.prepare("SELECT n.id,bm25(nodes_fts) FROM nodes_fts JOIN nodes n ON n.rowid=nodes_fts.rowid WHERE nodes_fts MATCH ?1 ORDER BY bm25(nodes_fts) LIMIT ?2")?;
    let rows = s.query_map(params![query, limit as i64], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, f64>(1)?))
    })?;
    let mut out = HashMap::new();
    for row in rows {
        let (id, raw) = row?;
        out.insert(id, 1.0 / (1.0 + raw.abs()));
    }
    Ok(out)
}
fn semantic_scores(c: &Connection, q: &[f32], limit: usize) -> Result<HashMap<String, f64>> {
    let mut s=c.prepare("SELECT n.id,v.distance FROM node_vectors v JOIN nodes n ON n.rowid=v.rowid WHERE v.embedding MATCH ?1 AND k=?2 ORDER BY v.distance")?;
    let rows = s.query_map(params![floats_to_blob(q), limit as i64], |r| {
        Ok((r.get::<_, String>(0)?, 1.0 - r.get::<_, f64>(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<HashMap<_, _>>>()?)
}
fn floats_to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}
fn register_vec() {
    type ExtensionInit = unsafe extern "C" fn(
        *mut rusqlite::ffi::sqlite3,
        *mut *mut std::ffi::c_char,
        *const rusqlite::ffi::sqlite3_api_routines,
    ) -> std::ffi::c_int;
    static INIT: Once = Once::new();
    INIT.call_once(|| unsafe {
        rusqlite::ffi::sqlite3_auto_extension(Some(
            std::mem::transmute::<*const (), ExtensionInit>(
                sqlite_vec::sqlite3_vec_init as *const (),
            ),
        ));
    });
}
fn validate_slug(v: &str) -> Result<()> {
    if v.is_empty()
        || v.len() > 64
        || v.starts_with('-')
        || v.ends_with('-')
        || !v
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        bail!("name must be a kebab-case slug")
    }
    Ok(())
}
fn validate_name(v: &str) -> Result<()> {
    if v.trim() != v || v.is_empty() || v.len() > 200 || v.contains(['\n', '\r']) {
        bail!("node name must be 1-200 characters on one line")
    }
    Ok(())
}
/// Constant-time equality for bearer tokens (local socket, but cheap to do
/// right). Length differences short-circuit — token lengths aren't secret.
pub(crate) fn ct_eq(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}
fn validate_relation(v: &str) -> Result<()> {
    if v.trim() != v
        || v.is_empty()
        || v.len() > 64
        || !v
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        bail!("relation must contain letters, digits, dash, underscore, or dot")
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::TestEmbedder;
    /// These tests all exercise the agent side; the admin side is covered
    /// end-to-end through `dispatch` in daemon.rs.
    fn cap(token: &str) -> Caller<'_> {
        Caller::Capability(token)
    }
    fn setup() -> (tempfile::TempDir, Store, String) {
        let temp = tempfile::tempdir().unwrap();
        let dirs = Dirs {
            config: temp.path().join("c"),
            data: temp.path().join("d"),
            state: temp.path().join("s"),
            runtime: temp.path().join("r"),
        };
        let mut store = Store::load(dirs, Box::new(TestEmbedder)).unwrap();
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
        (temp, store, cap.token)
    }
    #[test]
    fn graph_crud_and_hard_delete() {
        let (_t, s, token) = setup();
        s.add_node(cap(&token), "notes", "alpha", "first").unwrap();
        s.add_node(cap(&token), "notes", "beta", "second").unwrap();
        s.add_link(cap(&token), "notes", "alpha", "related-to", "beta")
            .unwrap();
        assert_eq!(
            s.traverse(cap(&token), "notes", "alpha", "both", 2)
                .unwrap()["nodes"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        s.remove_node(cap(&token), "notes", "beta").unwrap();
        assert!(
            s.links(cap(&token), "notes", "alpha", "both")
                .unwrap()
                .is_empty()
        );
    }
    #[test]
    fn read_only_is_enforced() {
        let (_t, mut s, token) = setup();
        s.add_node(cap(&token), "notes", "alpha", "first").unwrap();
        let reader = s
            .issue(
                "reader".into(),
                "ws".into(),
                vec![("notes".into(), Access::Read)],
                3600,
            )
            .unwrap();
        assert!(s.get_node(cap(&reader.token), "notes", "alpha").is_ok());
        assert!(s.remove_node(cap(&reader.token), "notes", "alpha").is_err());
    }
    #[test]
    fn hybrid_search_finds_nodes() {
        let (_t, s, token) = setup();
        s.add_node(cap(&token), "notes", "rust", "ownership and borrowing")
            .unwrap();
        assert_eq!(
            s.search(cap(&token), None, "ownership", 10).unwrap().len(),
            1
        );
        assert_eq!(
            s.search(cap(&token), None, "ownership?", 10).unwrap().len(),
            1
        );
    }

    #[test]
    fn capabilities_hide_ungranted_vaults_and_revoke_by_agent() {
        let (_t, mut s, token) = setup();
        let secret = s
            .create_vault("secret", VaultScope::Global, None, None)
            .unwrap();
        assert!(
            s.get_node(cap(&token), &secret.selector(), "anything")
                .unwrap_err()
                .to_string()
                .contains("not accessible")
        );
        assert_eq!(s.revoke_agent("agent", "ws").unwrap(), 1);
        assert!(s.accessible(&token).is_err());
    }

    /// A capability that was taken away must not claim it timed out. The
    /// token here has an hour to run when `revoke_agent` drops it — which is
    /// what an agent-definition save used to do to a live instance
    /// (t-2da26a892357) — and "expired" pointed diagnosis at the TTL.
    #[test]
    fn revoked_capability_reports_revoked_not_expired() {
        let (_t, mut s, token) = setup();
        assert!(s.accessible(&token).is_ok());
        assert_eq!(s.revoke_agent("agent", "ws").unwrap(), 1);
        assert_eq!(
            s.accessible(&token).unwrap_err().to_string(),
            "unknown or revoked memory capability"
        );
        // A token that was never issued at all reads the same way: from here
        // there is no telling the two apart.
        assert_eq!(
            s.accessible("deadbeef").unwrap_err().to_string(),
            "unknown or revoked memory capability"
        );
    }

    /// The other half: a capability that really did age out still says so.
    /// `issue` clamps its TTL to at least 60s, so the only way to reach this
    /// state is to walk the clock past it.
    #[test]
    fn aged_out_capability_still_reports_expiry() {
        let (_t, mut s, token) = setup();
        assert!(s.accessible(&token).is_ok());
        s.registry.capabilities[0].expires_at = Utc::now().timestamp() - 1;
        assert_eq!(
            s.accessible(&token).unwrap_err().to_string(),
            "memory capability expired"
        );
    }

    #[test]
    fn schema_migration_stamps_old_vaults_and_refuses_newer() {
        let (_t, s, token) = setup();
        s.add_node(cap(&token), "notes", "alpha", "first").unwrap();
        let path = PathBuf::from(&s.vaults()[0].path);
        // A pre-versioning vault: same tables, user_version never stamped.
        open_db(&path)
            .unwrap()
            .pragma_update(None, "user_version", 0)
            .unwrap();
        let c = open_db(&path).unwrap();
        let version: i64 = c
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION, "migrated and stamped");
        assert_eq!(get_node_db(&c, "alpha").unwrap().content, "first");
        drop(c);
        // A vault stamped by a future build refuses to open.
        open_db(&path)
            .unwrap()
            .pragma_update(None, "user_version", 99)
            .unwrap();
        let err = open_db(&path).unwrap_err().to_string();
        assert!(err.contains("newer than this build"), "{err}");
        assert!(s.get_node(cap(&token), "notes", "alpha").is_err());
    }

    #[test]
    fn workspace_vault_cannot_be_granted_across_workspaces() {
        let (_t, mut s, _token) = setup();
        let path = s.dirs.data.join("local.sqlite3");
        let vault = s
            .create_vault(
                "local",
                VaultScope::Workspace,
                Some("one".into()),
                Some(path),
            )
            .unwrap();
        assert!(
            s.issue(
                "agent".into(),
                "two".into(),
                vec![(vault.selector(), Access::Read)],
                3600
            )
            .is_err()
        );
    }
}
