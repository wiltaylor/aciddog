//! Per-session credential isolation. `materialize` builds a session-private
//! config dir for an account — a symlink farm over the real config dir
//! (settings, plugins, sessions, …) plus real 0600 copies of the account's
//! credential files — and prints the env var that points the harness at it.
//! `collect` copies refreshed credentials back into the snapshot on session
//! exit (and into the live home copy when the account is the globally
//! active one, so a later `switch` sync-back can't clobber newer tokens).
//!
//! The global active pointer is untouched: any number of sessions can run
//! any mix of accounts concurrently. Same-account sessions each get their
//! own dir; collects serialize on the store flock, last write wins.

use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::dirs::{Dirs, ensure_private_dir};
use crate::provider::{ProviderId, cred_paths, isolation};
use crate::store;
use crate::swap;

/// Claude keeps its top-level state (onboarding, trust, project index) in
/// `.claude.json` under the config dir — a symlink would leak writes back
/// into the real config, so it gets a private copy instead.
const CLAUDE_STATE_FILE: &str = ".claude.json";

pub fn materialize(dirs: &Dirs, id: ProviderId, name: &str, dir: &Path, json: bool) -> Result<()> {
    store::validate_name(name)?;
    let Some(spec) = isolation(id) else {
        bail!(
            "per-session isolation is not supported for {id}{}",
            if id == ProviderId::Copilot {
                " (no config-dir env var; use the global 'switch' instead)"
            } else {
                ""
            }
        );
    };
    let _lock = store::lock(dirs)?;
    if !store::account_exists(dirs, id, name) {
        bail!("no account '{name}' for provider {id} (see 'aciddog-subman list {id}')");
    }

    ensure_private_dir(dir)?;
    if std::fs::read_dir(dir)?.next().is_some() {
        bail!("session dir {} is not empty", dir.display());
    }

    // The credential rel-paths this provider owns — excluded from the farm.
    let cred_rels: Vec<String> = cred_paths(id)
        .iter()
        .flat_map(|s| {
            let mut rels = swap::resolve(&dirs.home, s);
            rels.extend(swap::resolve(&store::files_dir(dirs, id, name), s));
            rels
        })
        .collect();

    // Symlink farm over the real config dir, so the session behaves like the
    // user's normal setup (settings, plugins, skills, sessions history).
    let real_cfg = dirs.home.join(spec.config_rel);
    let session_cfg = dir.join(spec.config_rel);
    ensure_private_dir(&session_cfg)?;
    if let Ok(entries) = std::fs::read_dir(&real_cfg) {
        for item in entries.flatten() {
            let Some(entry_name) = item.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let rel = format!("{}/{}", spec.config_rel, entry_name);
            if cred_rels.contains(&rel)
                || entry_name.ends_with(".subman-stash")
                || entry_name.ends_with(".subman-tmp")
                || (id == ProviderId::Claude && entry_name == CLAUDE_STATE_FILE)
            {
                continue;
            }
            std::os::unix::fs::symlink(item.path(), session_cfg.join(&entry_name))
                .with_context(|| format!("failed to link {rel}"))?;
        }
    }

    // The account's credentials — real private copies, never links.
    let files = store::files_dir(dirs, id, name);
    for cred in cred_paths(id) {
        let stored = swap::resolve(&files, cred);
        if stored.is_empty() && cred.required() {
            bail!(
                "account '{name}' has no stored {id} credentials; re-login with \
                 'aciddog-subman login {id} --name {name}'"
            );
        }
        for rel in stored {
            store::copy_file_private(&files.join(&rel), &dir.join(&rel))?;
        }
    }

    // Claude state: prefer an existing config-dir copy, else the legacy
    // home-root file. Missing is fine (fresh install). The copy carries the
    // ACTIVE login's identity (oauthAccount/userID — what /status shows),
    // so overwrite it with this account's snapshot: the session must
    // display the account it actually runs as.
    if id == ProviderId::Claude {
        let source = [
            real_cfg.join(CLAUDE_STATE_FILE),
            dirs.home.join(CLAUDE_STATE_FILE),
        ]
        .into_iter()
        .find(|p| p.is_file());
        if let Some(source) = source {
            let target = session_cfg.join(CLAUDE_STATE_FILE);
            store::copy_file_private(&source, &target)?;
            heal_claude_identity(dirs, name);
            patch_claude_identity(dirs, name, &target)?;
        }
    }

    let mut meta = store::load_meta(dirs, id, name)?;
    meta.last_used_at = store::now_iso();
    store::save_meta(dirs, &meta)?;

    let env_value = session_cfg.display().to_string();
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "dir": dir.display().to_string(),
                "env": { spec.env_var: env_value },
                "provider": id.name(),
                "name": name,
            }))?
        );
    } else {
        println!("{}={env_value}", spec.env_var);
    }
    Ok(())
}

