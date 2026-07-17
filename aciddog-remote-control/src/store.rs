#![cfg_attr(windows, allow(dead_code))]

use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    crypto::{MasterKey, random_token, token_hash},
    model::{Capability, Grant, Machine, MachineKind, SshConfig},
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
        self.db.query_row("SELECT id,name,display_name,kind,approved,public_key,ssh_json,blocked_json,created_at,last_seen_at FROM machines WHERE name=?",[name],row_machine).optional().map_err(Into::into)
    }
    pub fn machine_by_key(&self, key: &str) -> Result<Option<Machine>> {
        self.db.query_row("SELECT id,name,display_name,kind,approved,public_key,ssh_json,blocked_json,created_at,last_seen_at FROM machines WHERE public_key=?",[key],row_machine).optional().map_err(Into::into)
    }
    pub fn machines(&self) -> Result<Vec<Machine>> {
        let mut q=self.db.prepare("SELECT id,name,display_name,kind,approved,public_key,ssh_json,blocked_json,created_at,last_seen_at FROM machines ORDER BY name")?;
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
    Ok(Machine {
        id: row.get(0)?,
        name: row.get(1)?,
        display_name: row.get(2)?,
        kind: if kind == "ssh" {
            MachineKind::Ssh
        } else {
            MachineKind::Native
        },
        approved: row.get(4)?,
        online: false,
        public_key: row.get(5)?,
        ssh: ssh.and_then(|v| serde_json::from_str(&v).ok()),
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
