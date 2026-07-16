//! OpenAI (ChatGPT subscription behind the codex harness) — OAuth tokens in
//! `.codex/auth.json`. Usage comes from the ChatGPT backend endpoint the
//! codex TUI itself polls (undocumented).

use std::path::Path;

use anyhow::{Context, Result};
use base64_decode::jwt_claims;
use serde_json::Value;

use crate::usage::{ProviderUsage, UsageWindow};

const USAGE_URL: &str = "https://chatgpt.com/backend-api/wham/usage";

pub fn describe(home: &Path) -> (Option<String>, Option<String>) {
    let Ok(auth) = read_auth(home) else {
        return (None, None);
    };
    let label = auth["tokens"]["id_token"]
        .as_str()
        .and_then(jwt_claims)
        .and_then(|c| c["email"].as_str().map(str::to_string));
    (label, None)
}

pub fn fetch_usage(
    client: &reqwest::blocking::Client,
    root: &Path,
    url_override: Option<&str>,
) -> Result<ProviderUsage> {
    let auth = read_auth(root)?;
    let tokens = &auth["tokens"];
    let access = tokens["access_token"].as_str().context(
        "no tokens.access_token in .codex/auth.json (API-key mode has no subscription usage)",
    )?;
    let account_id = tokens["account_id"]
        .as_str()
        .context("no tokens.account_id in .codex/auth.json")?;

    let url = super::usage_url(USAGE_URL, "ACIDDOG_SUBMAN_OPENAI_USAGE_URL", url_override);
    let body = super::get_json(
        client
            .get(url)
            .bearer_auth(access)
            .header("ChatGPT-Account-ID", account_id)
            .header("User-Agent", "aciddog-subman"),
    )?;
    parse_usage(&body)
}

pub fn parse_usage(v: &Value) -> Result<ProviderUsage> {
    let mut windows = Vec::new();
    for (key, fallback) in [("primary_window", "5h"), ("secondary_window", "week")] {
        let w = &v["rate_limit"][key];
        let Some(used) = w["used_percent"].as_f64() else {
            continue;
        };
        windows.push(UsageWindow {
            label: window_label(w["limit_window_seconds"].as_i64(), fallback),
            used_pct: used,
            resets_at: reset_str(&w["reset_at"]),
        });
    }
    if windows.is_empty() {
        anyhow::bail!("no rate_limit windows in response (endpoint shape changed?)");
    }
    Ok(ProviderUsage {
        plan: v["plan_type"].as_str().map(str::to_string),
        windows,
    })
}

fn window_label(secs: Option<i64>, fallback: &str) -> String {
    match secs {
        Some(s) if s >= 6 * 86_400 => "week".to_string(),
        Some(s) if s >= 3_600 => format!("{}h", s / 3_600),
        _ => fallback.to_string(),
    }
}

/// `reset_at` has been seen both as epoch seconds and as an ISO string.
fn reset_str(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        return Some(s.to_string());
    }
    let epoch = v.as_i64()?;
    chrono::DateTime::from_timestamp(epoch, 0)
        .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

fn read_auth(root: &Path) -> Result<Value> {
    let path = root.join(".codex/auth.json");
    let bytes =
        std::fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("failed to parse {}", path.display()))
}

/// Minimal unverified-JWT payload decode (claims only, for the email label).
mod base64_decode {
    use serde_json::Value;

    pub fn jwt_claims(jwt: &str) -> Option<Value> {
        let payload = jwt.split('.').nth(1)?;
        let bytes = b64url(payload)?;
        match serde_json::from_slice(&bytes) {
            Ok(v) => Some(v),
            Err(e) => {
                eprintln!(
                    "aciddog-subman: warning: unparseable JWT claims (OpenAI changed its token format?): {e}"
                );
                None
            }
        }
    }

    fn b64url(s: &str) -> Option<Vec<u8>> {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_wham_usage() {
        let v: Value = serde_json::json!({
            "plan_type": "pro",
            "rate_limit": {
                "primary_window": {"used_percent": 41.0, "limit_window_seconds": 18000, "reset_at": 1783700000},
                "secondary_window": {"used_percent": 9.0, "limit_window_seconds": 604800, "reset_at": "2026-07-14T00:00:00Z"}
            }
        });
        let u = parse_usage(&v).unwrap();
        assert_eq!(u.plan.as_deref(), Some("pro"));
        assert_eq!(u.windows[0].label, "5h");
        assert!(
            u.windows[0]
                .resets_at
                .as_deref()
                .unwrap()
                .starts_with("2026-")
        );
        assert_eq!(u.windows[1].label, "week");
        assert_eq!(u.windows[1].used_pct, 9.0);
    }

    #[test]
    fn decodes_jwt_claims() {
        // {"email":"a@b.c"} base64url, unsigned test token.
        let payload = "eyJlbWFpbCI6ImFAYi5jIn0";
        let claims = base64_decode::jwt_claims(&format!("x.{payload}.y")).unwrap();
        assert_eq!(claims["email"].as_str(), Some("a@b.c"));
    }
}