/// Accounts without an identity snapshot (imported before it existed, or
/// with a login predating this subman): build one from the OAuth profile
/// endpoint — the account's own token says who it is. Best-effort: offline
/// just means the session keeps the copied (active-login) identity until a
/// later spawn heals it.
fn heal_claude_identity(dirs: &Dirs, name: &str) {
    let identity_path = dirs.account_dir("claude", name).join("identity.json");
    if identity_path.is_file() {
        return;
    }
    let files = store::files_dir(dirs, ProviderId::Claude, name);
    match crate::providers::claude::fetch_identity(&files) {
        Ok(identity) => {
            if let Err(e) = store::write_private(
                &identity_path,
                serde_json::to_string_pretty(&identity)
                    .unwrap_or_default()
                    .as_bytes(),
            ) {
                eprintln!("aciddog-subman: warning: failed to store claude identity: {e:#}");
            }
        }
        Err(e) => eprintln!(
            "aciddog-subman: warning: could not fetch the claude account identity for '{name}' (session will display the active login): {e:#}"
        ),
    }
}

/// Overwrite the session state file's identity keys with the account's
/// snapshot (written at import/login, or healed from the profile endpoint).
/// Still missing (offline) = the copied identity stays.
fn patch_claude_identity(dirs: &Dirs, name: &str, state_path: &Path) -> Result<()> {
    let identity_path = dirs.account_dir("claude", name).join("identity.json");
    let Ok(identity) = std::fs::read(&identity_path) else {
        return Ok(());
    };
    let Ok(serde_json::Value::Object(identity)) = serde_json::from_slice(&identity) else {
        return Ok(());
    };
    let bytes = std::fs::read(state_path)
        .with_context(|| format!("failed to read {}", state_path.display()))?;
    let Ok(mut state) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return Ok(()); // corrupt state copy: leave it for claude to handle
    };
    if let Some(obj) = state.as_object_mut() {
        for (key, value) in identity {
            obj.insert(key, value);
        }
    }
    store::write_private(state_path, serde_json::to_string(&state)?.as_bytes())
}

pub fn collect(dirs: &Dirs, id: ProviderId, name: &str, dir: &Path) -> Result<()> {
    store::validate_name(name)?;
    if isolation(id).is_none() {
        bail!("per-session isolation is not supported for {id}");
    }
    let _lock = store::lock(dirs)?;
    // Account deleted while the session ran: nothing to collect into.
    let mut meta = store::load_meta(dirs, id, name)?;

    let files = store::files_dir(dirs, id, name);
    let state = store::load_state(dirs)?;
    let is_active = store::active_name(&state, id) == Some(name);
    for cred in cred_paths(id) {
        let session = swap::resolve(dir, cred);
        if session.is_empty() {
            eprintln!(
                "aciddog-subman: warning: no {id} credentials in {}; keeping the stored snapshot",
                dir.display()
            );
            continue;
        }
        for rel in session {
            let src = dir.join(&rel);
            // The farm links non-credential files back into the real config;
            // a credential that is somehow a symlink must not be followed.
            if std::fs::symlink_metadata(&src)?.file_type().is_symlink() {
                eprintln!(
                    "aciddog-subman: warning: {} is a symlink; skipping",
                    src.display()
                );
                continue;
            }
            store::copy_file_private(&src, &files.join(&rel))?;
            if is_active {
                store::copy_file_private(&src, &dirs.home.join(&rel))?;
            }
        }
    }

    meta.last_used_at = store::now_iso();
    store::save_meta(dirs, &meta)?;
    println!("collected {id}/{name} credentials from {}", dir.display());
    Ok(())
}
