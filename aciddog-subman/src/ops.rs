//! The non-swap account commands: list, active, remove, rename.

use anyhow::Result;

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
    if was_active {
        state.active.remove(id.name());
        store::save_state(dirs, &state)?;
        eprintln!(
            "aciddog-subman: note: '{name}' was active — its live credential files are left in place and are now unmanaged"
        );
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
    let mut meta = store::load_meta(dirs, id, new)?;
    meta.name = new.to_string();
    store::save_meta(dirs, &meta)?;
    let mut state = store::load_state(dirs)?;
    if store::active_name(&state, id) == Some(old) {
        state.active.insert(id.name().to_string(), new.to_string());
        store::save_state(dirs, &state)?;
    }
    println!("renamed {id}/{old} -> {id}/{new}");
    Ok(())
}
