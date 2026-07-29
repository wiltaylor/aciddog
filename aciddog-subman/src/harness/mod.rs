//! Per-(provider, harness) credential adapters.
//!
//! A provider's account snapshot stores the HOME harness's native credential
//! files (`provider::cred_paths`). The other harnesses a subscription can be
//! enabled for (pi, omp) keep their own multi-provider stores; these
//! adapters translate the provider's OAuth token between all of them.
//!
//! Every reader/writer takes a home-shaped `root`, so one code path serves
//! runtime workspace subtrees (`<ws>/<harness>/`), the account `files/`
//! snapshot, and the real $HOME.

pub mod omp;
pub mod pi;

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::provider::ProviderId;
use crate::store;

/// A provider credential in provider-canonical form: an OAuth token pair,
/// or a plain API key (zai) carried in `access` with `api_key` set.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Token {
    pub access: String,
    pub refresh: String,
    /// Epoch ms. None when the source carries no explicit expiry (copilot's
    /// gho token does not expire; codex derives it from the JWT).
    pub expires_ms: Option<i64>,
    pub account_id: Option<String>,
    /// `access` is a plain API key, stored as pi/omp `api_key` entries.
    pub api_key: bool,
}

/// One harness subtree inside a shared credential workspace: a mini-$HOME
/// holding just that harness's config dir.
pub struct Subtree {
    /// The config dir inside the mini-home that `env_var` must point at.
    pub env_dir_rel: &'static str,
    pub env_var: &'static str,
}

/// The isolation spec for running `harness` on one of `id`'s subscriptions.
/// None = the harness cannot be isolated (copilot has no config-dir env
/// var) or does not support the provider at all.
pub fn subtree(id: ProviderId, harness: &str) -> Option<Subtree> {
    if !id.harnesses().contains(&harness) {
        return None;
    }
    match harness {
        "claude" => Some(Subtree {
            env_dir_rel: ".claude",
            env_var: "CLAUDE_CONFIG_DIR",
        }),
        "codex" => Some(Subtree {
            env_dir_rel: ".codex",
            env_var: "CODEX_HOME",
        }),
        // pi and omp share the env var name (omp kept its fork's PI_
        // prefix); each session only receives its own harness's env, so
        // the two never collide inside one process.
        "pi" => Some(Subtree {
            env_dir_rel: ".pi/agent",
            env_var: "PI_CODING_AGENT_DIR",
        }),
        "omp" => Some(Subtree {
            env_dir_rel: ".omp/agent",
            env_var: "PI_CODING_AGENT_DIR",
        }),
        _ => None,
    }
}

/// Whether the provider's canonical credential is a plain API key. The
/// adapters only read/write entries of the matching kind: a user's own
/// anthropic API key in pi, say, is NOT the claude subscription's OAuth
/// token and must never be synced as one.
pub(crate) fn expects_api_key(id: ProviderId) -> bool {
    matches!(id, ProviderId::Zai)
}

/// The provider id pi/omp key their credential entries by. None = the
/// provider's subscriptions never ride in pi/omp (copilot stays 1:1 with
/// its own CLI).
pub fn pi_provider_key(id: ProviderId) -> Option<&'static str> {
    match id {
        ProviderId::Claude => Some("anthropic"),
        ProviderId::Openai => Some("openai-codex"),
        ProviderId::Copilot => None,
        ProviderId::Zai => Some("zai"),
    }
}

/// Read the provider's credential from an account snapshot (`files/` dir):
/// the home harness's native files, or — for zai, which has no home harness
/// — the raw `apikey` file the login flow stores.
pub fn read_snapshot(id: ProviderId, files: &Path) -> Result<Option<Token>> {
    match id.home_harness() {
        Some(home) => read_token(id, home, files),
        None => {
            let path = files.join("apikey");
            let key = match std::fs::read_to_string(&path) {
                Ok(k) => k.trim().to_string(),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => {
                    return Err(e).with_context(|| format!("failed to read {}", path.display()));
                }
            };
            if key.is_empty() {
                return Ok(None);
            }
            Ok(Some(Token {
                access: key,
                api_key: true,
                ..Token::default()
            }))
        }
    }
}

