use std::path::Path;

use anyhow::{Context, Result, bail};
use chrono::Utc;
use rusqlite::{Connection, OptionalExtension, params};

use crate::{
    model::{Capability, EnvGrant, EnvRecord, EnvStatus},
    token::{random_token, token_hash},
};

pub struct Store {
    db: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path)?;
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             CREATE TABLE IF NOT EXISTS environments(
               id TEXT PRIMARY KEY, name TEXT NOT NULL, template TEXT,
               backend TEXT NOT NULL, host TEXT NOT NULL, machine TEXT,
               spec_json TEXT NOT NULL, provider_ref TEXT,
               status TEXT NOT NULL, error TEXT,
               owner_workspace TEXT NOT NULL, owner_agent TEXT NOT NULL, owner_instance TEXT,
               created_at TEXT NOT NULL, expires_at INTEGER, destroyed_at TEXT);
             CREATE TABLE IF NOT EXISTS capabilities(
               token_hash TEXT PRIMARY KEY, json TEXT NOT NULL,
               revoked INTEGER NOT NULL DEFAULT 0);",
        )?;
        Ok(Self { db })
    }

    pub fn insert_env(&self, env: &EnvRecord) -> Result<()> {
        self.db.execute(
            "INSERT INTO environments(id,name,template,backend,host,machine,spec_json,provider_ref,status,error,owner_workspace,owner_agent,owner_instance,created_at,expires_at,destroyed_at)
             VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
            params![
                env.id,
                env.name,
                env.template,
                env.backend,
                env.host,
                env.machine,
                env.spec_json,
                env.provider_ref,
                status_str(env.status),
                env.error,
                env.owner_workspace,
                env.owner_agent,
                env.owner_instance,
                env.created_at,
                env.expires_at,
                env.destroyed_at,
            ],
        )?;
        Ok(())
    }

    pub fn update_env(&self, env: &EnvRecord) -> Result<()> {
        self.db.execute(
            "UPDATE environments SET machine=?,provider_ref=?,status=?,error=?,expires_at=?,destroyed_at=? WHERE id=?",
            params![
                env.machine,
                env.provider_ref,
                status_str(env.status),
                env.error,
                env.expires_at,
                env.destroyed_at,
                env.id,
            ],
        )?;
        Ok(())
    }

    pub fn env(&self, id: &str) -> Result<Option<EnvRecord>> {
        self.db
            .query_row(&format!("{SELECT_ENV} WHERE id=?"), [id], row_env)
            .optional()
            .map_err(Into::into)
    }

    pub fn envs(&self) -> Result<Vec<EnvRecord>> {
        let mut q = self
            .db
            .prepare(&format!("{SELECT_ENV} ORDER BY created_at"))?;
        Ok(q.query_map([], row_env)?.filter_map(Result::ok).collect())
    }

    pub fn live_envs(&self) -> Result<Vec<EnvRecord>> {
        Ok(self
            .envs()?
            .into_iter()
            .filter(|e| e.status.is_live() || e.status == EnvStatus::Destroying)
            .collect())
    }

    pub fn issue(
        &self,
        workspace: &str,
        agent: &str,
        instance: Option<String>,
        grant: EnvGrant,
    ) -> Result<String> {
        let token = random_token();
        let cap = Capability {
            token: token.clone(),
            workspace: workspace.into(),
            agent: agent.into(),
            instance,
            grant,
            expires_at: Utc::now().timestamp() + 86400,
        };
        self.db.execute(
            "INSERT INTO capabilities(token_hash,json) VALUES(?,?)",
            params![token_hash(&token), serde_json::to_string(&cap)?],
        )?;
        Ok(token)
    }

    /// Look up and slide a capability. Fails on unknown/revoked/expired.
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
            bail!("environment capability expired")
        }
        cap.expires_at = now + 86400;
        self.db.execute(
            "UPDATE capabilities SET json=? WHERE token_hash=?",
            params![serde_json::to_string(&cap)?, hash],
        )?;
        Ok(cap)
    }

    /// Revoke all of an agent's tokens; returns the identities they covered
    /// so callers can destroy the matching environments.
    pub fn revoke_agent_tokens(&self, workspace: &str, agent: &str) -> Result<u32> {
        let mut q = self
            .db
            .prepare("SELECT token_hash,json FROM capabilities WHERE revoked=0")?;
        let rows = q
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?
            .filter_map(Result::ok)
            .collect::<Vec<_>>();
        let mut revoked = 0;
        for (hash, json) in rows {
            let cap: Capability = serde_json::from_str(&json)?;
            if cap.workspace == workspace && cap.agent == agent {
                self.db.execute(
                    "UPDATE capabilities SET revoked=1 WHERE token_hash=?",
                    [&hash],
                )?;
                revoked += 1;
            }
        }
        Ok(revoked)
    }

    pub fn revoke_token(&self, token: &str) -> Result<Option<Capability>> {
        let hash = token_hash(token);
        let json: Option<String> = self
            .db
            .query_row(
                "SELECT json FROM capabilities WHERE token_hash=? AND revoked=0",
                [&hash],
                |r| r.get(0),
            )
            .optional()?;
        let Some(json) = json else { return Ok(None) };
        self.db.execute(
            "UPDATE capabilities SET revoked=1 WHERE token_hash=?",
            [&hash],
        )?;
        Ok(Some(serde_json::from_str(&json)?))
    }

    /// Live environments owned by an identity (instance-scoped when set).
    pub fn owned_live(
        &self,
        workspace: &str,
        agent: &str,
        instance: Option<&str>,
    ) -> Result<Vec<EnvRecord>> {
        Ok(self
            .envs()?
            .into_iter()
            .filter(|e| {
                e.status.is_live()
                    && e.owner_workspace == workspace
                    && e.owner_agent == agent
                    && (instance.is_none() || e.owner_instance.as_deref() == instance)
            })
            .collect())
    }
}

