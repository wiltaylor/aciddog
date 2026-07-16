//! GitHub Copilot — the CLI prefers the OS keyring; on keyring-less systems
//! it stores its token inside `.copilot/config.json` (`copilotTokens`;
//! older CLIs wrote `.copilot/<host-hash>.tokens.json`). For usage we take
//! any GitHub OAuth token we can find (snapshot files → env → `gh auth
//! token`) and hit the internal endpoint that backs the CLI's own quota
//! display.

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::usage::{ProviderUsage, UsageWindow};

const USAGE_URL: &str = "https://api.github.com/copilot_internal/user";

/// Parse `.copilot/config.json`, which is JSON prefixed with `//` comment
/// lines ("This file is managed automatically."). The file is machine
/// generated, so line-level comment stripping is safe.
pub(crate) fn parse_config(root: &Path) -> Option<Value> {
    let path = root.join(".copilot/config.json");
    let text = std::fs::read_to_string(&path).ok()?;
    let json: String = text
        .lines()
        .filter(|l| !l.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    match serde_json::from_str(&json) {
        Ok(v) => Some(v),
        Err(e) => {
            eprintln!(
                "aciddog-subman: warning: unparseable {} (Copilot changed its format?): {e}",
                path.display()
            );
            None
        }
    }
}

/// Whether the config file carries a token. The file exists (token-less)
/// from first launch on — presence alone means nothing.
pub fn config_has_tokens(root: &Path) -> bool {
    parse_config(root)
        .and_then(|v| {
            v.get("copilotTokens")
                .and_then(Value::as_object)
                .map(|m| !m.is_empty())
        })
        .unwrap_or(false)
}

/// (label, plan) hints for account meta: the logged-in GitHub user.
pub fn describe(home: &Path) -> (Option<String>, Option<String>) {
    let label = parse_config(home)
        .and_then(|v| v["lastLoggedInUser"]["login"].as_str().map(str::to_string));
    (label, None)
}

pub fn fetch_usage(
    client: &reqwest::blocking::Client,
    root: &Path,
    url_override: Option<&str>,
) -> Result<ProviderUsage> {
    let token = find_token(root).context(
        "no GitHub token found (looked in .copilot/*.tokens.json, $COPILOT_GITHUB_TOKEN, $GH_TOKEN, $GITHUB_TOKEN, `gh auth token`)",
    )?;
    let url = super::usage_url(USAGE_URL, "ACIDDOG_SUBMAN_COPILOT_USAGE_URL", url_override);
    let body = super::get_json(
        client
            .get(url)
            .bearer_auth(token)
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "aciddog-subman"),
    )?;
    parse_usage(&body)
}

pub fn parse_usage(v: &Value) -> Result<ProviderUsage> {
    let snapshots = v["quota_snapshots"]
        .as_object()
        .context("no quota_snapshots in response (endpoint shape changed?)")?;
    let reset = v["quota_reset_date"].as_str().map(str::to_string);
    let mut windows = Vec::new();
    for (key, label) in [
        ("premium_interactions", "premium"),
        ("chat", "chat"),
        ("completions", "completions"),
    ] {
        let Some(s) = snapshots.get(key) else {
            continue;
        };
        if s["unlimited"].as_bool() == Some(true) {
            continue;
        }
        let Some(remaining) = s["percent_remaining"].as_f64() else {
            continue;
        };
        windows.push(UsageWindow {
            label: label.to_string(),
            used_pct: (100.0 - remaining).clamp(0.0, 100.0),
            resets_at: reset.clone(),
        });
    }
    if windows.is_empty() {
        anyhow::bail!("no metered quota snapshots in response (all unlimited?)");
    }
    Ok(ProviderUsage {
        plan: v["copilot_plan"].as_str().map(str::to_string),
        windows,
    })
}

/// Token source chain: the snapshot's config.json → legacy tokens.json →
/// env vars → `gh auth token`.
fn find_token(root: &Path) -> Option<String> {
    if let Some(config) = parse_config(root)
        && let Some(t) = config.get("copilotTokens").and_then(find_gh_token)
    {
        return Some(t);
    }
    if let Ok(entries) = std::fs::read_dir(root.join(".copilot")) {
        for item in entries.flatten() {
            let name = item.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.ends_with(".tokens.json") {
                continue;
            }
            if let Ok(bytes) = std::fs::read(item.path())
                && let Ok(v) = serde_json::from_slice::<Value>(&bytes)
                && let Some(t) = find_gh_token(&v)
            {
                return Some(t);
            }
        }
    }
    for var in ["COPILOT_GITHUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"] {
        if let Ok(t) = std::env::var(var)
            && !t.is_empty()
        {
            return Some(t);
        }
    }
    let out = std::process::Command::new("gh")
        .args(["auth", "token"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let t = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!t.is_empty()).then_some(t)
}

/// The tokens.json shape is CLI-internal; find the first string anywhere in
/// it that looks like a GitHub OAuth token.
fn find_gh_token(v: &Value) -> Option<String> {
    match v {
        Value::String(s)
            if s.starts_with("gho_") || s.starts_with("ghu_") || s.starts_with("ghp_") =>
        {
            Some(s.clone())
        }
        Value::Object(map) => map.values().find_map(find_gh_token),
        Value::Array(items) => items.iter().find_map(find_gh_token),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quota_snapshots() {
        let v: Value = serde_json::json!({
            "copilot_plan": "individual",
            "quota_reset_date": "2026-08-01",
            "quota_snapshots": {
                "chat": {"unlimited": true, "percent_remaining": 100.0},
                "completions": {"unlimited": true, "percent_remaining": 100.0},
                "premium_interactions": {"unlimited": false, "percent_remaining": 82.5}
            }
        });
        let u = parse_usage(&v).unwrap();
        assert_eq!(u.plan.as_deref(), Some("individual"));
        assert_eq!(u.windows.len(), 1);
        assert_eq!(u.windows[0].label, "premium");
        assert_eq!(u.windows[0].used_pct, 17.5);
        assert_eq!(u.windows[0].resets_at.as_deref(), Some("2026-08-01"));
    }

    #[test]
    fn finds_token_in_nested_json() {
        let v: Value = serde_json::json!({"a": {"b": [{"accessToken": "gho_abc123"}]}});
        assert_eq!(find_gh_token(&v).as_deref(), Some("gho_abc123"));
        assert!(find_gh_token(&serde_json::json!({"x": "not-a-token"})).is_none());
    }

    /// The CLI's config.json: `//` comment header, token under
    /// `copilotTokens` keyed by host:login.
    #[test]
    fn config_json_with_comment_header_parses() {
        let tmp = tempfile::TempDir::new().unwrap();
        let config = tmp.path().join(".copilot/config.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();

        std::fs::write(
            &config,
            "// User settings belong in settings.json.\n// This file is managed automatically.\n{\"firstLaunchAt\": \"2026-07-13\", \"copilotTokens\": {}}",
        )
        .unwrap();
        assert!(!config_has_tokens(tmp.path()), "empty token map");

        std::fs::write(
            &config,
            "// This file is managed automatically.\n{\"copilotTokens\": {\"https://github.com:user\": \"gho_zzz\"}, \"lastLoggedInUser\": {\"host\": \"https://github.com\", \"login\": \"user\"}}",
        )
        .unwrap();
        assert!(config_has_tokens(tmp.path()));
        assert_eq!(find_token(tmp.path()).as_deref(), Some("gho_zzz"));
        assert_eq!(describe(tmp.path()).0.as_deref(), Some("user"));
    }
}
