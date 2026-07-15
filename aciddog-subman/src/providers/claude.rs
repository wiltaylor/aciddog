//! Claude (Anthropic subscription) — OAuth credentials in
//! `.claude/.credentials.json`. The usage endpoint is the one Claude Code's
//! own /usage hits; it is undocumented, so it lives behind overrides and a
//! pure parser.

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::usage::{ProviderUsage, UsageWindow};

const USAGE_URL: &str = "https://api.anthropic.com/api/oauth/usage";
const PROFILE_URL: &str = "https://api.anthropic.com/api/oauth/profile";
/// The endpoint rate-limits aggressively unless the UA looks like Claude
/// Code itself.
const USER_AGENT: &str = "claude-code/2.1.206";

/// Claude's top-level state file (`.claude.json`): newer installs keep it
/// inside the config dir, older ones at the home root.
pub fn state_file(home: &Path) -> Option<std::path::PathBuf> {
    [home.join(".claude/.claude.json"), home.join(".claude.json")]
        .into_iter()
        .find(|p| p.is_file())
}

/// The account identity claude displays (/status email, organization):
/// `oauthAccount` + `userID` from the state file. Snapshotted per account
/// so isolated sessions can show the account they actually run as.
pub fn read_identity(home: &Path) -> Option<Value> {
    let bytes = std::fs::read(state_file(home)?).ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    let mut out = serde_json::Map::new();
    for key in ["oauthAccount", "userID"] {
        if let Some(val) = v.get(key).filter(|val| !val.is_null()) {
            out.insert(key.to_string(), val.clone());
        }
    }
    (!out.is_empty()).then_some(Value::Object(out))
}

/// Build the account's display identity from the OAuth profile endpoint —
/// the token itself is the source of truth. (The live state file is only
/// rewritten by an actual `claude` login, so after a credential `switch` it
/// still describes the previously logged-in account.) `root` mirrors the
/// home layout: the account's `files/` snapshot dir.
pub fn fetch_identity(root: &Path) -> Result<Value> {
    let creds = read_creds(root)?;
    let token = creds["claudeAiOauth"]["accessToken"]
        .as_str()
        .context("no accessToken in .claude/.credentials.json")?;
    let url = super::usage_url(PROFILE_URL, "ACIDDOG_SUBMAN_CLAUDE_PROFILE_URL", None);
    let ua = std::env::var("ACIDDOG_SUBMAN_CLAUDE_UA").unwrap_or_else(|_| USER_AGENT.to_string());
    let client = reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(5))
        .build()?;
    let v = super::get_json(
        client
            .get(url)
            .bearer_auth(token)
            .header("anthropic-beta", "oauth-2025-04-20")
            .header("User-Agent", ua),
    )?;
    let account = &v["account"];
    let org = &v["organization"];
    if !account["email"].is_string() {
        anyhow::bail!("profile response carried no account email");
    }
    // The `.claude.json` oauthAccount shape claude's /status reads.
    Ok(serde_json::json!({
        "oauthAccount": {
            "accountUuid": account["uuid"],
            "emailAddress": account["email"],
            "organizationUuid": org["uuid"],
            "organizationName": org["name"],
            "organizationType": org["organization_type"],
            "organizationRateLimitTier": org["rate_limit_tier"],
        }
    }))
}

pub fn describe(home: &Path) -> (Option<String>, Option<String>) {
    let plan = read_creds(home).ok().and_then(|c| {
        c["claudeAiOauth"]["subscriptionType"]
            .as_str()
            .map(str::to_string)
    });
    // The state file mixes account info with project history — read the
    // email for the label, never swap the file.
    let label = read_identity(home).and_then(|v| {
        v["oauthAccount"]["emailAddress"]
            .as_str()
            .map(str::to_string)
    });
    (label, plan)
}

pub fn fetch_usage(
    client: &reqwest::blocking::Client,
    root: &Path,
    url_override: Option<&str>,
) -> Result<ProviderUsage> {
    let creds = read_creds(root)?;
    let oauth = &creds["claudeAiOauth"];
    let token = oauth["accessToken"]
        .as_str()
        .context("no accessToken in .claude/.credentials.json")?;
    if let Some(expires_ms) = oauth["expiresAt"].as_i64()
        && chrono::Utc::now().timestamp_millis() >= expires_ms
    {
        anyhow::bail!("access token expired — run claude once (it refreshes on start) or re-login");
    }

    let url = super::usage_url(USAGE_URL, "ACIDDOG_SUBMAN_CLAUDE_USAGE_URL", url_override);
    let ua = std::env::var("ACIDDOG_SUBMAN_CLAUDE_UA").unwrap_or_else(|_| USER_AGENT.to_string());
    let body = super::get_json(
        client
            .get(url)
            .bearer_auth(token)
            .header("anthropic-beta", "oauth-2025-04-20")
            .header("User-Agent", ua)
            .header("Content-Type", "application/json"),
    )?;
    let mut usage = parse_usage(&body)?;
    if usage.plan.is_none() {
        usage.plan = oauth["subscriptionType"].as_str().map(str::to_string);
    }
    Ok(usage)
}

pub fn parse_usage(v: &Value) -> Result<ProviderUsage> {
    let mut windows = Vec::new();
    for (key, label) in [
        ("five_hour", "5h"),
        ("seven_day", "week"),
        ("seven_day_opus", "week (opus)"),
        ("seven_day_sonnet", "week (sonnet)"),
    ] {
        let w = &v[key];
        let Some(used) = w["utilization"].as_f64() else {
            continue;
        };
        windows.push(UsageWindow {
            label: label.to_string(),
            used_pct: used,
            resets_at: w["resets_at"].as_str().map(str::to_string),
        });
    }
    if windows.is_empty() {
        anyhow::bail!("no usage windows in response (endpoint shape changed?)");
    }
    Ok(ProviderUsage {
        plan: None,
        windows,
    })
}

fn read_creds(root: &Path) -> Result<Value> {
    let path = root.join(".claude/.credentials.json");
    let bytes =
        std::fs::read(&path).with_context(|| format!("failed to read {}", path.display()))?;
    serde_json::from_slice(&bytes).with_context(|| format!("failed to parse {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_oauth_usage() {
        let v: Value = serde_json::json!({
            "five_hour": {"utilization": 34.0, "resets_at": "2026-07-10T12:00:00Z"},
            "seven_day": {"utilization": 12.5, "resets_at": "2026-07-14T00:00:00Z"},
            "seven_day_opus": {"utilization": null},
            "extra_usage": {"is_enabled": false}
        });
        let u = parse_usage(&v).unwrap();
        assert_eq!(u.windows.len(), 2);
        assert_eq!(u.windows[0].label, "5h");
        assert_eq!(u.windows[0].used_pct, 34.0);
        assert_eq!(u.windows[1].label, "week");
        assert_eq!(
            u.windows[1].resets_at.as_deref(),
            Some("2026-07-14T00:00:00Z")
        );
    }

    #[test]
    fn rejects_unknown_shape() {
        assert!(parse_usage(&serde_json::json!({"nope": 1})).is_err());
    }
}
