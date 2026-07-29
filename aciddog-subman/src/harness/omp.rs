//! omp (`@oh-my-pi/pi-coding-agent`, a pi fork) credential adapter.
//!
//! omp stores credentials in SQLite — `<agent-dir>/agent.db`, table
//! `auth_credentials(provider, credential_type 'api_key'|'oauth', data,
//! identity_key, …)` where `data` is the pi entry JSON without its `type`
//! field. The same db also holds omp's cache/usage tables, and its schema
//! is versioned by omp itself (`auth_schema_version`) — subman only ever
//! touches `auth_credentials` rows and never creates the schema. omp
//! queries the db per use, so row updates reach live sessions immediately.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension};
use serde_json::{Value, json};

use super::Token;
use crate::provider::ProviderId;

fn db_path(root: &Path) -> PathBuf {
    root.join(".omp/agent/agent.db")
}

fn open(path: &Path) -> Result<Connection> {
    let conn =
        Connection::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    conn.busy_timeout(Duration::from_millis(3000))?;
    Ok(conn)
}

pub fn read(id: ProviderId, root: &Path) -> Result<Option<Token>> {
    let Some(key) = super::pi_provider_key(id) else {
        return Ok(None);
    };
    let path = db_path(root);
    if !path.exists() {
        return Ok(None);
    }
    let conn = open(&path)?;
    let want_api_key = super::expects_api_key(id);
    let mut stmt = conn.prepare(
        "SELECT data FROM auth_credentials WHERE provider = ?1 AND credential_type = ?2",
    )?;
    let rows: Vec<String> = stmt
        .query_map(
            rusqlite::params![key, if want_api_key { "api_key" } else { "oauth" }],
            |row| row.get(0),
        )?
        .collect::<rusqlite::Result<_>>()?;
    // omp allows multiple credentials per provider; ours (managed
    // workspaces) have exactly one. Elsewhere, take the freshest.
    Ok(rows
        .iter()
        .filter_map(|data| row_token(want_api_key, data))
        .max_by_key(|t| t.expires_ms.unwrap_or(0)))
}

fn row_token(api_key: bool, data: &str) -> Option<Token> {
    let v: Value = serde_json::from_str(data).ok()?;
    if api_key {
        return Some(Token {
            access: v["key"].as_str()?.to_string(),
            api_key: true,
            ..Token::default()
        });
    }
    let (access, refresh) = (v["access"].as_str()?, v["refresh"].as_str()?);
    Some(Token {
        access: access.to_string(),
        refresh: refresh.to_string(),
        expires_ms: v["expires"].as_i64(),
        account_id: v["accountId"].as_str().map(str::to_string),
        api_key: false,
    })
}

