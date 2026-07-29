//! The non-swap account commands: list, active, remove, rename.

use anyhow::{Context, Result};

use crate::dirs::Dirs;
use crate::provider::ProviderId;
use crate::store;

pub fn list(dirs: &Dirs, provider: Option<ProviderId>, json: bool) -> Result<()> {
    let state = store::load_state(dirs)?;
    let accounts = store::list_accounts(dirs, provider)?;

    if json {
        let rows: Vec<serde_json::Value> = accounts
            .iter()
            .map(|m| {
                let active = state.active.get(&m.provider).map(String::as_str) == Some(&m.name);
                serde_json::json!({
                    "provider": m.provider,
                    "name": m.name,
                    "active": active,
                    "label": m.label,
                    "plan": m.plan,
                    "models": store::effective_models(m),
                    "harnesses": store::effective_harnesses(m),
                    "created_at": m.created_at,
                    "last_used_at": m.last_used_at,
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "accounts": rows }))?
        );
        return Ok(());
    }

    if accounts.is_empty() {
        println!("no accounts (add one with 'aciddog-subman login <provider>' or 'import')");
        return Ok(());
    }
    println!(
        "{:<8} {:<16} {:<7} {:<28} {:<12} LAST USED",
        "PROVIDER", "NAME", "ACTIVE", "LABEL", "PLAN"
    );
    for m in &accounts {
        let active = state.active.get(&m.provider).map(String::as_str) == Some(&m.name);
        println!(
            "{:<8} {:<16} {:<7} {:<28} {:<12} {}",
            m.provider,
            m.name,
            if active { "*" } else { "" },
            m.label.as_deref().unwrap_or("-"),
            m.plan.as_deref().unwrap_or("-"),
            m.last_used_at,
        );
    }
    Ok(())
}

pub struct ModelEdit {
    pub add: Vec<String>,
    pub remove: Vec<String>,
    pub set: Vec<String>,
    pub clear: bool,
}

impl ModelEdit {
    fn is_mutation(&self) -> bool {
        self.clear || !self.add.is_empty() || !self.remove.is_empty() || !self.set.is_empty()
    }
}

/// Show or edit an account's model list. Edits operate on the *effective*
/// list (stored, or provider defaults when empty), so removing a default
/// materializes defaults-minus-removed; `--clear` resets to defaults.
pub fn models(
    dirs: &Dirs,
    provider: ProviderId,
    name: &str,
    edit: &ModelEdit,
    json: bool,
) -> Result<()> {
    if !edit.is_mutation() {
        let meta = store::load_meta(dirs, provider, name)?;
        let models = store::effective_models(&meta);
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "provider": meta.provider, "name": meta.name, "models": models,
                }))?
            );
        } else {
            for m in models {
                println!("{m}");
            }
        }
        return Ok(());
    }

    for m in edit.add.iter().chain(&edit.remove).chain(&edit.set) {
        store::validate_model(m)?;
    }
    let _lock = store::lock(dirs)?;
    let mut meta = store::load_meta(dirs, provider, name)?;
    let mut models = if edit.clear {
        Vec::new()
    } else if !edit.set.is_empty() {
        edit.set.clone()
    } else {
        let mut current = store::effective_models(&meta);
        current.retain(|m| !edit.remove.contains(m));
        current.extend(edit.add.iter().cloned());
        current
    };
    let mut seen = std::collections::HashSet::new();
    models.retain(|m| seen.insert(m.clone()));
    meta.models = models;
    store::save_meta(dirs, &meta)?;
    let effective = store::effective_models(&meta);
    println!(
        "{} {} models: {}",
        provider,
        name,
        if effective.is_empty() {
            "(none)".to_string()
        } else {
            effective.join(", ")
        }
    );
    Ok(())
}