/// Write the provider's credential back into an account snapshot. Returns
/// false when unchanged.
pub fn write_snapshot(id: ProviderId, files: &Path, tok: &Token) -> Result<bool> {
    match id.home_harness() {
        Some(home) => write_token(id, home, files, tok),
        None => {
            let path = files.join("apikey");
            if std::fs::read_to_string(&path)
                .map(|k| k.trim() == tok.access)
                .unwrap_or(false)
            {
                return Ok(false);
            }
            store::write_private(&path, tok.access.as_bytes())?;
            Ok(true)
        }
    }
}

/// Read `id`'s OAuth token from `harness`'s store under `root`. Ok(None) =
/// the store or entry does not exist (not an error: sync skips it).
pub fn read_token(id: ProviderId, harness: &str, root: &Path) -> Result<Option<Token>> {
    match harness {
        "pi" => pi::read(id, root),
        "omp" => omp::read(id, root),
        h if Some(h) == id.home_harness() => read_home(id, root),
        _ => anyhow::bail!("no credential adapter for {id}/{harness}"),
    }
}

/// Write `id`'s OAuth token into `harness`'s store under `root`, merging
/// into the existing file/row (foreign providers' entries and unknown keys
/// are preserved). Atomic. Returns false when the stored token already
/// matches — the no-op detection that breaks watcher loops.
pub fn write_token(id: ProviderId, harness: &str, root: &Path, tok: &Token) -> Result<bool> {
    match harness {
        "pi" => pi::write(id, root, tok),
        "omp" => omp::write(id, root, tok),
        h if Some(h) == id.home_harness() => write_home(id, root, tok),
        _ => anyhow::bail!("no credential adapter for {id}/{harness}"),
    }
}

fn read_home(id: ProviderId, root: &Path) -> Result<Option<Token>> {
    match id {
        ProviderId::Claude => {
            let Some(v) = read_json(&root.join(".claude/.credentials.json"))? else {
                return Ok(None);
            };
            let o = &v["claudeAiOauth"];
            let (Some(access), Some(refresh)) =
                (o["accessToken"].as_str(), o["refreshToken"].as_str())
            else {
                return Ok(None);
            };
            Ok(Some(Token {
                access: access.to_string(),
                refresh: refresh.to_string(),
                expires_ms: o["expiresAt"].as_i64(),
                account_id: None,
                api_key: false,
            }))
        }
        ProviderId::Openai => {
            let Some(v) = read_json(&root.join(".codex/auth.json"))? else {
                return Ok(None);
            };
            let t = &v["tokens"];
            let (Some(access), Some(refresh)) =
                (t["access_token"].as_str(), t["refresh_token"].as_str())
            else {
                return Ok(None);
            };
            Ok(Some(Token {
                access: access.to_string(),
                refresh: refresh.to_string(),
                expires_ms: jwt_expires_ms(access)
                    .or_else(|| iso_to_ms(v["last_refresh"].as_str())),
                account_id: t["account_id"].as_str().map(str::to_string),
                api_key: false,
            }))
        }
        // The gho_ GitHub OAuth token, from the snapshot/home config.json
        // only (never ambient env vars or `gh auth token` — those belong to
        // the machine, not the account). The file is JSON prefixed with //
        // comment lines, so it needs copilot's comment-stripping parser.
        ProviderId::Copilot => {
            let Some(v) = crate::providers::copilot::parse_config(root) else {
                return Ok(None);
            };
            let Some(token) = v
                .get("copilotTokens")
                .and_then(Value::as_object)
                .and_then(|m| m.values().next())
                .and_then(Value::as_str)
            else {
                return Ok(None);
            };
            Ok(Some(Token {
                access: token.to_string(),
                refresh: token.to_string(),
                expires_ms: None,
                account_id: None,
                api_key: false,
            }))
        }
        ProviderId::Zai => Ok(None),
    }
}

