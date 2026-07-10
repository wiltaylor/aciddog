//! Z.ai (GLM coding plan) — API-key only. The key lives in the account
//! snapshot (`files/apikey`), never in the home dir; there is no harness
//! login and switch just moves the active pointer.

use std::path::Path;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::usage::{ProviderUsage, UsageWindow};

const USAGE_URL: &str = "https://api.z.ai/api/monitor/usage/quota/limit";

pub fn fetch_usage(
    client: &reqwest::blocking::Client,
    root: &Path,
    url_override: Option<&str>,
) -> Result<ProviderUsage> {
    let path = root.join("apikey");
    let key = std::fs::read_to_string(&path)
        .with_context(|| format!("failed to read {}", path.display()))?;
    let key = key.trim();
    if key.is_empty() {
        anyhow::bail!("stored zai API key is empty");
    }

    let url = super::usage_url(USAGE_URL, "ACIDDOG_SUBMAN_ZAI_USAGE_URL", url_override);
    // Z.ai's monitor endpoints take the raw key — no "Bearer" prefix.
    let body = super::get_json(
        client
            .get(url)
            .header("Authorization", key)
            .header("User-Agent", "aciddog-subman"),
    )?;
    parse_usage(&body)
}

pub fn parse_usage(v: &Value) -> Result<ProviderUsage> {
    let data = &v["data"];
    let limits = data["limits"]
        .as_array()
        .context("no data.limits in response (endpoint shape changed?)")?;
    let mut windows = Vec::new();
    for l in limits {
        let Some(used) = l["percentage"].as_f64() else {
            continue;
        };
        let label = match (l["type"].as_str(), l["unit"].as_i64()) {
            (Some("TOKENS_LIMIT"), Some(3)) => "5h".to_string(),
            (Some("TOKENS_LIMIT"), Some(6)) => "week".to_string(),
            (Some("TIME_LIMIT"), _) => "time".to_string(),
            (Some(t), _) => t.to_lowercase(),
            _ => continue,
        };
        let resets_at = l["nextResetTime"].as_i64().and_then(|ms| {
            chrono::DateTime::from_timestamp_millis(ms)
                .map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
        });
        windows.push(UsageWindow {
            label,
            used_pct: used,
            resets_at,
        });
    }
    if windows.is_empty() {
        anyhow::bail!("no usage limits in response (endpoint shape changed?)");
    }
    Ok(ProviderUsage {
        plan: data["level"].as_str().map(str::to_string),
        windows,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quota_limits() {
        let v: Value = serde_json::json!({
            "code": 200,
            "data": {
                "level": "lite",
                "limits": [
                    {"type": "TOKENS_LIMIT", "unit": 3, "percentage": 16.0, "nextResetTime": 1783700000000i64},
                    {"type": "TOKENS_LIMIT", "unit": 6, "percentage": 4.0, "nextResetTime": 1784000000000i64},
                    {"type": "TIME_LIMIT", "unit": 5, "percentage": 0.0}
                ]
            }
        });
        let u = parse_usage(&v).unwrap();
        assert_eq!(u.plan.as_deref(), Some("lite"));
        assert_eq!(u.windows.len(), 3);
        assert_eq!(u.windows[0].label, "5h");
        assert_eq!(u.windows[0].used_pct, 16.0);
        assert!(
            u.windows[0]
                .resets_at
                .as_deref()
                .unwrap()
                .starts_with("2026-")
        );
        assert_eq!(u.windows[1].label, "week");
        assert_eq!(u.windows[2].label, "time");
    }
}
