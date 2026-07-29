//! The credential swap engine: accounts are snapshots of the harness's own
//! credential files, switched by copying them in and out of the live home
//! locations. Sync-back before every restore means tokens the harness
//! refreshed while an account was active are never lost.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::dirs::Dirs;
use crate::provider::{CredPath, ProviderId, cred_paths};
use crate::store;

/// Rel paths (home-relative) of the files a spec currently matches under
/// `root`. `root` is either the home dir (live) or an account's `files/` dir
/// (snapshot) — the layouts mirror each other.
pub fn resolve(root: &Path, spec: &CredPath) -> Vec<String> {
    match spec {
        CredPath::File { rel, .. } => {
            if root.join(rel).is_file() {
                vec![(*rel).to_string()]
            } else {
                Vec::new()
            }
        }
        CredPath::Glob { dir, suffix, .. } => {
            let mut out = Vec::new();
            if let Ok(entries) = std::fs::read_dir(root.join(dir)) {
                for item in entries.flatten() {
                    let name = item.file_name();
                    let Some(name) = name.to_str() else { continue };
                    if name.ends_with(suffix) && item.path().is_file() {
                        out.push(format!("{dir}/{name}"));
                    }
                }
            }
            out.sort();
            out
        }
    }
}

/// Snapshot claude's display identity (`.claude.json` oauthAccount/userID —
/// what /status shows) into the account dir. ONLY valid at import/login,
/// where the live login is KNOWN to be this account: claude never rewrites
/// the state file on startup, so after a mere credential `switch` it still
/// describes whoever last ran `claude /login`. Everywhere else, missing
/// identities are healed from the OAuth profile endpoint (see
/// isolate::materialize).
pub fn snapshot_live_identity(dirs: &Dirs, id: ProviderId, name: &str) -> Result<()> {
    if id == ProviderId::Claude
        && let Some(identity) = crate::providers::claude::read_identity(&dirs.home)
    {
        store::write_private(
            &dirs.account_dir(id.name(), name).join("identity.json"),
            serde_json::to_string_pretty(&identity)?.as_bytes(),
        )?;
    }
    Ok(())
}

/// Do the live required credential files for this provider exist — with
/// actual credentials in them? File presence alone can lie: copilot's
/// config.json exists (token-less) from the CLI's first launch on, and only
/// carries `copilotTokens` in keyring-less environments.
pub fn live_required_present(home: &Path, id: ProviderId) -> bool {
    cred_paths(id)
        .iter()
        .filter(|s| s.required())
        .all(|s| !resolve(home, s).is_empty() && has_credential_content(home, id, s))
        && cred_paths(id).iter().any(|s| s.required())
}

/// Content check behind `live_required_present`. Everything but copilot's
/// config.json is a pure credential file, where existing = logged in.
fn has_credential_content(root: &Path, id: ProviderId, spec: &CredPath) -> bool {
    match (id, spec) {
        (
            ProviderId::Copilot,
            CredPath::File {
                rel: ".copilot/config.json",
                ..
            },
        ) => crate::providers::copilot::config_has_tokens(root),
        _ => true,
    }
}

