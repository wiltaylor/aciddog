pub mod claude;
pub mod copilot;
pub mod openai;
pub mod zai;

use std::path::Path;

use crate::provider::ProviderId;
use crate::usage::ProviderUsage;

/// Best-effort (label, plan) hints read from a live login, recorded into
/// account meta at import/login time.
pub fn describe(id: ProviderId, home: &Path) -> (Option<String>, Option<String>) {
    match id {
        ProviderId::Claude => claude::describe(home),
        ProviderId::Openai => openai::describe(home),
        ProviderId::Copilot => copilot::describe(home),
        ProviderId::Zai => (None, None),
    }
}

/// Fetch usage for an account. `root` mirrors the home layout: the real home
/// dir for the active account (freshest tokens), the account's `files/`
/// snapshot dir otherwise. zai always gets its snapshot dir (`apikey` file).
pub fn fetch_usage(
    id: ProviderId,
    client: &reqwest::blocking::Client,
    root: &Path,
    url_override: Option<&str>,
) -> anyhow::Result<ProviderUsage> {
    match id {
        ProviderId::Claude => claude::fetch_usage(client, root, url_override),
        ProviderId::Openai => openai::fetch_usage(client, root, url_override),
        ProviderId::Copilot => copilot::fetch_usage(client, root, url_override),
        ProviderId::Zai => zai::fetch_usage(client, root, url_override),
    }
}

/// Resolve a usage URL: config override → env override → built-in default.
pub(crate) fn usage_url(default: &str, env_var: &str, override_: Option<&str>) -> String {
    if let Some(u) = override_ {
        return u.to_string();
    }
    match std::env::var(env_var) {
        Ok(v) if !v.is_empty() => v,
        _ => default.to_string(),
    }
}

/// GET `url` and parse the body as JSON, mapping non-2xx to a readable error.
pub(crate) fn get_json(
    req: reqwest::blocking::RequestBuilder,
) -> anyhow::Result<serde_json::Value> {
    let resp = req.send()?;
    let status = resp.status();
    let body = resp.text().unwrap_or_default();
    if !status.is_success() {
        let snippet: String = body.chars().take(200).collect();
        anyhow::bail!("HTTP {status}: {snippet}");
    }
    Ok(serde_json::from_str(&body)?)
}