/// Update the provider's oauth row in place (newest first when several
/// exist), or insert one. The row's extra JSON keys (email, enterpriseUrl,
/// …) are preserved. The db must already exist — omp owns the schema.
pub fn write(id: ProviderId, root: &Path, tok: &Token) -> Result<bool> {
    let key =
        super::pi_provider_key(id).with_context(|| format!("{id} has no omp credential entry"))?;
    let path = db_path(root);
    if !path.exists() {
        anyhow::bail!(
            "{} does not exist — run omp once so it creates its database",
            path.display()
        );
    }
    let mut conn = open(&path)?;
    let txn = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    // omp's schema stamps these in epoch seconds.
    let now = chrono::Utc::now().timestamp();
    let kind = if tok.api_key { "api_key" } else { "oauth" };

    let existing: Option<(i64, String)> = txn
        .query_row(
            "SELECT id, data FROM auth_credentials \
             WHERE provider = ?1 AND credential_type = ?2 \
             ORDER BY updated_at DESC LIMIT 1",
            rusqlite::params![key, kind],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;

    let changed = match existing {
        Some((row_id, data)) => {
            let mut v: Value = serde_json::from_str(&data).unwrap_or_else(|_| json!({}));
            let unchanged = if tok.api_key {
                v["key"].as_str() == Some(&tok.access)
            } else {
                v["access"].as_str() == Some(&tok.access)
                    && v["refresh"].as_str() == Some(&tok.refresh)
                    && v["expires"].as_i64() == tok.expires_ms
            };
            if unchanged {
                false
            } else {
                if tok.api_key {
                    v["key"] = json!(tok.access);
                } else {
                    v["access"] = json!(tok.access);
                    v["refresh"] = json!(tok.refresh);
                    v["expires"] = json!(tok.expires_ms.unwrap_or(0));
                    if let Some(account) = &tok.account_id {
                        v["accountId"] = json!(account);
                    }
                }
                txn.execute(
                    "UPDATE auth_credentials SET data = ?1, updated_at = ?2 WHERE id = ?3",
                    rusqlite::params![serde_json::to_string(&v)?, now, row_id],
                )?;
                true
            }
        }
        None => {
            let v = if tok.api_key {
                json!({ "key": tok.access })
            } else {
                let mut v = json!({
                    "access": tok.access,
                    "refresh": tok.refresh,
                    "expires": tok.expires_ms.unwrap_or(0),
                });
                if let Some(account) = &tok.account_id {
                    v["accountId"] = json!(account);
                }
                v
            };
            let identity = tok.account_id.as_ref().map(|a| format!("account:{a}"));
            txn.execute(
                "INSERT INTO auth_credentials \
                 (provider, credential_type, data, identity_key, created_at, updated_at) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5)",
                rusqlite::params![key, kind, serde_json::to_string(&v)?, identity, now],
            )?;
            true
        }
    };
    txn.commit()?;
    Ok(changed)
}

/// Best-effort creation of omp's global database by running a cheap omp
/// subcommand — the schema is omp's (versioned in `auth_schema_version`),
/// so omp must create it, never subman. `omp auth` opens the credential
/// store (creating the db) and exits. Missing binary, failure, or a hang
/// (killed after a grace period) just means the db stays absent and the
/// caller reports it.
pub fn init_global_db(home: &Path) {
    let bin = std::env::var("ACIDDOG_SUBMAN_OMP_BIN").unwrap_or_else(|_| "omp".into());
    let Ok(mut child) = std::process::Command::new(bin)
        .arg("auth")
        .env("HOME", home)
        .env_remove("PI_CODING_AGENT_DIR")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
    else {
        return;
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

/// Copy an agent.db safely while omp may be writing it (sqlite backup API,
/// not fs::copy — a raw copy of a WAL db mid-write can be corrupt).
pub fn copy_db(src: &Path, dst: &Path) -> Result<()> {
    if let Some(parent) = dst.parent() {
        crate::dirs::ensure_private_dir(parent)?;
    }
    let src_conn = Connection::open_with_flags(
        src,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("failed to open {}", src.display()))?;
    let mut dst_conn =
        Connection::open(dst).with_context(|| format!("failed to create {}", dst.display()))?;
    let backup = rusqlite::backup::Backup::new(&src_conn, &mut dst_conn)?;
    backup.run_to_completion(64, Duration::from_millis(50), None)?;
    drop(backup);
    drop(dst_conn);
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(dst, std::fs::Permissions::from_mode(0o600));
    Ok(())
}

/// Drop every credential row for the provider — a materialized workspace db
/// must carry only the account it was built for.
pub fn delete_provider_rows(root: &Path, id: ProviderId) -> Result<()> {
    let Some(key) = super::pi_provider_key(id) else {
        return Ok(());
    };
    let conn = open(&db_path(root))?;
    conn.execute("DELETE FROM auth_credentials WHERE provider = ?1", [key])?;
    Ok(())
}

#[cfg(test)]
pub(crate) fn create_test_db(root: &Path) {
    let path = db_path(root);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    let conn = Connection::open(&path).unwrap();
    // Mirrors omp's auth tables (pi-ai auth-storage.ts schema, v5 lineage).
    conn.execute_batch(
        "CREATE TABLE auth_credentials (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            provider TEXT NOT NULL,
            credential_type TEXT NOT NULL,
            data TEXT NOT NULL,
            disabled_cause TEXT DEFAULT NULL,
            identity_key TEXT DEFAULT NULL,
            created_at INTEGER,
            updated_at INTEGER
        );
        CREATE TABLE auth_schema_version (version INTEGER NOT NULL);
        INSERT INTO auth_schema_version VALUES (5);",
    )
    .unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_vs_insert_and_noop_detection() {
        let tmp = tempfile::TempDir::new().unwrap();
        create_test_db(tmp.path());

        assert!(read(ProviderId::Claude, tmp.path()).unwrap().is_none());
        let tok = Token {
            access: "a1".into(),
            refresh: "r1".into(),
            expires_ms: Some(1000),
            account_id: Some("acc".into()),
            api_key: false,
        };
        assert!(
            write(ProviderId::Claude, tmp.path(), &tok).unwrap(),
            "insert"
        );
        assert!(
            !write(ProviderId::Claude, tmp.path(), &tok).unwrap(),
            "no-op"
        );

        let newer = Token {
            expires_ms: Some(2000),
            ..tok.clone()
        };
        assert!(
            write(ProviderId::Claude, tmp.path(), &newer).unwrap(),
            "update"
        );
        let got = read(ProviderId::Claude, tmp.path()).unwrap().unwrap();
        assert_eq!(got.expires_ms, Some(2000));

        // Only one row after update-in-place.
        let conn = open(&db_path(tmp.path())).unwrap();
        let n: i64 = conn
            .query_row("SELECT COUNT(*) FROM auth_credentials", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 1);
    }

    #[test]
    fn write_preserves_extra_row_keys() {
        let tmp = tempfile::TempDir::new().unwrap();
        create_test_db(tmp.path());
        let conn = open(&db_path(tmp.path())).unwrap();
        conn.execute(
            "INSERT INTO auth_credentials (provider, credential_type, data, identity_key, created_at, updated_at) \
             VALUES ('anthropic', 'oauth', '{\"access\":\"a1\",\"refresh\":\"r1\",\"expires\":1,\"email\":\"me@x\"}', 'email:me@x', 1, 1)",
            [],
        )
        .unwrap();
        drop(conn);

        let tok = Token {
            access: "a2".into(),
            refresh: "r2".into(),
            expires_ms: Some(2),
            account_id: None,
            api_key: false,
        };
        assert!(write(ProviderId::Claude, tmp.path(), &tok).unwrap());
        let conn = open(&db_path(tmp.path())).unwrap();
        let (data, identity): (String, String) = conn
            .query_row(
                "SELECT data, identity_key FROM auth_credentials WHERE provider='anthropic'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        let v: Value = serde_json::from_str(&data).unwrap();
        assert_eq!(v["email"], "me@x");
        assert_eq!(v["access"], "a2");
        assert_eq!(identity, "email:me@x");
    }

    #[test]
    fn missing_db_reads_none_and_write_bails() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(read(ProviderId::Claude, tmp.path()).unwrap().is_none());
        let tok = Token {
            access: "a".into(),
            refresh: "r".into(),
            expires_ms: None,
            account_id: None,
            api_key: false,
        };
        let err = write(ProviderId::Claude, tmp.path(), &tok).unwrap_err();
        assert!(err.to_string().contains("run omp once"), "{err}");
    }

    #[test]
    fn copy_db_and_scoped_delete() {
        let tmp = tempfile::TempDir::new().unwrap();
        create_test_db(tmp.path());
        let tok = Token {
            access: "a".into(),
            refresh: "r".into(),
            expires_ms: Some(1),
            account_id: None,
            api_key: false,
        };
        write(ProviderId::Claude, tmp.path(), &tok).unwrap();
        write(ProviderId::Openai, tmp.path(), &tok).unwrap();

        let ws = tempfile::TempDir::new().unwrap();
        copy_db(&db_path(tmp.path()), &db_path(ws.path())).unwrap();
        delete_provider_rows(ws.path(), ProviderId::Claude).unwrap();
        assert!(read(ProviderId::Claude, ws.path()).unwrap().is_none());
        assert!(read(ProviderId::Openai, ws.path()).unwrap().is_some());
        // The source is untouched.
        assert!(read(ProviderId::Claude, tmp.path()).unwrap().is_some());
    }
}