/// Copy the live credential files into an account's snapshot. Stale glob
/// matches in the snapshot are dropped so it always mirrors live exactly;
/// a live `File` entry that is missing keeps its previous snapshot (warn).
pub fn sync_back(dirs: &Dirs, id: ProviderId, name: &str) -> Result<()> {
    let files = store::files_dir(dirs, id, name);
    for spec in cred_paths(id) {
        let live = resolve(&dirs.home, spec);
        if let CredPath::Glob { .. } = spec {
            for stale in resolve(&files, spec) {
                if !live.contains(&stale) {
                    let _ = std::fs::remove_file(files.join(&stale));
                }
            }
        }
        if live.is_empty() {
            if !resolve(&files, spec).is_empty() {
                eprintln!(
                    "aciddog-subman: warning: live {id} credentials missing; keeping the stored snapshot for '{name}'"
                );
            }
            continue;
        }
        for rel in live {
            store::copy_file_private(&dirs.home.join(&rel), &files.join(&rel))?;
        }
    }

    // Global pi/omp entries subman wrote for this account refresh
    // independently of the home-native files; a fresher token there wins
    // the snapshot. (Missing meta = mid-import: no owned entries yet.
    // API-key providers have nothing to sync back — keys don't rotate.)
    let home = id.home_harness();
    let Ok(meta) = store::load_meta(dirs, id, name) else {
        return Ok(());
    };
    let state = store::load_state(dirs)?;
    let snapshot = crate::harness::read_snapshot(id, &files).ok().flatten();
    let mut best = snapshot.clone();
    for h in store::effective_harnesses(&meta) {
        if Some(h.as_str()) == home || crate::harness::subtree(id, &h).is_none() {
            continue;
        }
        let owned = state
            .harness_entries
            .get(&h)
            .and_then(|m| m.get(id.name()))
            .map(String::as_str)
            == Some(name);
        if !owned {
            continue;
        }
        if let Ok(Some(t)) = crate::harness::read_token(id, &h, &dirs.home)
            && t.expires_ms.unwrap_or(0)
                > best.as_ref().and_then(|b| b.expires_ms).unwrap_or(i64::MIN)
        {
            best = Some(t);
        }
    }
    if let Some(best) = best
        && snapshot.as_ref() != Some(&best)
    {
        crate::harness::write_snapshot(id, &files, &best)?;
    }
    Ok(())
}

/// Push the (new) active account's token into the global pi/omp stores for
/// every harness it is enabled on. Entries subman did not write (the user's
/// own logins) are never overwritten — warn and skip; ownership is recorded
/// in `state.harness_entries`.
fn fan_out(dirs: &Dirs, id: ProviderId, name: &str, state: &mut store::State) -> Result<()> {
    let home = id.home_harness();
    let meta = store::load_meta(dirs, id, name)?;
    let token = crate::harness::read_snapshot(id, &store::files_dir(dirs, id, name))?;
    let Some(token) = token else {
        return Ok(());
    };
    for h in store::effective_harnesses(&meta) {
        if Some(h.as_str()) == home {
            continue;
        }
        let Some(spec) = crate::harness::subtree(id, &h) else {
            continue;
        };
        // Never conjure a store the harness hasn't created: an absent agent
        // dir means the tool isn't installed/used on this machine.
        if !dirs.home.join(spec.env_dir_rel).exists() {
            continue;
        }
        let owned = state
            .harness_entries
            .get(&h)
            .and_then(|m| m.get(id.name()))
            .is_some();
        let existing = crate::harness::read_token(id, &h, &dirs.home).unwrap_or_else(|e| {
            eprintln!("aciddog-subman: warning: unreadable global {h} entry: {e:#}");
            None
        });
        if existing.is_some() && !owned {
            eprintln!(
                "aciddog-subman: warning: {h} has its own {id} login, which subman did not \
                 write; leaving it alone (log out of {h} to let subman manage it)"
            );
            continue;
        }
        match crate::harness::write_token(id, &h, &dirs.home, &token) {
            Ok(_) => {
                state
                    .harness_entries
                    .entry(h.clone())
                    .or_default()
                    .insert(id.name().to_string(), name.to_string());
            }
            Err(e) => {
                eprintln!("aciddog-subman: warning: could not write the {id} token into {h}: {e:#}")
            }
        }
    }
    Ok(())
}