const SELECT_ENV: &str = "SELECT id,name,template,backend,host,machine,spec_json,provider_ref,status,error,owner_workspace,owner_agent,owner_instance,created_at,expires_at,destroyed_at FROM environments";

fn status_str(status: EnvStatus) -> &'static str {
    match status {
        EnvStatus::Creating => "creating",
        EnvStatus::Ready => "ready",
        EnvStatus::Error => "error",
        EnvStatus::Destroying => "destroying",
        EnvStatus::Destroyed => "destroyed",
    }
}

fn row_env(row: &rusqlite::Row<'_>) -> rusqlite::Result<EnvRecord> {
    let status: String = row.get(8)?;
    Ok(EnvRecord {
        id: row.get(0)?,
        name: row.get(1)?,
        template: row.get(2)?,
        backend: row.get(3)?,
        host: row.get(4)?,
        machine: row.get(5)?,
        spec_json: row.get(6)?,
        provider_ref: row.get(7)?,
        status: match status.as_str() {
            "creating" => EnvStatus::Creating,
            "ready" => EnvStatus::Ready,
            "destroying" => EnvStatus::Destroying,
            "destroyed" => EnvStatus::Destroyed,
            _ => EnvStatus::Error,
        },
        error: row.get(9)?,
        owner_workspace: row.get(10)?,
        owner_agent: row.get(11)?,
        owner_instance: row.get(12)?,
        created_at: row.get(13)?,
        expires_at: row.get(14)?,
        destroyed_at: row.get(15)?,
    })
}

impl EnvRecord {
    pub fn context(&self) -> Result<crate::model::ResolvedSpec> {
        serde_json::from_str(&self.spec_json).context("corrupt environment spec")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (tempfile::TempDir, Store) {
        let temp = tempfile::tempdir().unwrap();
        let store = Store::open(&temp.path().join("env.sqlite3")).unwrap();
        (temp, store)
    }

    fn record(id: &str, status: EnvStatus) -> EnvRecord {
        EnvRecord {
            id: id.into(),
            name: format!("env-{id}"),
            template: Some("dev".into()),
            backend: "docker".into(),
            host: "local".into(),
            machine: None,
            spec_json: "{}".into(),
            provider_ref: None,
            status,
            error: None,
            owner_workspace: "ws".into(),
            owner_agent: "coder".into(),
            owner_instance: Some("pid-1".into()),
            created_at: Utc::now().to_rfc3339(),
            expires_at: None,
            destroyed_at: None,
        }
    }

    #[test]
    fn environments_round_trip_and_scope_by_owner() {
        let (_t, s) = store();
        s.insert_env(&record("e1", EnvStatus::Creating)).unwrap();
        s.insert_env(&record("e2", EnvStatus::Destroyed)).unwrap();
        let mut e1 = s.env("e1").unwrap().unwrap();
        assert_eq!(e1.status, EnvStatus::Creating);
        e1.status = EnvStatus::Ready;
        e1.machine = Some("env-x".into());
        s.update_env(&e1).unwrap();
        assert_eq!(s.env("e1").unwrap().unwrap().status, EnvStatus::Ready);
        assert_eq!(s.owned_live("ws", "coder", Some("pid-1")).unwrap().len(), 1);
        assert_eq!(s.owned_live("ws", "coder", Some("pid-2")).unwrap().len(), 0);
        assert_eq!(s.owned_live("ws", "other", None).unwrap().len(), 0);
    }

    #[test]
    fn capabilities_issue_slide_and_revoke() {
        let (_t, s) = store();
        let token = s
            .issue(
                "ws",
                "coder",
                Some("pid-1".into()),
                EnvGrant {
                    templates: vec!["dev".into()],
                    ..Default::default()
                },
            )
            .unwrap();
        let cap = s.capability(&token).unwrap();
        assert_eq!(cap.agent, "coder");
        assert_eq!(cap.grant.templates, vec!["dev"]);
        assert_eq!(cap.grant.max_environments, 2);
        assert_eq!(s.revoke_agent_tokens("ws", "coder").unwrap(), 1);
        assert!(s.capability(&token).is_err());
        let token2 = s.issue("ws", "coder", None, EnvGrant::default()).unwrap();
        let revoked = s.revoke_token(&token2).unwrap().unwrap();
        assert_eq!(revoked.workspace, "ws");
        assert!(s.revoke_token(&token2).unwrap().is_none());
    }
}
