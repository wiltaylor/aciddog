//! Capability tokens for agent definitions granted access to the aciddog
//! bridge API itself ("meta agents").
//!
//! The memory and remote-control grants are issued by *their* daemons; here
//! the bridge is the API being protected, so the store lives in-process. The
//! token is deliberately **opaque**, not a forge JWT: forge's `Claims` carries
//! only `sub`/`roles`/`iat`/`exp`/`iss` and drops unknown claims on decode, so
//! a scope could not ride on one — and an opaque token buys revocation, which
//! a JWT does not have.
//!
//! Lifecycle: minted in `spawn_agent_definition` (exported as
//! `$ACIDDOG_TOKEN`), revoked when the definition is saved/renamed/deleted or
//! when the spawn fails, and pruned by `reconcile_agents` once the instance's
//! process is gone. There is no TTL — the liveness prune is what stops a
//! stopped agent from keeping a working key forever.

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use base64::Engine;
use serde::{Deserialize, Serialize};

use crate::workspace_store::{AgentDef, ApiScope};

/// Prefix every issued token carries. Callers are routed to the agent-token
/// store on this alone, so it must not collide with a forge JWT (which is
/// three base64url segments separated by dots).
pub const TOKEN_PREFIX: &str = "aciddog_agt_";

/// Grace period for a record that has no pid yet: the spawn is still in
/// flight. Past this, a pid-less record is a spawn that never reported one.
const SPAWN_GRACE_SECS: u64 = 300;

/// One issued capability. `workspace` is the workspace the definition lives
/// in — the scope boundary for `ApiScope::Workspace`, and just provenance for
/// `ApiScope::Global`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiSession {
    pub token: String,
    /// Agent-definition name.
    pub agent: String,
    /// The `--task-agent` registration name of the instance it was minted for.
    pub instance: String,
    pub workspace: String,
    pub scope: ApiScope,
    pub issued_at: u64,
    /// aciddog-run daemon pid, stamped once the spawn reports it. `None`
    /// while the spawn is in flight (or if it never completed).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
}

#[derive(Clone)]
pub struct ApiTokens(Arc<Inner>);

struct Inner {
    sessions: Mutex<HashMap<String, ApiSession>>,
    path: PathBuf,
}

#[derive(Serialize, Deserialize, Default)]
struct StoredFile {
    #[serde(default)]
    sessions: Vec<ApiSession>,
}

fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// 32 bytes from the kernel CSPRNG, base64url. Unlike `taskman::gen_id` there
/// is deliberately **no clock-derived fallback**: a guessable capability is
/// worse than no capability, so a failure here means no grant is issued.
fn mint_token() -> Option<String> {
    use std::io::Read;
    let mut bytes = [0u8; 32];
    let read = std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut bytes));
    if let Err(error) = read {
        tracing::error!(%error, "cannot read /dev/urandom; refusing to mint an api capability");
        return None;
    }
    Some(format!(
        "{TOKEN_PREFIX}{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
    ))
}