/// Show or replace the harnesses an account is enabled for. The provider's
/// home harness is always kept in the list — its native credential files
/// are the snapshot's source of truth.
pub fn harnesses(
    dirs: &Dirs,
    provider: ProviderId,
    name: &str,
    set: &[String],
    clear: bool,
    json: bool,
) -> Result<()> {
    if set.is_empty() && !clear {
        let meta = store::load_meta(dirs, provider, name)?;
        let harnesses = store::effective_harnesses(&meta);
        if json {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "provider": meta.provider, "name": meta.name, "harnesses": harnesses,
                }))?
            );
        } else {
            for h in harnesses {
                println!("{h}");
            }
        }
        return Ok(());
    }
    if clear {
        let _lock = store::lock(dirs)?;
        let mut meta = store::load_meta(dirs, provider, name)?;
        meta.harnesses = Vec::new();
        store::save_meta(dirs, &meta)?;
        let effective = store::effective_harnesses(&meta);
        println!(
            "{} {} harnesses: {}",
            provider,
            name,
            if effective.is_empty() {
                "(none)".to_string()
            } else {
                effective.join(", ")
            }
        );
        return Ok(());
    }

    let supported = provider.harnesses();
    if supported.is_empty() {
        anyhow::bail!("{provider} has no harness CLIs");
    }
    for h in set {
        if !supported.contains(&h.as_str()) {
            anyhow::bail!(
                "harness '{h}' does not support {provider} subscriptions (supported: {})",
                supported.join(", ")
            );
        }
    }
    // The home harness (when the provider has one) owns the snapshot and is
    // always kept; zai has none, so its list is exactly what was set.
    let mut list: Vec<String> = provider
        .home_harness()
        .map(|h| vec![h.to_string()])
        .unwrap_or_default();
    for h in set {
        if !list.iter().any(|x| x == h) {
            list.push(h.clone());
        }
    }
    let _lock = store::lock(dirs)?;
    let mut meta = store::load_meta(dirs, provider, name)?;
    meta.harnesses = list;
    store::save_meta(dirs, &meta)?;
    println!(
        "{} {} harnesses: {}",
        provider,
        name,
        store::effective_harnesses(&meta).join(", ")
    );
    Ok(())
}

/// Scrape the models an account can run by driving its harness's /model
/// picker through `aciddog-run discover models`. Entirely LOCK-FREE: the
/// spawned session shells `subman materialize/collect`, which take the
/// store flock — holding it here would deadlock. Callers write the result
/// under the lock afterwards (`apply_discovered`).
pub fn run_discovery(dirs: &Dirs, id: ProviderId, name: &str) -> Result<Vec<String>> {
    store::validate_name(name)?;
    let harness = id
        .home_harness()
        .ok_or_else(|| anyhow::anyhow!("{id} has no harness CLI to discover models from"))?;
    store::load_meta(dirs, id, name)?;

    let isolated = crate::provider::isolation(id).is_some();
    if !isolated {
        // No per-session isolation (copilot): the session runs on the live
        // login, so it only reflects this account when it is the active one.
        let state = store::load_state(dirs)?;
        if store::active_name(&state, id) != Some(name) {
            anyhow::bail!(
                "{id} has no per-session credential isolation; discovery reads the live login. Make '{name}' active first: aciddog-subman switch {id} {name}"
            );
        }
    }

    let bin = std::env::var("ACIDDOG_SUBMAN_RUN_BIN").unwrap_or_else(|_| "aciddog-run".into());
    let mut cmd = std::process::Command::new(&bin);
    cmd.args(["discover", "models", harness, "--json"]);
    if isolated {
        cmd.args(["--subscription", name]);
    }
    let out = cmd
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| {
            format!(
                "failed to start '{bin}' (is aciddog-run installed? set ACIDDOG_SUBMAN_RUN_BIN)"
            )
        })?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        anyhow::bail!(
            "aciddog-run discovery failed: {}",
            stderr.trim().lines().last().unwrap_or("(no output)")
        );
    }
    let value: serde_json::Value =
        serde_json::from_slice(&out.stdout).context("invalid discovery JSON from aciddog-run")?;
    let mut models = Vec::new();
    for m in value["models"]
        .as_array()
        .context("discovery JSON missing models")?
    {
        let m = m.as_str().unwrap_or_default().to_string();
        store::validate_model(&m)?;
        if !models.contains(&m) {
            models.push(m);
        }
    }
    if models.is_empty() {
        anyhow::bail!("discovery returned no models");
    }
    Ok(models)
}

/// Replace an account's stored model list with a discovered one (takes the
/// lock — run AFTER the lock-free `run_discovery`).
pub fn apply_discovered(
    dirs: &Dirs,
    id: ProviderId,
    name: &str,
    models: Vec<String>,
) -> Result<()> {
    let _lock = store::lock(dirs)?;
    let mut meta = store::load_meta(dirs, id, name)?;
    meta.models = models;
    store::save_meta(dirs, &meta)
}

/// `models <provider> <name> --discover`: run discovery, replace the stored
/// list, print it (same shape as the read path).
pub fn discover_models(dirs: &Dirs, id: ProviderId, name: &str, json: bool) -> Result<()> {
    let models = run_discovery(dirs, id, name)?;
    apply_discovered(dirs, id, name, models.clone())?;
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "provider": id.name(), "name": name, "models": models,
            }))?
        );
    } else {
        println!("{} {} models: {}", id, name, models.join(", "));
    }
    Ok(())
}