/// Copy an account's snapshot into the live locations. Per-file atomic
/// (sibling tmp + rename); glob leftovers from the previous account are
/// removed so token files never mix across accounts.
pub fn restore(dirs: &Dirs, id: ProviderId, name: &str) -> Result<()> {
    let files = store::files_dir(dirs, id, name);
    for spec in cred_paths(id) {
        let stored = resolve(&files, spec);
        if stored.is_empty() && spec.required() {
            anyhow::bail!(
                "account '{name}' has no stored {id} credentials; re-login with 'aciddog-subman login {id} --name {name}'"
            );
        }
        if let CredPath::Glob { .. } = spec {
            for leftover in resolve(&dirs.home, spec) {
                if !stored.contains(&leftover) {
                    std::fs::remove_file(dirs.home.join(&leftover)).with_context(|| {
                        format!("failed to remove {}", dirs.home.join(&leftover).display())
                    })?;
                }
            }
        }
        for rel in stored {
            store::copy_file_private(&files.join(&rel), &dirs.home.join(&rel))?;
        }
    }
    Ok(())
}

/// Warn (or, with `strict`, fail) when an aciddog-run session for any of
/// this provider's harnesses is live: it can refresh tokens mid-swap.
pub fn check_live_sessions(dirs: &Dirs, id: ProviderId, strict: bool) -> Result<()> {
    for harness in id.harnesses() {
        let live = live_sessions(&dirs.run_runtime(), harness);
        if live.is_empty() {
            continue;
        }
        let pids: Vec<String> = live.iter().map(|p| p.to_string()).collect();
        let msg = format!(
            "a {harness} session is running (aciddog-run pid {}); it may refresh tokens during the swap",
            pids.join(", ")
        );
        if strict {
            anyhow::bail!("{msg} (--strict)");
        }
        eprintln!("aciddog-subman: warning: {msg}");
    }
    Ok(())
}

/// Pids of live aciddog-run sessions running `harness`, from the runner's
/// session registry (shape: aciddog-run/src/runner/registry.rs).
fn live_sessions(runtime: &Path, harness: &str) -> Vec<u32> {
    #[derive(serde::Deserialize)]
    struct Entry {
        pid: u32,
        harness: String,
    }
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(runtime) else {
        return out;
    };
    for item in entries.flatten() {
        let path = item.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        let Ok(bytes) = std::fs::read(&path) else {
            continue;
        };
        let Ok(entry) = serde_json::from_slice::<Entry>(&bytes) else {
            continue;
        };
        if entry.harness == harness && pid_alive(entry.pid) {
            out.push(entry.pid);
        }
    }
    out
}

fn pid_alive(pid: u32) -> bool {
    let alive = unsafe { libc::kill(pid as libc::pid_t, 0) } == 0;
    alive || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
}

/// Switch the active account for a provider. Idempotent when already active
/// (pure sync-back) — `aciddog-run --subscription` relies on that.
pub fn switch(dirs: &Dirs, id: ProviderId, name: &str, strict: bool) -> Result<()> {
    store::validate_name(name)?;
    let _lock = store::lock(dirs)?;
    if !store::account_exists(dirs, id, name) {
        anyhow::bail!("no account '{name}' for provider {id} (see 'aciddog-subman list {id}')");
    }
    check_live_sessions(dirs, id, strict)?;

    let mut state = store::load_state(dirs)?;
    let active = store::active_name(&state, id).map(str::to_string);

    match &active {
        Some(current) => sync_back(dirs, id, current)?,
        None => {
            if live_required_present(&dirs.home, id) {
                anyhow::bail!(
                    "live {id} credentials exist but are not managed by subman; adopt them first with 'aciddog-subman import {id} <name>'"
                );
            }
        }
    }

    if active.as_deref() != Some(name) {
        restore(dirs, id, name)?;
    }

    state.active.insert(id.name().to_string(), name.to_string());
    if let Err(e) = fan_out(dirs, id, name, &mut state) {
        eprintln!("aciddog-subman: warning: pi/omp fan-out failed: {e:#}");
    }
    store::save_state(dirs, &state)?;
    let mut meta = store::load_meta(dirs, id, name)?;
    meta.last_used_at = store::now_iso();
    store::save_meta(dirs, &meta)?;

    if active.as_deref() == Some(name) {
        println!("{id}/{name} already active (snapshot refreshed)");
    } else {
        println!("switched {id} to '{name}'");
    }
    Ok(())
}