fn write_home(id: ProviderId, root: &Path, tok: &Token) -> Result<bool> {
    match id {
        ProviderId::Claude => {
            let path = root.join(".claude/.credentials.json");
            let mut v = read_json(&path)?.unwrap_or_else(|| json!({}));
            if !v["claudeAiOauth"].is_object() {
                v["claudeAiOauth"] = json!({});
            }
            let o = v["claudeAiOauth"].as_object_mut().unwrap();
            let unchanged = o.get("accessToken").and_then(Value::as_str) == Some(&tok.access)
                && o.get("refreshToken").and_then(Value::as_str) == Some(&tok.refresh)
                && o.get("expiresAt").and_then(Value::as_i64) == tok.expires_ms;
            if unchanged {
                return Ok(false);
            }
            o.insert("accessToken".into(), json!(tok.access));
            o.insert("refreshToken".into(), json!(tok.refresh));
            if let Some(ms) = tok.expires_ms {
                o.insert("expiresAt".into(), json!(ms));
            }
            store::write_private(&path, &serde_json::to_vec(&v)?)?;
            Ok(true)
        }
        ProviderId::Openai => {
            let path = root.join(".codex/auth.json");
            let mut v = read_json(&path)?.unwrap_or_else(|| json!({"OPENAI_API_KEY": null}));
            if !v["tokens"].is_object() {
                v["tokens"] = json!({});
            }
            let t = v["tokens"].as_object_mut().unwrap();
            let unchanged = t.get("access_token").and_then(Value::as_str) == Some(&tok.access)
                && t.get("refresh_token").and_then(Value::as_str) == Some(&tok.refresh);
            if unchanged {
                return Ok(false);
            }
            t.insert("access_token".into(), json!(tok.access));
            t.insert("refresh_token".into(), json!(tok.refresh));
            if let Some(id) = &tok.account_id {
                t.insert("account_id".into(), json!(id));
            }
            v["last_refresh"] = json!(store::now_iso());
            store::write_private(&path, &serde_json::to_vec(&v)?)?;
            Ok(true)
        }
        // Copilot's own files carry more than the token (login state,
        // keyring interplay) — they are swapped whole by swap.rs, never
        // synthesized field-by-field. Its gho_ token doesn't rotate, so a
        // sync writing "back" here has nothing to record: quiet no-op.
        ProviderId::Copilot => Ok(false),
        ProviderId::Zai => {
            anyhow::bail!("zai stores no home credentials; write the snapshot apikey instead")
        }
    }
}

fn read_json(path: &Path) -> Result<Option<Value>> {
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e).with_context(|| format!("failed to read {}", path.display())),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .with_context(|| format!("failed to parse {}", path.display()))
}

/// The `exp` claim of an unverified JWT, in epoch ms.
fn jwt_expires_ms(jwt: &str) -> Option<i64> {
    jwt_claims(jwt)?.get("exp")?.as_i64().map(|s| s * 1000)
}

fn iso_to_ms(s: Option<&str>) -> Option<i64> {
    chrono::DateTime::parse_from_rfc3339(s?)
        .ok()
        .map(|t| t.timestamp_millis())
}

/// Minimal unverified-JWT payload decode (claims only — expiry ordering and
/// the email label; never trust decisions).
pub(crate) fn jwt_claims(jwt: &str) -> Option<Value> {
    let payload = jwt.split('.').nth(1)?;
    let bytes = b64url(payload)?;
    match serde_json::from_slice(&bytes) {
        Ok(v) => Some(v),
        Err(e) => {
            eprintln!(
                "aciddog-subman: warning: unparseable JWT claims (token format changed?): {e}"
            );
            None
        }
    }
}

