//! pi (`@earendil-works/pi-coding-agent`) credential adapter.
//!
//! pi keeps every provider's credential in one JSON file,
//! `<agent-dir>/auth.json` (0600), keyed by provider id. An OAuth entry is
//! `{type:"oauth", refresh, access, expires /*epoch ms*/, accountId?}`; pi
//! re-reads the file whenever a token is due for refresh, so rewrites on
//! disk are picked up by live sessions without a restart.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::Token;
use crate::provider::ProviderId;
use crate::store;

fn auth_path(root: &Path) -> PathBuf {
    root.join(".pi/agent/auth.json")
}

pub fn read(id: ProviderId, root: &Path) -> Result<Option<Token>> {
    let Some(key) = super::pi_provider_key(id) else {
        return Ok(None);
    };
    let Some(v) = super::read_json(&auth_path(root))? else {
        return Ok(None);
    };
    Ok(entry_token(&v[key], super::expects_api_key(id)))
}

pub(super) fn entry_token(entry: &Value, want_api_key: bool) -> Option<Token> {
    if want_api_key {
        if entry["type"].as_str() != Some("api_key") {
            return None;
        }
        return Some(Token {
            access: entry["key"].as_str()?.to_string(),
            api_key: true,
            ..Token::default()
        });
    }
    if entry["type"].as_str().is_some_and(|t| t != "oauth") {
        return None;
    }
    let (access, refresh) = (entry["access"].as_str()?, entry["refresh"].as_str()?);
    Some(Token {
        access: access.to_string(),
        refresh: refresh.to_string(),
        expires_ms: entry["expires"].as_i64(),
        account_id: entry["accountId"].as_str().map(str::to_string),
        api_key: false,
    })
}

/// Merge `tok` into the file's entry for the provider, preserving every
/// other provider's entry and any extra keys pi wrote on ours.
pub fn write(id: ProviderId, root: &Path, tok: &Token) -> Result<bool> {
    let key =
        super::pi_provider_key(id).with_context(|| format!("{id} has no pi credential entry"))?;
    let path = auth_path(root);
    wait_for_lockfile(&path);
    let mut v = super::read_json(&path)?.unwrap_or_else(|| json!({}));
    if !v[key].is_object() {
        v[key] = json!({});
    }
    let entry = v[key].as_object_mut().unwrap();
    if tok.api_key {
        if entry.get("type").and_then(Value::as_str) == Some("api_key")
            && entry.get("key").and_then(Value::as_str) == Some(&tok.access)
        {
            return Ok(false);
        }
        entry.insert("type".into(), json!("api_key"));
        entry.insert("key".into(), json!(tok.access));
        entry.remove("access");
        entry.remove("refresh");
        entry.remove("expires");
    } else {
        let unchanged = entry.get("access").and_then(Value::as_str) == Some(&tok.access)
            && entry.get("refresh").and_then(Value::as_str) == Some(&tok.refresh)
            && entry.get("expires").and_then(Value::as_i64) == tok.expires_ms;
        if unchanged {
            return Ok(false);
        }
        entry.insert("type".into(), json!("oauth"));
        entry.insert("access".into(), json!(tok.access));
        entry.insert("refresh".into(), json!(tok.refresh));
        entry.insert("expires".into(), json!(tok.expires_ms.unwrap_or(0)));
        if let Some(account) = &tok.account_id {
            entry.insert("accountId".into(), json!(account));
        }
    }
    store::write_private(&path, &serde_json::to_vec_pretty(&v)?)?;
    Ok(true)
}

/// pi guards its own writes with proper-lockfile (an `auth.json.lock` dir).
/// Wait briefly for a concurrent pi write to finish; then proceed anyway —
/// our tmp+rename is atomic, and if pi's write lands after ours the next
/// sync pass reconverges.
fn wait_for_lockfile(path: &Path) {
    let lock = {
        let mut name = path.file_name().unwrap_or_default().to_os_string();
        name.push(".lock");
        path.with_file_name(name)
    };
    let deadline = Instant::now() + Duration::from_secs(2);
    while lock.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_preserves_foreign_entries_and_extra_keys() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = auth_path(tmp.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"zai":{"type":"api_key","key":"zk"},"anthropic":{"type":"oauth","access":"a1","refresh":"r1","expires":1000,"custom":"keep"}}"#,
        )
        .unwrap();

        let tok = read(ProviderId::Claude, tmp.path()).unwrap().unwrap();
        assert_eq!(tok.access, "a1");
        assert!(
            !write(ProviderId::Claude, tmp.path(), &tok).unwrap(),
            "no-op"
        );

        let newer = Token {
            access: "a2".into(),
            refresh: "r2".into(),
            expires_ms: Some(2000),
            account_id: Some("acc".into()),
            api_key: false,
        };
        assert!(write(ProviderId::Claude, tmp.path(), &newer).unwrap());
        let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(v["anthropic"]["access"], "a2");
        assert_eq!(v["anthropic"]["custom"], "keep");
        assert_eq!(v["anthropic"]["accountId"], "acc");
        assert_eq!(v["zai"]["key"], "zk");
    }

    #[test]
    fn missing_file_reads_none_and_write_creates_it() {
        let tmp = tempfile::TempDir::new().unwrap();
        assert!(read(ProviderId::Claude, tmp.path()).unwrap().is_none());
        let tok = Token {
            access: "a".into(),
            refresh: "r".into(),
            expires_ms: Some(1),
            account_id: None,
            api_key: false,
        };
        assert!(write(ProviderId::Claude, tmp.path(), &tok).unwrap());
        let got = read(ProviderId::Claude, tmp.path()).unwrap().unwrap();
        assert_eq!(got.refresh, "r");
    }

    #[test]
    fn api_key_entries_are_not_tokens() {
        let tmp = tempfile::TempDir::new().unwrap();
        let path = auth_path(tmp.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, r#"{"anthropic":{"type":"api_key","key":"sk"}}"#).unwrap();
        assert!(read(ProviderId::Claude, tmp.path()).unwrap().is_none());
    }
}