pub fn active(dirs: &Dirs, provider: Option<ProviderId>, json: bool) -> Result<()> {
    let state = store::load_state(dirs)?;
    if json {
        let mut map = serde_json::Map::new();
        for id in ProviderId::ALL {
            if provider.is_some_and(|p| p != id) {
                continue;
            }
            map.insert(
                id.name().to_string(),
                state
                    .active
                    .get(id.name())
                    .map(|n| serde_json::Value::String(n.clone()))
                    .unwrap_or(serde_json::Value::Null),
            );
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "active": map }))?
        );
        return Ok(());
    }
    for id in ProviderId::ALL {
        if provider.is_some_and(|p| p != id) {
            continue;
        }
        println!(
            "{:<8} {}",
            id.name(),
            state
                .active
                .get(id.name())
                .map(String::as_str)
                .unwrap_or("-")
        );
    }
    Ok(())
}

pub fn remove(dirs: &Dirs, id: ProviderId, name: &str) -> Result<()> {
    store::validate_name(name)?;
    let _lock = store::lock(dirs)?;
    if !store::account_exists(dirs, id, name) {
        anyhow::bail!("no account '{name}' for provider {id}");
    }
    let mut state = store::load_state(dirs)?;
    let was_active = store::active_name(&state, id) == Some(name);
    std::fs::remove_dir_all(dirs.account_dir(id.name(), name))?;
    // Per-subscription packages die with the account. Best-effort shell-out
    // (aciddog-pkg owns the overlay + its lockfile/state); on failure the
    // user gets the exact command to run.
    if let Some(harness) = id.home_harness() {
        let overlay = dirs.pkg_overlay_dir(harness, name);
        if overlay.exists() {
            let bin =
                std::env::var("ACIDDOG_SUBMAN_PKG_BIN").unwrap_or_else(|_| "aciddog-pkg".into());
            let purged = std::process::Command::new(&bin)
                .args(["sub", "purge", harness, name])
                .status()
                .is_ok_and(|s| s.success());
            if purged {
                println!("purged per-subscription packages for {harness}/{name}");
            } else {
                eprintln!(
                    "aciddog-subman: note: per-subscription packages remain for \
                     {harness}/{name}; run 'aciddog-pkg sub purge {harness} {name}'"
                );
            }
        }
    }
    let mut state_dirty = false;
    if was_active {
        state.active.remove(id.name());
        state_dirty = true;
        eprintln!(
            "aciddog-subman: note: '{name}' was active — its live credential files are left in place and are now unmanaged"
        );
    }
    // Global pi/omp entries this account owned become unmanaged too.
    for owners in state.harness_entries.values_mut() {
        if owners.get(id.name()).map(String::as_str) == Some(name) {
            owners.remove(id.name());
            state_dirty = true;
        }
    }
    state.harness_entries.retain(|_, owners| !owners.is_empty());
    if state_dirty {
        store::save_state(dirs, &state)?;
    }
    println!("removed {id}/{name}");
    Ok(())
}

pub fn rename(dirs: &Dirs, id: ProviderId, old: &str, new: &str) -> Result<()> {
    store::validate_name(old)?;
    store::validate_name(new)?;
    let _lock = store::lock(dirs)?;
    if !store::account_exists(dirs, id, old) {
        anyhow::bail!("no account '{old}' for provider {id}");
    }
    if store::account_exists(dirs, id, new) {
        anyhow::bail!("account '{new}' already exists for provider {id}");
    }
    std::fs::rename(
        dirs.account_dir(id.name(), old),
        dirs.account_dir(id.name(), new),
    )?;
    // The overlay cannot be moved: its deploy state and hook commands record
    // absolute paths under the old account name.
    if let Some(harness) = id.home_harness()
        && dirs.pkg_overlay_dir(harness, old).exists()
    {
        eprintln!(
            "aciddog-subman: note: per-subscription packages were installed for '{old}'; \
             run 'aciddog-pkg sub purge {harness} {old}' and reinstall them for '{new}'"
        );
    }
    let mut meta = store::load_meta(dirs, id, new)?;
    meta.name = new.to_string();
    store::save_meta(dirs, &meta)?;
    let mut state = store::load_state(dirs)?;
    let mut state_dirty = false;
    if store::active_name(&state, id) == Some(old) {
        state.active.insert(id.name().to_string(), new.to_string());
        state_dirty = true;
    }
    for owners in state.harness_entries.values_mut() {
        if owners.get(id.name()).map(String::as_str) == Some(old) {
            owners.insert(id.name().to_string(), new.to_string());
            state_dirty = true;
        }
    }
    if state_dirty {
        store::save_state(dirs, &state)?;
    }
    println!("renamed {id}/{old} -> {id}/{new}");
    Ok(())
}