fn b64url(s: &str) -> Option<Vec<u8>> {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    let mut out = Vec::with_capacity(s.len() * 3 / 4 + 3);
    let mut buf: u32 = 0;
    let mut bits = 0;
    for &c in s.as_bytes() {
        if c == b'=' {
            break;
        }
        let v = TABLE.iter().position(|&t| t == c)? as u32;
        buf = (buf << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dirs() -> tempfile::TempDir {
        tempfile::TempDir::new().unwrap()
    }

    #[test]
    fn subtree_answers_only_supported_pairs() {
        assert!(subtree(ProviderId::Claude, "claude").is_some());
        assert!(subtree(ProviderId::Claude, "pi").is_some());
        assert!(subtree(ProviderId::Claude, "codex").is_none());
        assert!(subtree(ProviderId::Copilot, "copilot").is_none()); // no env var
        assert!(subtree(ProviderId::Copilot, "omp").is_none()); // copilot stays 1:1
        assert!(subtree(ProviderId::Zai, "pi").is_some()); // API key rides along
        assert!(subtree(ProviderId::Zai, "claude").is_none());
    }

    #[test]
    fn claude_home_roundtrip_preserves_extra_fields() {
        let tmp = tmp_dirs();
        let path = tmp.path().join(".claude/.credentials.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"claudeAiOauth":{"accessToken":"a1","refreshToken":"r1","expiresAt":1000,"scopes":["user:inference"],"subscriptionType":"max"}}"#,
        )
        .unwrap();

        let tok = read_home(ProviderId::Claude, tmp.path()).unwrap().unwrap();
        assert_eq!(tok.access, "a1");
        assert_eq!(tok.expires_ms, Some(1000));

        // Same token: no-op.
        assert!(!write_home(ProviderId::Claude, tmp.path(), &tok).unwrap());

        let newer = Token {
            access: "a2".into(),
            refresh: "r2".into(),
            expires_ms: Some(2000),
            account_id: None,
            api_key: false,
        };
        assert!(write_home(ProviderId::Claude, tmp.path(), &newer).unwrap());
        let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(v["claudeAiOauth"]["accessToken"], "a2");
        assert_eq!(v["claudeAiOauth"]["subscriptionType"], "max");
        assert_eq!(v["claudeAiOauth"]["scopes"][0], "user:inference");
    }

    #[test]
    fn copilot_reads_the_comment_prefixed_config() {
        let tmp = tmp_dirs();
        let path = tmp.path().join(".copilot/config.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // Copilot's config.json is JSON behind // comment lines.
        std::fs::write(
            &path,
            "// User settings belong in settings.json.\n// This file is managed automatically.\n{\"firstLaunchAt\": \"2026-07-13\", \"copilotTokens\": {\"https://github.com:user\": \"gho_abc\"}}",
        )
        .unwrap();
        let tok = read_home(ProviderId::Copilot, tmp.path()).unwrap().unwrap();
        assert_eq!(tok.access, "gho_abc");
        assert_eq!(tok.refresh, "gho_abc");
        assert!(!tok.api_key);
        // Writing "back" is a quiet no-op: the file is swapped whole and
        // the gho token doesn't rotate.
        assert!(!write_home(ProviderId::Copilot, tmp.path(), &tok).unwrap());
    }

    #[test]
    fn codex_expiry_comes_from_the_jwt() {
        let tmp = tmp_dirs();
        let path = tmp.path().join(".codex/auth.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        // {"exp": 1893456000} base64url-encoded.
        let claims = r#"{"exp":1893456000,"chatgpt_account_id":"acc-1"}"#;
        let payload = b64url_encode(claims.as_bytes());
        std::fs::write(
            &path,
            format!(
                r#"{{"OPENAI_API_KEY":null,"tokens":{{"id_token":"x.y.z","access_token":"h.{payload}.s","refresh_token":"r1","account_id":"acc-1"}},"last_refresh":"2026-07-01T00:00:00Z"}}"#
            ),
        )
        .unwrap();
        let tok = read_home(ProviderId::Openai, tmp.path()).unwrap().unwrap();
        assert_eq!(tok.expires_ms, Some(1_893_456_000_000));
        assert_eq!(tok.account_id.as_deref(), Some("acc-1"));

        // Writing preserves id_token and stamps last_refresh.
        let newer = Token {
            access: "new-access".into(),
            refresh: "new-refresh".into(),
            expires_ms: None,
            account_id: Some("acc-1".into()),
            api_key: false,
        };
        assert!(write_home(ProviderId::Openai, tmp.path(), &newer).unwrap());
        let v: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(v["tokens"]["id_token"], "x.y.z");
        assert_eq!(v["tokens"]["access_token"], "new-access");
        assert_ne!(v["last_refresh"], "2026-07-01T00:00:00Z");
    }

    fn b64url_encode(data: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut out = String::new();
        for chunk in data.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = ((b[0] as u32) << 16) | ((b[1] as u32) << 8) | b[2] as u32;
            out.push(TABLE[(n >> 18) as usize & 63] as char);
            out.push(TABLE[(n >> 12) as usize & 63] as char);
            if chunk.len() > 1 {
                out.push(TABLE[(n >> 6) as usize & 63] as char);
            }
            if chunk.len() > 2 {
                out.push(TABLE[n as usize & 63] as char);
            }
        }
        out
    }
}