/// Adopt the current live login as a new named account, without touching any
/// live file. Becomes the active account (the live files ARE this account).
pub fn import(dirs: &Dirs, id: ProviderId, name: &str) -> Result<()> {
    store::validate_name(name)?;
    let _lock = store::lock(dirs)?;
    if store::account_exists(dirs, id, name) {
        anyhow::bail!("account '{name}' already exists for provider {id}");
    }
    if cred_paths(id).is_empty() {
        anyhow::bail!(
            "{id} stores no harness credentials to import; add an account with 'aciddog-subman login {id} --api-key <key>'"
        );
    }
    if !live_required_present(&dirs.home, id) {
        let expected = expected_paths(id);
        anyhow::bail!(
            "no live {id} credentials found (expected {expected}); log in with the harness first{}",
            keyring_hint(id)
        );
    }
    sync_back(dirs, id, name)?;
    snapshot_live_identity(dirs, id, name)?;
    let (label, plan) = crate::providers::describe(id, &dirs.home);
    let now = store::now_iso();
    store::save_meta(
        dirs,
        &store::Meta {
            name: name.to_string(),
            provider: id.name().to_string(),
            models: crate::provider::default_models(id)
                .iter()
                .map(|s| s.to_string())
                .collect(),
            harnesses: Vec::new(),
            created_at: now.clone(),
            last_used_at: now,
            label,
            plan,
        },
    )?;
    let mut state = store::load_state(dirs)?;
    state.active.insert(id.name().to_string(), name.to_string());
    store::save_state(dirs, &state)?;
    println!("imported live {id} credentials as '{name}' (now active)");
    Ok(())
}

pub fn expected_paths(id: ProviderId) -> String {
    let parts: Vec<String> = cred_paths(id)
        .iter()
        .map(|s| match s {
            CredPath::File { rel, .. } => format!("~/{rel}"),
            CredPath::Glob { dir, suffix, .. } => format!("~/{dir}/*{suffix}"),
        })
        .collect();
    parts.join(", ")
}

pub fn keyring_hint(id: ProviderId) -> &'static str {
    match id {
        ProviderId::Copilot => {
            "; note: on desktops the copilot CLI keeps its token in the OS keyring, where subman cannot swap it — the file fallback only exists in keyring-less environments"
        }
        _ => "",
    }
}

/// Stash live credential files away (rename to `<path>.subman-stash`) so a
/// login flow starts logged out. Returns the pairs for undo.
pub fn stash_live(dirs: &Dirs, id: ProviderId) -> Result<Vec<(PathBuf, PathBuf)>> {
    let mut pairs = Vec::new();
    for spec in cred_paths(id) {
        for rel in resolve(&dirs.home, spec) {
            let live = dirs.home.join(&rel);
            let stash = stash_path(&live);
            if let Err(e) = std::fs::rename(&live, &stash) {
                // Undo what we already moved before failing.
                unstash(&pairs);
                return Err(e).with_context(|| format!("failed to stash {}", live.display()));
            }
            pairs.push((live, stash));
        }
    }
    Ok(pairs)
}

/// Move stashed files back over whatever the failed login left behind.
pub fn unstash(pairs: &[(PathBuf, PathBuf)]) {
    for (live, stash) in pairs {
        if let Err(e) = std::fs::rename(stash, live) {
            eprintln!(
                "aciddog-subman: error: failed to restore {} from {}: {e}",
                live.display(),
                stash.display()
            );
        }
    }
}

pub fn drop_stash(pairs: &[(PathBuf, PathBuf)]) {
    for (_, stash) in pairs {
        let _ = std::fs::remove_file(stash);
    }
}

