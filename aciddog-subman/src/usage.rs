//! Usage reporting: normalized per-account reports over the providers'
//! (unofficial) usage endpoints. One provider failing is a per-report
//! `ok:false`, never a command failure — usage must not block switching.

use std::time::Duration;

use anyhow::Result;
use serde::Serialize;

use crate::config::Config;
use crate::dirs::Dirs;
use crate::provider::ProviderId;
use crate::store;

#[derive(Debug, Clone, Serialize)]
pub struct UsageWindow {
    pub label: String,
    pub used_pct: f64,
    pub resets_at: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ProviderUsage {
    pub plan: Option<String>,
    pub windows: Vec<UsageWindow>,
}

#[derive(Debug, Serialize)]
pub struct UsageReport {
    pub provider: String,
    pub name: String,
    /// Whether this account is the provider's active one (the UI pill
    /// filters on it when reports cover every account).
    pub active: bool,
    pub ok: bool,
    pub plan: Option<String>,
    pub windows: Vec<UsageWindow>,
    pub error: Option<String>,
    pub fetched_at: String,
}

/// `usage [<provider>] [--name N | --all]` — default target is the active
/// account of each provider (all four when no provider is given); `--all`
/// reports every stored account, parked ones from their snapshots.
pub fn run(
    dirs: &Dirs,
    config: &Config,
    provider: Option<ProviderId>,
    name: Option<String>,
    all: bool,
    json: bool,
) -> Result<()> {
    if name.is_some() && provider.is_none() {
        anyhow::bail!("--name requires a provider");
    }
    let state = store::load_state(dirs)?;
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()?;

    let mut reports = Vec::new();
    for id in ProviderId::ALL {
        if provider.is_some_and(|p| p != id) {
            continue;
        }
        let targets: Vec<String> = if all {
            store::list_accounts(dirs, Some(id))?
                .into_iter()
                .map(|m| m.name)
                .collect()
        } else {
            match &name {
                Some(n) => vec![n.clone()],
                None => store::active_name(&state, id)
                    .map(str::to_string)
                    .into_iter()
                    .collect(),
            }
        };
        if targets.is_empty() {
            // Sweeping all providers: silently skip ones with nothing to
            // report. An explicit provider with no active account is worth
            // a report (unless --all, where empty just means no accounts).
            if provider.is_some() && !all {
                reports.push(error_report(id, "-", "no active account"));
            }
            continue;
        }
        for account in targets {
            if !store::account_exists(dirs, id, &account) {
                reports.push(error_report(id, &account, "no such account"));
                continue;
            }
            let is_active = store::active_name(&state, id) == Some(account.as_str());
            // Active accounts read the live files (freshest tokens); parked
            // ones read their snapshot. zai always reads its snapshot (no
            // live files).
            let root = if is_active && id != ProviderId::Zai {
                dirs.home.clone()
            } else {
                store::files_dir(dirs, id, &account)
            };
            let plan_hint = match store::load_meta(dirs, id, &account) {
                Ok(m) => m.plan,
                Err(e) => {
                    eprintln!(
                        "aciddog-subman: warning: unreadable meta for {}/{account}: {e:#}",
                        id.name()
                    );
                    None
                }
            };
            let url_override = config.overrides(id.name()).usage_url;
            let report =
                match crate::providers::fetch_usage(id, &client, &root, url_override.as_deref()) {
                    Ok(u) => UsageReport {
                        provider: id.name().to_string(),
                        name: account,
                        active: is_active,
                        ok: true,
                        plan: u.plan.or(plan_hint),
                        windows: u.windows,
                        error: None,
                        fetched_at: store::now_iso(),
                    },
                    Err(e) => {
                        let mut r = error_report(id, &account, &format!("{e:#}"));
                        r.plan = plan_hint;
                        r.active = is_active;
                        r
                    }
                };
            reports.push(report);
        }
    }

    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "reports": reports }))?
        );
        return Ok(());
    }
    if reports.is_empty() {
        println!("no active accounts (see 'aciddog-subman list')");
        return Ok(());
    }
    for r in &reports {
        let plan = r.plan.as_deref().unwrap_or("-");
        if r.ok {
            let windows: Vec<String> = r
                .windows
                .iter()
                .map(|w| {
                    let reset = w
                        .resets_at
                        .as_deref()
                        .map(|t| format!(" (resets {})", human_time(t)))
                        .unwrap_or_default();
                    format!("{} {:.0}% used{reset}", w.label, w.used_pct)
                })
                .collect();
            println!(
                "{:<8} {:<16} {:<12} {}",
                r.provider,
                r.name,
                plan,
                windows.join(", ")
            );
        } else {
            println!(
                "{:<8} {:<16} {:<12} error: {}",
                r.provider,
                r.name,
                plan,
                r.error.as_deref().unwrap_or("unknown")
            );
        }
    }
    Ok(())
}

fn error_report(id: ProviderId, name: &str, error: &str) -> UsageReport {
    UsageReport {
        provider: id.name().to_string(),
        name: name.to_string(),
        active: false,
        ok: false,
        plan: None,
        windows: Vec::new(),
        error: Some(error.to_string()),
        fetched_at: store::now_iso(),
    }
}

/// Compact local rendering of an ISO timestamp (falls back to the raw string).
fn human_time(iso: &str) -> String {
    match chrono::DateTime::parse_from_rfc3339(iso) {
        Ok(t) => t
            .with_timezone(&chrono::Local)
            .format("%a %H:%M")
            .to_string(),
        Err(_) => iso.to_string(),
    }
}
