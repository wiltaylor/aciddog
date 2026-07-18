#![cfg_attr(windows, allow(dead_code))]

use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    crypto::{MasterKey, random_token, token_hash},
    model::{Capability, CommandConfig, Grant, Machine, MachineKind, SshConfig, VncEndpoint},
};

pub struct Store {
    db: Connection,
    key: Option<MasterKey>,
}

impl Store {
    pub fn open(path: &Path, key: Option<MasterKey>) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;
          CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY,value BLOB NOT NULL);
          CREATE TABLE IF NOT EXISTS machines(id TEXT PRIMARY KEY,name TEXT NOT NULL UNIQUE,display_name TEXT NOT NULL,kind TEXT NOT NULL,approved INTEGER NOT NULL,public_key TEXT,ssh_json TEXT,blocked_json TEXT NOT NULL DEFAULT '[]',created_at TEXT NOT NULL,last_seen_at TEXT);
          CREATE TABLE IF NOT EXISTS secrets(machine_id TEXT NOT NULL,key TEXT NOT NULL,value BLOB NOT NULL,PRIMARY KEY(machine_id,key),FOREIGN KEY(machine_id) REFERENCES machines(id) ON DELETE CASCADE);
          CREATE TABLE IF NOT EXISTS pairings(token_hash TEXT PRIMARY KEY,expires_at INTEGER NOT NULL);
          CREATE TABLE IF NOT EXISTS capabilities(token_hash TEXT PRIMARY KEY,json TEXT NOT NULL,revoked INTEGER NOT NULL DEFAULT 0);
          CREATE TABLE IF NOT EXISTS transcripts(id TEXT PRIMARY KEY,machine TEXT NOT NULL,agent TEXT NOT NULL,path TEXT NOT NULL,started_at TEXT NOT NULL,ended_at TEXT,size INTEGER NOT NULL DEFAULT 0);")?;
        for ddl in [
            "ALTER TABLE machines ADD COLUMN command_json TEXT",
            "ALTER TABLE machines ADD COLUMN vnc_json TEXT",
        ] {
            if let Err(error) = db.execute_batch(ddl)
                && !error.to_string().contains("duplicate column")
            {
                return Err(error.into());
            }
        }
        Ok(Self { db, key })
    }
    pub fn locked(&self) -> bool {
        self.key.is_none()
    }
    pub fn setting(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self
            .db
            .query_row("SELECT value FROM settings WHERE key=?", [key], |r| {
                r.get(0)
            })
            .optional()?)
    }
    pub fn set_setting(&self, key: &str, value: &[u8]) -> Result<()> {
        self.db.execute("INSERT INTO settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value",params![key,value])?;
        Ok(())
    }
    pub fn encrypted_setting(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let Some(v) = self.setting(key)? else {
            return Ok(None);
        };
        Ok(Some(self.master()?.decrypt(&v)?))
    }
    pub fn set_encrypted_setting(&self, key: &str, value: &[u8]) -> Result<()> {
        self.set_setting(key, &self.master()?.encrypt(value)?)
    }
    fn master(&self) -> Result<&MasterKey> {
        self.key
            .as_ref()
            .context("remote-control daemon is locked; configure ACIDDOG_REMOTE_MASTER_KEY_FILE")
    }
    pub fn create_pairing(&self) -> Result<(String, i64)> {
        self.master()?;
        let token = random_token();
        let expires = Utc::now().timestamp() + 600;
        self.db.execute(
            "INSERT INTO pairings(token_hash,expires_at) VALUES(?,?)",
            params![token_hash(&token), expires],
        )?;
        Ok((token, expires))
    }
    /// Validate a pairing token without consuming it (the bridge's
    /// endpoint-binary download route checks the code before serving bytes;
    /// `endpoint pair` still consumes it afterwards).
    pub fn check_pairing(&self, token: &str) -> Result<()> {
        let now = Utc::now().timestamp();
        let found: Option<i64> = self
            .db
            .query_row(
                "SELECT expires_at FROM pairings WHERE token_hash=? AND expires_at>=?",
                params![token_hash(token), now],
                |r| r.get(0),
            )
            .optional()?;
        if found.is_none() {
            bail!("pairing code is invalid, expired, or already used")
        }
        Ok(())
    }
    pub fn consume_pairing(&self, token: &str) -> Result<()> {
        let now = Utc::now().timestamp();
        let changed = self.db.execute(
            "DELETE FROM pairings WHERE token_hash=? AND expires_at>=?",
            params![token_hash(token), now],
        )?;
        if changed != 1 {
            bail!("pairing code is invalid, expired, or already used")
        }
        Ok(())
    }
    pub fn upsert_native(&self, name: &str, key: &str) -> Result<Machine> {
        if !crate::model::valid_slug(name) {
            bail!("machine name must be a kebab-case slug")
        };
        let id = uuid::Uuid::new_v4().to_string();
        let now = Utc::now().to_rfc3339();
        self.db.execute("INSERT INTO machines(id,name,display_name,kind,approved,public_key,created_at) VALUES(?,?,?,?,0,?,?) ON CONFLICT(name) DO UPDATE SET public_key=excluded.public_key,approved=0",params![id,name,name,"native",key,now])?;
        self.machine(name)?.context("machine write failed")
    }
    pub fn add_ssh(
        &self,
        name: &str,
        display: &str,
        cfg: &SshConfig,
        secrets: &[(String, String)],
        blocked: &[String],
    ) -> Result<Machine> {
        self.master()?;
        if !crate::model::valid_slug(name) {
            bail!("machine name must be a kebab-case slug")
        };
        for p in blocked {
            regex::Regex::new(p).with_context(|| format!("invalid blocked command regex {p:?}"))?;
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.db.execute("INSERT INTO machines(id,name,display_name,kind,approved,ssh_json,blocked_json,created_at) VALUES(?,?,?,?,1,?,?,?)",params![id,name,display,"ssh",serde_json::to_string(cfg)?,serde_json::to_string(blocked)?,Utc::now().to_rfc3339()])?;
        for (k, v) in secrets {
            self.put_secret(&id, k, v.as_bytes())?;
        }
        self.machine(name)?.context("machine write failed")
    }
    /// Register (or idempotently re-register) a command machine. Unlike
    /// `add_ssh` this stores no secrets, so it works on a locked daemon —
    /// the ephemeral-environment daemon registers machines through here.
    pub fn add_command(
        &self,
        name: &str,
        display: &str,
        cfg: &CommandConfig,
        vnc: Option<&VncEndpoint>,
        blocked: &[String],
    ) -> Result<Machine> {
        if !crate::model::valid_slug(name) {
            bail!("machine name must be a kebab-case slug")
        };
        if cfg.argv.is_empty() {
            bail!("command argv must not be empty")
        }
        for p in blocked {
            regex::Regex::new(p).with_context(|| format!("invalid blocked command regex {p:?}"))?;
        }
        let id = uuid::Uuid::new_v4().to_string();
        self.db.execute("INSERT INTO machines(id,name,display_name,kind,approved,command_json,vnc_json,blocked_json,created_at) VALUES(?,?,?,?,1,?,?,?,?) ON CONFLICT(name) DO UPDATE SET display_name=excluded.display_name,kind=excluded.kind,approved=1,command_json=excluded.command_json,vnc_json=excluded.vnc_json,blocked_json=excluded.blocked_json",params![id,name,display,"command",serde_json::to_string(cfg)?,vnc.map(serde_json::to_string).transpose()?,serde_json::to_string(blocked)?,Utc::now().to_rfc3339()])?;
        self.machine(name)?.context("machine write failed")
    }
    /// Add (or replace, matched by machine name) a grant on the live
    /// capabilities of an agent identity. Returns how many were updated.
    pub fn append_grant(
        &self,
        workspace: &str,
        agent: &str,
        instance: Option<&str>,
        grant: Grant,
    ) -> Result<u32> {
        if self.machine(&grant.machine)?.is_none() {
            bail!("unknown remote machine {}", grant.machine)
        }
        for p in &grant.blocked_commands {
            regex::Regex::new(p)?;
        }
        self.rewrite_capabilities(|cap| {
            if cap.workspace != workspace
                || cap.agent != agent
                || instance.is_some_and(|i| cap.instance.as_deref() != Some(i))
            {
                return false;
            }
            cap.grants.retain(|g| g.machine != grant.machine);
            cap.grants.push(grant.clone());
            true
        })
    }
    /// Strip a machine's grants from every live capability (machine deleted).
    pub fn remove_grants_for_machine(&self, machine: &str) -> Result<u32> {
        self.rewrite_capabilities(|cap| {
            let before = cap.grants.len();
            cap.grants.retain(|g| g.machine != machine);
            cap.grants.len() != before
        })
    }
    fn rewrite_capabilities(&self, mut edit: impl FnMut(&mut Capability) -> bool) -> Result<u32> {
        let mut q = self
            .db
            .prepare("SELECT token_hash,json FROM capabilities WHERE revoked=0")?;
        let rows = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(Result::ok)
            .collect::<Vec<_>>();
        let mut updated = 0;
        for (hash, json) in rows {
            let mut cap: Capability = serde_json::from_str(&json)?;
            if !edit(&mut cap) {
                continue;
            }
            self.db.execute(
                "UPDATE capabilities SET json=? WHERE token_hash=?",
                params![serde_json::to_string(&cap)?, hash],
            )?;
            updated += 1;
        }
        Ok(updated)
    }
    pub fn put_secret(&self, id: &str, name: &str, value: &[u8]) -> Result<()> {
        let encrypted = self.master()?.encrypt(value)?;
        self.db.execute("INSERT INTO secrets(machine_id,key,value) VALUES(?,?,?) ON CONFLICT(machine_id,key) DO UPDATE SET value=excluded.value",params![id,name,encrypted])?;
        Ok(())
    }
    pub fn secret(&self, id: &str, name: &str) -> Result<Option<Vec<u8>>> {
        let value: Option<Vec<u8>> = self
            .db
            .query_row(
                "SELECT value FROM secrets WHERE machine_id=? AND key=?",
                params![id, name],
                |r| r.get(0),
            )
            .optional()?;
        value.map(|v| self.master()?.decrypt(&v)).transpose()
    }
    pub fn approve(&self, name: &str) -> Result<()> {
        if self
            .db
            .execute("UPDATE machines SET approved=1 WHERE name=?", [name])?
            != 1
        {
            bail!("unknown machine {name}")
        }
        Ok(())
    }
    pub fn touch(&self, name: &str) -> Result<()> {
        self.db.execute(
            "UPDATE machines SET last_seen_at=? WHERE name=?",
            params![Utc::now().to_rfc3339(), name],
        )?;
        Ok(())
    }
    pub fn delete_machine(&self, name: &str) -> Result<()> {
        self.db
            .execute("DELETE FROM machines WHERE name=?", [name])?;
        Ok(())
    }
    pub fn machine(&self, name: &str) -> Result<Option<Machine>> {
        self.db.query_row("SELECT id,name,display_name,kind,approved,public_key,ssh_json,blocked_json,created_at,last_seen_at,command_json,vnc_json FROM machines WHERE name=?",[name],row_machine).optional().map_err(Into::into)
    }
    pub fn machine_by_key(&self, key: &str) -> Result<Option<Machine>> {
        self.db.query_row("SELECT id,name,display_name,kind,approved,public_key,ssh_json,blocked_json,created_at,last_seen_at,command_json,vnc_json FROM machines WHERE public_key=?",[key],row_machine).optional().map_err(Into::into)
    }
    pub fn machines(&self) -> Result<Vec<Machine>> {
        let mut q=self.db.prepare("SELECT id,name,display_name,kind,approved,public_key,ssh_json,blocked_json,created_at,last_seen_at,command_json,vnc_json FROM machines ORDER BY name")?;
        Ok(q.query_map([], row_machine)?
            .filter_map(Result::ok)
            .collect())
    }
    pub fn issue(
        &self,
        workspace: &str,
        agent: &str,
        instance: Option<String>,
        grants: Vec<Grant>,
    ) -> Result<String> {
        for g in &grants {
            if self.machine(&g.machine)?.is_none() {
                bail!("unknown remote machine {}", g.machine)
            }
            for p in &g.blocked_commands {
                regex::Regex::new(p)?;
            }
        }
        let token = random_token();
        let now = Utc::now().timestamp();
        let cap = Capability {
            token: token.clone(),
            workspace: workspace.into(),
            agent: agent.into(),
            instance,
            grants,
            expires_at: now + 86400,
            last_used_at: now,
        };
        self.db.execute(
            "INSERT INTO capabilities(token_hash,json) VALUES(?,?)",
            params![token_hash(&token), serde_json::to_string(&cap)?],
        )?;
        Ok(token)
    }
    pub fn capability(&self, token: &str) -> Result<Capability> {
        let hash = token_hash(token);
        let row: Option<(String, bool)> = self
            .db
            .query_row(
                "SELECT json,revoked FROM capabilities WHERE token_hash=?",
                [&hash],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let Some((json, false)) = row else {
            bail!("unauthorized")
        };
        let mut cap: Capability = serde_json::from_str(&json)?;
        let now = Utc::now().timestamp();
        if cap.expires_at < now {
            bail!("remote capability expired")
        };
        cap.last_used_at = now;
        cap.expires_at = now + 86400;
        self.db.execute(
            "UPDATE capabilities SET json=? WHERE token_hash=?",
            params![serde_json::to_string(&cap)?, hash],
        )?;
        Ok(cap)
    }
    pub fn revoke_agent_tokens(&self, workspace: &str, agent: &str) -> Result<Vec<String>> {
        let mut q = self
            .db
            .prepare("SELECT token_hash,json FROM capabilities WHERE revoked=0")?;
        let rows = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(Result::ok)
            .collect::<Vec<_>>();
        let mut revoked = Vec::new();
        for (hash, json) in rows {
            let cap: Capability = serde_json::from_str(&json)?;
            if cap.workspace == workspace && cap.agent == agent {
                self.db.execute(
                    "UPDATE capabilities SET revoked=1 WHERE token_hash=?",
                    [&hash],
                )?;
                revoked.push(hash);
            }
        }
        Ok(revoked)
    }
    pub fn revoke_token(&self, token: &str) -> Result<bool> {
        Ok(self.db.execute(
            "UPDATE capabilities SET revoked=1 WHERE token_hash=? AND revoked=0",
            [token_hash(token)],
        )? == 1)
    }
}

fn row_machine(row: &rusqlite::Row<'_>) -> rusqlite::Result<Machine> {
    let kind: String = row.get(3)?;
    let ssh: Option<String> = row.get(6)?;
    let blocked: String = row.get(7)?;
    let command: Option<String> = row.get(10)?;
    let vnc: Option<String> = row.get(11)?;
    Ok(Machine {
        id: row.get(0)?,
        name: row.get(1)?,
        display_name: row.get(2)?,
        kind: match kind.as_str() {
            "ssh" => MachineKind::Ssh,
            "command" => MachineKind::Command,
            _ => MachineKind::Native,
        },
        approved: row.get(4)?,
        online: false,
        public_key: row.get(5)?,
        ssh: ssh.and_then(|v| serde_json::from_str(&v).ok()),
        command: command.and_then(|v| serde_json::from_str(&v).ok()),
        vnc: vnc.and_then(|v| serde_json::from_str(&v).ok()),
        blocked_commands: serde_json::from_str(&blocked).unwrap_or_default(),
        created_at: row.get(8)?,
        last_seen_at: row.get(9)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(
            &temp.path().join("store.sqlite3"),
            Some(MasterKey::test_key()),
        )
        .unwrap();
        (temp, store)
    }

    #[test]
    fn check_pairing_validates_without_consuming() {
        let (_temp, store) = store();
        let (token, _) = store.create_pairing().unwrap();
        // Checking is repeatable — it must not burn the single-use token.
        store.check_pairing(&token).unwrap();
        store.check_pairing(&token).unwrap();
        assert!(store.check_pairing("garbage-token").is_err());
        store.consume_pairing(&token).unwrap();
        assert!(
            store.check_pairing(&token).is_err(),
            "a consumed token must no longer validate"
        );
    }

    #[test]
    fn pairing_tokens_are_single_use_and_machine_requires_approval() {
        let (_temp, store) = store();
        let (token, _) = store.create_pairing().unwrap();
        store.consume_pairing(&token).unwrap();
        assert!(store.consume_pairing(&token).is_err());
        let machine = store.upsert_native("router-one", "public-key").unwrap();
        assert!(!machine.approved);
        store.approve("router-one").unwrap();
        assert!(store.machine("router-one").unwrap().unwrap().approved);
        assert!(
            !store
                .upsert_native("router-one", "replacement-key")
                .unwrap()
                .approved,
            "a replacement key must be fingerprint-approved again"
        );
    }

    #[test]
    fn capabilities_are_scoped_sliding_and_revocable() {
        let (_temp, store) = store();
        store.upsert_native("host-one", "key").unwrap();
        let token = store
            .issue(
                "workspace",
                "operator",
                Some("pid-1".into()),
                vec![Grant {
                    machine: "host-one".into(),
                    elevation: false,
                    interactive: true,
                    vnc: false,
                    blocked_commands: vec!["shutdown".into()],
                }],
            )
            .unwrap();
        let capability = store.capability(&token).unwrap();
        assert_eq!(capability.agent, "operator");
        assert_eq!(capability.grants[0].machine, "host-one");
        assert_eq!(
            store
                .revoke_agent_tokens("workspace", "operator")
                .unwrap()
                .len(),
            1
        );
        assert!(store.capability(&token).is_err());
    }

    #[test]
    fn command_machines_upsert_and_grants_follow_machine_lifecycle() {
        let temp = tempfile::tempdir().unwrap();
        // No master key: command machines must work on a locked daemon.
        let store = Store::open(&temp.path().join("store.sqlite3"), None).unwrap();
        let cfg = CommandConfig {
            argv: vec!["docker".into(), "exec".into(), "-it".into(), "c1".into()],
            cwd: None,
            env: vec![],
            via: None,
        };
        let vnc = VncEndpoint::Unix {
            path: "/run/vnc.sock".into(),
        };
        let machine = store
            .add_command("env-dev-1", "dev shell", &cfg, Some(&vnc), &[])
            .unwrap();
        assert_eq!(machine.kind, MachineKind::Command);
        assert!(machine.approved);
        assert_eq!(machine.command.as_ref().unwrap().argv[0], "docker");
        assert!(machine.vnc.is_some());
        // Re-registration is an upsert that keeps the original id.
        let again = store
            .add_command("env-dev-1", "dev shell 2", &cfg, None, &[])
            .unwrap();
        assert_eq!(again.id, machine.id);
        assert_eq!(again.display_name, "dev shell 2");
        assert!(again.vnc.is_none());

        let token = store
            .issue("workspace", "coder", Some("pid-1".into()), vec![])
            .unwrap();
        let granted = store
            .append_grant(
                "workspace",
                "coder",
                Some("pid-1"),
                Grant {
                    machine: "env-dev-1".into(),
                    elevation: false,
                    interactive: true,
                    vnc: true,
                    blocked_commands: vec![],
                },
            )
            .unwrap();
        assert_eq!(granted, 1);
        let cap = store.capability(&token).unwrap();
        assert_eq!(cap.grants.len(), 1);
        assert!(cap.grants[0].vnc);
        // Other identities are untouched.
        assert_eq!(
            store
                .append_grant("workspace", "coder", Some("pid-2"), cap.grants[0].clone())
                .unwrap(),
            0
        );
        assert_eq!(store.remove_grants_for_machine("env-dev-1").unwrap(), 1);
        assert!(store.capability(&token).unwrap().grants.is_empty());
    }

    #[test]
    fn ssh_secrets_are_not_present_in_machine_metadata() {
        let (_temp, store) = store();
        let cfg = SshConfig {
            host: "router.lan".into(),
            port: 22,
            username: "admin".into(),
            host_key: "ssh-ed25519 AAAA".into(),
            auth_kind: "password".into(),
            elevation_profile: None,
            enable_command: None,
            enable_prompt: None,
            enable_success: None,
        };
        let machine = store
            .add_ssh(
                "router",
                "Router",
                &cfg,
                &[("password".into(), "top-secret".into())],
                &[],
            )
            .unwrap();
        assert!(
            !serde_json::to_string(&machine)
                .unwrap()
                .contains("top-secret")
        );
        assert_eq!(
            store.secret(&machine.id, "password").unwrap().unwrap(),
            b"top-secret"
        );
    }
}