fn stash_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".subman-stash");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn dirs(tmp: &tempfile::TempDir) -> Dirs {
        Dirs {
            home: tmp.path().join("home"),
            config: tmp.path().join("config"),
            data: tmp.path().join("data"),
        }
    }

    fn write_live_claude(d: &Dirs, content: &str) {
        let p = d.home.join(".claude/.credentials.json");
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(&p, content).unwrap();
    }

    fn make_account(d: &Dirs, name: &str, content: &str) {
        store::write_private(
            &store::files_dir(d, ProviderId::Claude, name).join(".claude/.credentials.json"),
            content.as_bytes(),
        )
        .unwrap();
        let now = store::now_iso();
        store::save_meta(
            d,
            &store::Meta {
                name: name.into(),
                provider: "claude".into(),
                models: Vec::new(),
                harnesses: Vec::new(),
                created_at: now.clone(),
                last_used_at: now,
                label: None,
                plan: None,
            },
        )
        .unwrap();
    }

    #[test]
    fn switch_swaps_and_syncs_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = dirs(&tmp);
        std::fs::create_dir_all(&d.home).unwrap();

        make_account(&d, "work", "WORK");
        make_account(&d, "play", "PLAY");
        let mut state = store::load_state(&d).unwrap();
        state.active.insert("claude".into(), "work".into());
        store::save_state(&d, &state).unwrap();
        write_live_claude(&d, "WORK-REFRESHED");

        switch(&d, ProviderId::Claude, "play", false).unwrap();

        let live = d.home.join(".claude/.credentials.json");
        assert_eq!(std::fs::read_to_string(&live).unwrap(), "PLAY");
        // 0600 on the restored live file.
        let mode = std::fs::metadata(&live).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        // Refreshed token was synced back into the old account.
        let stored =
            store::files_dir(&d, ProviderId::Claude, "work").join(".claude/.credentials.json");
        assert_eq!(std::fs::read_to_string(stored).unwrap(), "WORK-REFRESHED");
        let state = store::load_state(&d).unwrap();
        assert_eq!(state.active.get("claude").map(String::as_str), Some("play"));
    }

    #[test]
    fn switch_refuses_unmanaged_live_creds() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = dirs(&tmp);
        make_account(&d, "work", "WORK");
        write_live_claude(&d, "UNMANAGED");
        let err = switch(&d, ProviderId::Claude, "work", false).unwrap_err();
        assert!(err.to_string().contains("import"), "{err}");
    }

    #[test]
    fn switch_to_active_is_pure_sync_back() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = dirs(&tmp);
        make_account(&d, "work", "OLD");
        let mut state = store::load_state(&d).unwrap();
        state.active.insert("claude".into(), "work".into());
        store::save_state(&d, &state).unwrap();
        write_live_claude(&d, "NEW");
        switch(&d, ProviderId::Claude, "work", false).unwrap();
        let stored =
            store::files_dir(&d, ProviderId::Claude, "work").join(".claude/.credentials.json");
        assert_eq!(std::fs::read_to_string(stored).unwrap(), "NEW");
        assert_eq!(
            std::fs::read_to_string(d.home.join(".claude/.credentials.json")).unwrap(),
            "NEW"
        );
    }

    /// A copilot config.json body, as the CLI writes it: `//` comment
    /// header, token only when logged in on a keyring-less system.
    fn copilot_config(token: Option<&str>) -> String {
        let tokens = match token {
            Some(t) => format!("\"copilotTokens\": {{\"https://github.com:user\": \"{t}\"}},"),
            None => String::new(),
        };
        format!(
            "// This file is managed automatically.\n{{\n{tokens}\n\"lastLoggedInUser\": {{\"host\": \"https://github.com\", \"login\": \"testuser\"}}\n}}\n"
        )
    }

    #[test]
    fn glob_restore_removes_leftovers() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = dirs(&tmp);
        // Live: old account's token file with a different host hash name.
        let live_old = d.home.join(".copilot/aaaa.tokens.json");
        std::fs::create_dir_all(live_old.parent().unwrap()).unwrap();
        std::fs::write(&live_old, "OLD").unwrap();
        // Snapshot for the target account: config.json + a legacy token
        // file under a different name.
        store::write_private(
            &store::files_dir(&d, ProviderId::Copilot, "w").join(".copilot/config.json"),
            copilot_config(Some("gho_new")).as_bytes(),
        )
        .unwrap();
        store::write_private(
            &store::files_dir(&d, ProviderId::Copilot, "w").join(".copilot/bbbb.tokens.json"),
            b"NEW",
        )
        .unwrap();
        restore(&d, ProviderId::Copilot, "w").unwrap();
        assert!(!live_old.exists());
        assert_eq!(
            std::fs::read_to_string(d.home.join(".copilot/bbbb.tokens.json")).unwrap(),
            "NEW"
        );
    }

    /// Copilot's config.json exists from first launch on; only a non-empty
    /// `copilotTokens` map counts as being logged in.
    #[test]
    fn copilot_presence_needs_a_token_in_the_config() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = dirs(&tmp);
        let config = d.home.join(".copilot/config.json");
        std::fs::create_dir_all(config.parent().unwrap()).unwrap();

        std::fs::write(&config, copilot_config(None)).unwrap();
        assert!(!live_required_present(&d.home, ProviderId::Copilot));
        let err = import(&d, ProviderId::Copilot, "x").unwrap_err();
        assert!(err.to_string().contains("keyring"), "{err}");

        std::fs::write(&config, copilot_config(Some("gho_test"))).unwrap();
        assert!(live_required_present(&d.home, ProviderId::Copilot));
        import(&d, ProviderId::Copilot, "x").unwrap();
        // The GitHub login lands on the account as its label.
        let meta = store::load_meta(&d, ProviderId::Copilot, "x").unwrap();
        assert_eq!(meta.label.as_deref(), Some("testuser"));
    }

    #[test]
    fn import_then_switch_roundtrip() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = dirs(&tmp);
        write_live_claude(&d, "MINE");
        import(&d, ProviderId::Claude, "main").unwrap();
        let state = store::load_state(&d).unwrap();
        assert_eq!(state.active.get("claude").map(String::as_str), Some("main"));
        // Import must not create an account twice.
        assert!(import(&d, ProviderId::Claude, "main").is_err());
        // Live file untouched by import.
        assert_eq!(
            std::fs::read_to_string(d.home.join(".claude/.credentials.json")).unwrap(),
            "MINE"
        );
    }

    /// An isolated session must display the account it runs as: materialize
    /// copies the live state file (which carries the ACTIVE login's
    /// oauthAccount) and patches in the account's own snapshot.
    #[test]
    fn materialized_session_shows_its_own_identity() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = dirs(&tmp);
        // Log in as A, adopt as account "a".
        write_live_claude(&d, "TOKEN-A");
        std::fs::write(
            d.home.join(".claude.json"),
            r#"{"userID":"user-a","oauthAccount":{"emailAddress":"a@example.com"}}"#,
        )
        .unwrap();
        import(&d, ProviderId::Claude, "a").unwrap();
        // Re-login by hand as B, adopt as "b" — now the active login.
        write_live_claude(&d, "TOKEN-B");
        std::fs::write(
            d.home.join(".claude.json"),
            r#"{"userID":"user-b","oauthAccount":{"emailAddress":"b@example.com"}}"#,
        )
        .unwrap();
        import(&d, ProviderId::Claude, "b").unwrap();

        // A session pinned to "a" gets a's token AND a's identity.
        let session = tmp.path().join("session");
        crate::isolate::materialize(&d, ProviderId::Claude, "a", None, &session, false).unwrap();
        assert_eq!(
            std::fs::read_to_string(session.join(".claude/.credentials.json")).unwrap(),
            "TOKEN-A"
        );
        let state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(session.join(".claude/.claude.json")).unwrap())
                .unwrap();
        assert_eq!(state["oauthAccount"]["emailAddress"], "a@example.com");
        assert_eq!(state["userID"], "user-a");
    }

    /// After a mere `switch`, the live state file still describes whoever
    /// last ran `claude /login` — capturing it for the switched account
    /// would poison its identity. Only import/login may snapshot it.
    #[test]
    fn switch_does_not_capture_identity() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = dirs(&tmp);
        write_live_claude(&d, "TOKEN-A");
        std::fs::write(
            d.home.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"a@example.com"}}"#,
        )
        .unwrap();
        import(&d, ProviderId::Claude, "a").unwrap();
        make_account(&d, "b", "TOKEN-B");

        // a → b → a: both sync_backs run while .claude.json is still A's.
        switch(&d, ProviderId::Claude, "b", false).unwrap();
        switch(&d, ProviderId::Claude, "a", false).unwrap();
        assert!(
            !d.data.join("store/claude/b/identity.json").exists(),
            "switch must not snapshot the stale live identity"
        );
    }

    /// Accounts without an identity snapshot get one from the OAuth profile
    /// endpoint at materialize time — the token says who it is.
    #[test]
    fn materialize_heals_identity_from_the_profile_endpoint() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                use std::io::{Read, Write};
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let body = r#"{"account":{"uuid":"acc-b","email":"b@example.com"},"organization":{"uuid":"org-b","name":"B Org","organization_type":"claude_max","rate_limit_tier":"tier"}}"#;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        // Env var is read only after the account's creds parse, so parallel
        // tests (junk creds) never race this.
        unsafe {
            std::env::set_var(
                "ACIDDOG_SUBMAN_CLAUDE_PROFILE_URL",
                format!("http://{addr}"),
            )
        };

        let tmp = tempfile::TempDir::new().unwrap();
        let d = dirs(&tmp);
        std::fs::create_dir_all(&d.home).unwrap();
        std::fs::write(
            d.home.join(".claude.json"),
            r#"{"oauthAccount":{"emailAddress":"active@example.com"}}"#,
        )
        .unwrap();
        make_account(&d, "b", r#"{"claudeAiOauth":{"accessToken":"sk-test-b"}}"#);

        let session = tmp.path().join("session");
        crate::isolate::materialize(&d, ProviderId::Claude, "b", None, &session, false).unwrap();
        unsafe { std::env::remove_var("ACIDDOG_SUBMAN_CLAUDE_PROFILE_URL") };

        let identity: serde_json::Value = serde_json::from_slice(
            &std::fs::read(d.data.join("store/claude/b/identity.json")).unwrap(),
        )
        .unwrap();
        assert_eq!(identity["oauthAccount"]["emailAddress"], "b@example.com");
        let state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(session.join(".claude/.claude.json")).unwrap())
                .unwrap();
        assert_eq!(state["oauthAccount"]["emailAddress"], "b@example.com");
        assert_eq!(state["oauthAccount"]["organizationName"], "B Org");
    }

    #[test]
    fn zai_import_is_refused() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = dirs(&tmp);
        let err = import(&d, ProviderId::Zai, "x").unwrap_err();
        assert!(err.to_string().contains("login"), "{err}");
    }

    #[test]
    fn stash_and_unstash() {
        let tmp = tempfile::TempDir::new().unwrap();
        let d = dirs(&tmp);
        write_live_claude(&d, "LIVE");
        let pairs = stash_live(&d, ProviderId::Claude).unwrap();
        assert!(!d.home.join(".claude/.credentials.json").exists());
        unstash(&pairs);
        assert_eq!(
            std::fs::read_to_string(d.home.join(".claude/.credentials.json")).unwrap(),
            "LIVE"
        );
    }
}