impl ApiTokens {
    /// Load the persisted store. A missing or unreadable file starts empty —
    /// running agents then 401 and are re-granted on their next spawn, which
    /// is the safe direction to fail.
    pub fn load(path: PathBuf) -> ApiTokens {
        let sessions = match read_store(&path) {
            Ok(raw) => match serde_json::from_str::<StoredFile>(&raw) {
                Ok(file) => file
                    .sessions
                    .into_iter()
                    .map(|s| (s.token.clone(), s))
                    .collect(),
                Err(error) => {
                    tracing::warn!(path = %path.display(), %error,
                        "unreadable api-token store; starting empty");
                    HashMap::new()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => HashMap::new(),
            Err(error) => {
                tracing::warn!(path = %path.display(), %error,
                    "cannot read api-token store; starting empty");
                HashMap::new()
            }
        };
        if !sessions.is_empty() {
            tracing::info!(count = sessions.len(), "restored agent api capabilities");
        }
        ApiTokens(Arc::new(Inner {
            sessions: Mutex::new(sessions),
            path,
        }))
    }

    /// In-memory-only store (an empty path disables persistence): tests, and
    /// any caller that must not touch the real store.
    pub fn ephemeral() -> ApiTokens {
        ApiTokens::load(PathBuf::new())
    }

    pub fn is_empty(&self) -> bool {
        self.0.sessions.lock().unwrap().is_empty()
    }

    /// Mint a capability for one instance of `def`, or `None` when the
    /// definition carries no `api` grant.
    pub fn issue(&self, workspace: &str, def: &AgentDef, instance: &str) -> Option<String> {
        let grant = def.api?;
        let session = ApiSession {
            token: mint_token()?,
            agent: def.name.clone(),
            instance: instance.to_string(),
            workspace: workspace.to_string(),
            scope: grant.scope,
            issued_at: unix_now(),
            pid: None,
        };
        let token = session.token.clone();
        self.0
            .sessions
            .lock()
            .unwrap()
            .insert(token.clone(), session);
        self.persist();
        tracing::info!(
            workspace = %workspace, agent = %def.name, instance = %instance,
            scope = %grant.scope.as_str(), "issued aciddog api capability"
        );
        Some(token)
    }

    /// Stamp the spawned instance's pid so the liveness prune can see it.
    pub fn attach_pid(&self, token: &str, pid: u32) {
        {
            let mut sessions = self.0.sessions.lock().unwrap();
            match sessions.get_mut(token) {
                Some(session) => session.pid = Some(pid),
                None => return,
            }
        }
        self.persist();
    }

    pub fn lookup(&self, token: &str) -> Option<ApiSession> {
        self.0.sessions.lock().unwrap().get(token).cloned()
    }

    pub fn revoke(&self, token: &str) {
        let removed = self.0.sessions.lock().unwrap().remove(token).is_some();
        if removed {
            self.persist();
        }
    }

    /// Drop every capability held by one definition in one workspace. Called
    /// on definition save (by the *previous* name when renaming) and delete.
    pub fn revoke_agent(&self, workspace: &str, agent: &str) {
        let removed = {
            let mut sessions = self.0.sessions.lock().unwrap();
            let before = sessions.len();
            sessions.retain(|_, s| !(s.workspace == workspace && s.agent == agent));
            before - sessions.len()
        };
        if removed > 0 {
            tracing::info!(%workspace, %agent, count = removed,
                "revoked aciddog api capabilities");
            self.persist();
        }
    }

    /// Instance-liveness prune. `live` maps a workspace id to the pids of its
    /// currently running runner sessions; a workspace absent from the map was
    /// not surveyed this pass and is left untouched (a failed `aciddog-run
    /// sessions` call must not look like "everything stopped"). Workspaces in
    /// `known` but not in `live` still hold their tokens; tokens whose
    /// workspace is in neither are dropped — the workspace is gone.
    pub fn prune(&self, live: &HashMap<String, std::collections::HashSet<u32>>, known: &[String]) {
        let now = unix_now();
        let dropped: Vec<ApiSession> = {
            let mut sessions = self.0.sessions.lock().unwrap();
            let mut dropped = Vec::new();
            sessions.retain(|_, s| {
                let keep = match (live.get(&s.workspace), s.pid) {
                    // Surveyed workspace: the instance must still be running.
                    (Some(pids), Some(pid)) => pids.contains(&pid),
                    // Spawn still in flight (or one that never reported a pid).
                    (Some(_), None) => now.saturating_sub(s.issued_at) < SPAWN_GRACE_SECS,
                    // Not surveyed: keep if the workspace still exists at all.
                    (None, _) => known.iter().any(|id| id == &s.workspace),
                };
                if !keep {
                    dropped.push(s.clone());
                }
                keep
            });
            dropped
        };
        if dropped.is_empty() {
            return;
        }
        for session in &dropped {
            tracing::info!(
                workspace = %session.workspace, agent = %session.agent,
                instance = %session.instance, pid = ?session.pid,
                "pruned aciddog api capability: instance is gone"
            );
        }
        self.persist();
    }

    /// Atomic 0600 JSON write (tmp + rename), the bridge's persistence idiom.
    /// Best effort: a store we cannot persist still works until restart.
    fn persist(&self) {
        let path = &self.0.path;
        if path.as_os_str().is_empty() {
            return; // ephemeral store
        }
        let snapshot: Vec<ApiSession> = {
            let sessions = self.0.sessions.lock().unwrap();
            sessions.values().cloned().collect()
        };
        if let Err(error) = write_private(path, &StoredFile { sessions: snapshot }) {
            tracing::warn!(path = %path.display(), %error, "persist api-token store");
        }
    }
}

/// An empty path is the ephemeral store — never read, never written.
fn read_store(path: &Path) -> std::io::Result<String> {
    if path.as_os_str().is_empty() {
        return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
    }
    std::fs::read_to_string(path)
}

fn write_private(path: &Path, file: &StoredFile) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let body = serde_json::to_vec_pretty(file)?;
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    std::fs::write(&tmp, body)?;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace_store::ApiGrant;
    use std::collections::HashSet;

    fn def(name: &str, scope: Option<ApiScope>) -> AgentDef {
        AgentDef {
            name: name.into(),
            harness: "claude".into(),
            model: None,
            prompt: None,
            system_prompt: None,
            system_prompt_mode: None,
            subscription: None,
            vaults: Vec::new(),
            disabled_tools: Vec::new(),
            remotes: Vec::new(),
            api: scope.map(|scope| ApiGrant { scope }),
            pinned: false,
            task_worktree: true,
            mailbox: true,
            leader: false,
        }
    }

    #[test]
    fn ungranted_definitions_get_no_token() {
        let store = ApiTokens::ephemeral();
        assert!(store.issue("ws1", &def("plain", None), "plain").is_none());
        assert!(store.is_empty());
    }

    #[test]
    fn issue_lookup_and_revoke_round_trip() {
        let store = ApiTokens::ephemeral();
        let token = store
            .issue("ws1", &def("meta", Some(ApiScope::Workspace)), "meta")
            .unwrap();
        assert!(token.starts_with(TOKEN_PREFIX));
        let session = store.lookup(&token).unwrap();
        assert_eq!(session.workspace, "ws1");
        assert_eq!(session.agent, "meta");
        assert_eq!(session.scope, ApiScope::Workspace);
        assert!(store.lookup("aciddog_agt_nope").is_none());
        store.revoke(&token);
        assert!(store.lookup(&token).is_none());
    }

    #[test]
    fn tokens_are_unique_per_issue() {
        let store = ApiTokens::ephemeral();
        let d = def("meta", Some(ApiScope::Global));
        let a = store.issue("ws1", &d, "meta-1").unwrap();
        let b = store.issue("ws1", &d, "meta-2").unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn revoke_agent_drops_only_that_definition_in_that_workspace() {
        let store = ApiTokens::ephemeral();
        let meta = def("meta", Some(ApiScope::Global));
        let other = def("other", Some(ApiScope::Global));
        let a = store.issue("ws1", &meta, "meta-1").unwrap();
        let b = store.issue("ws1", &meta, "meta-2").unwrap();
        let c = store.issue("ws2", &meta, "meta-3").unwrap();
        let d = store.issue("ws1", &other, "other-1").unwrap();
        store.revoke_agent("ws1", "meta");
        assert!(store.lookup(&a).is_none());
        assert!(store.lookup(&b).is_none());
        assert!(store.lookup(&c).is_some());
        assert!(store.lookup(&d).is_some());
    }

    #[test]
    fn prune_drops_dead_instances_and_keeps_unsurveyed_workspaces() {
        let store = ApiTokens::ephemeral();
        let d = def("meta", Some(ApiScope::Workspace));
        let alive = store.issue("ws1", &d, "meta-1").unwrap();
        let dead = store.issue("ws1", &d, "meta-2").unwrap();
        let unsurveyed = store.issue("ws2", &d, "meta-3").unwrap();
        let gone = store.issue("ws3", &d, "meta-4").unwrap();
        store.attach_pid(&alive, 100);
        store.attach_pid(&dead, 200);
        store.attach_pid(&unsurveyed, 300);
        store.attach_pid(&gone, 400);

        let live = HashMap::from([("ws1".to_string(), HashSet::from([100u32]))]);
        store.prune(&live, &["ws1".into(), "ws2".into()]);

        assert!(store.lookup(&alive).is_some());
        assert!(
            store.lookup(&dead).is_none(),
            "stopped instance keeps a key"
        );
        assert!(store.lookup(&unsurveyed).is_some());
        assert!(
            store.lookup(&gone).is_none(),
            "closed workspace keeps a key"
        );
    }

    #[test]
    fn prune_spares_a_spawn_that_has_not_reported_its_pid_yet() {
        let store = ApiTokens::ephemeral();
        let d = def("meta", Some(ApiScope::Workspace));
        let inflight = store.issue("ws1", &d, "meta-1").unwrap();
        let live = HashMap::from([("ws1".to_string(), HashSet::new())]);
        store.prune(&live, &["ws1".into()]);
        assert!(store.lookup(&inflight).is_some());

        // Past the grace period a pid-less record is a spawn that never
        // completed, and its key is dropped.
        {
            let mut sessions = store.0.sessions.lock().unwrap();
            let session = sessions.get_mut(&inflight).unwrap();
            session.issued_at = unix_now() - SPAWN_GRACE_SECS - 1;
        }
        store.prune(&live, &["ws1".into()]);
        assert!(store.lookup(&inflight).is_none());
    }

    #[test]
    fn the_store_survives_a_restart() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("nested/api-tokens.json");
        let store = ApiTokens::load(path.clone());
        let token = store
            .issue("ws1", &def("meta", Some(ApiScope::Global)), "meta-1")
            .unwrap();
        store.attach_pid(&token, 4242);

        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "the token store must not be readable");

        let reloaded = ApiTokens::load(path.clone());
        let session = reloaded.lookup(&token).unwrap();
        assert_eq!(session.scope, ApiScope::Global);
        assert_eq!(session.pid, Some(4242));

        reloaded.revoke(&token);
        assert!(ApiTokens::load(path).lookup(&token).is_none());
    }

    #[test]
    fn a_corrupt_store_starts_empty_rather_than_failing_to_boot() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("api-tokens.json");
        std::fs::write(&path, "{not json").unwrap();
        assert!(ApiTokens::load(path).is_empty());
    }
}
