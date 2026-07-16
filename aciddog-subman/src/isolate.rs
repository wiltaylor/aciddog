//! Credential-workspace isolation. `materialize` builds a private config dir
//! for an account — a symlink farm over the real config dir
//! (settings, plugins, sessions, …) plus real 0600 copies of the account's
//! credential files — and prints the env var that points the harness at it.
//! `collect` copies refreshed credentials back into the snapshot on session
//! exit (and into the live home copy when the account is the globally
//! active one, so a later `switch` sync-back can't clobber newer tokens).
//!
//! The global active pointer is untouched: any number of sessions can run
//! any mix of accounts concurrently. Callers may share one materialized
//! workspace between same-account sessions so token refreshes are immediate;
//! collects serialize on the store flock.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, bail};

use crate::dirs::{Dirs, ensure_private_dir};
use crate::provider::{ProviderId, cred_paths, isolation, overlay_merge_files};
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
    //
    // When the account has a per-subscription package overlay (deployed by
    // `aciddog-pkg --scope sub` into a fake $HOME — layout contract in
    // aciddog-pkg's ops.rs), the farm is the UNION of both trees: overlay
    // entries win over global ones, and the files in overlay_merge_files()
    // are merged (global first, overlay on top) into real session-local
    // copies. Note the copies mean a harness's own mid-session writes to
    // those files no longer reach the global config — acceptable, and only
    // for pairs that actually have sub packages.
    let real_cfg = dirs.home.join(spec.config_rel);
    let session_cfg = dir.join(spec.config_rel);
    ensure_private_dir(&session_cfg)?;
    let overlay_home = id.harness().map(|h| dirs.pkg_overlay_dir(h, name));
    let overlay_cfg = overlay_home
        .as_ref()
        .map(|p| p.join(spec.config_rel))
        .filter(|p| p.is_dir());
    let excluded = |rel: &str, entry_name: &str, top: bool| -> bool {
        cred_rels.iter().any(|c| c == rel)
            || entry_name.ends_with(".subman-stash")
            || entry_name.ends_with(".subman-tmp")
            || (top && id == ProviderId::Claude && entry_name == CLAUDE_STATE_FILE)
    };
    match &overlay_cfg {
        Some(overlay) => {
            let merges: BTreeMap<String, aciddog_merge::Fmt> = overlay_merge_files(id)
                .iter()
                .map(|(rel, fmt)| (format!("{}/{}", spec.config_rel, rel), *fmt))
                .collect();
            union_farm(
                &real_cfg,
                overlay,
                &session_cfg,
                spec.config_rel,
                true,
                &excluded,
                &merges,
            )?;
        }
        None => {
            if let Ok(entries) = std::fs::read_dir(&real_cfg) {
                for item in entries.flatten() {
                    let Some(entry_name) = item.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    let rel = format!("{}/{}", spec.config_rel, entry_name);
                    if excluded(&rel, &entry_name, true) {
                        continue;
                    }
                    std::os::unix::fs::symlink(item.path(), session_cfg.join(&entry_name))
                        .with_context(|| format!("failed to link {rel}"))?;
                }
            }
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
        let target = session_cfg.join(CLAUDE_STATE_FILE);
        let source = [
            real_cfg.join(CLAUDE_STATE_FILE),
            dirs.home.join(CLAUDE_STATE_FILE),
        ]
        .into_iter()
        .find(|p| p.is_file());
        if let Some(source) = source {
            store::copy_file_private(&source, &target)?;
            heal_claude_identity(dirs, name);
            patch_claude_identity(dirs, name, &target)?;
        }
        // Per-subscription state fragment (sub-scope MCP servers land here):
        // the overlay's fake-home-root .claude.json merges on top of the
        // session copy — overlay leaves win, global servers survive as
        // siblings, and the patched identity keys are untouched (packages
        // never write them).
        if let Some(overlay_home) = &overlay_home {
            let frag_path = overlay_home.join(CLAUDE_STATE_FILE);
            if frag_path.is_file() {
                let raw = std::fs::read_to_string(&frag_path)
                    .with_context(|| format!("failed to read {}", frag_path.display()))?;
                let fragment = aciddog_merge::parse_to_value(aciddog_merge::Fmt::Json, &raw)
                    .with_context(|| format!("bad overlay fragment {}", frag_path.display()))?;
                let current = std::fs::read_to_string(&target).ok();
                let merged = aciddog_merge::merge_settings(
                    aciddog_merge::Fmt::Json,
                    current.as_deref(),
                    &fragment,
                    &[],
                    true,
                )?;
                store::write_private(&target, merged.content.as_bytes())?;
            }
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

/// Build one level of the union farm: every name present in either tree is
/// linked into the session — overlay wins on conflicts, shared directories
/// become real dirs that recurse, and merge-designated settings files get a
/// real merged copy (a symlink would leak session writes into the overlay or
/// the global file).
fn union_farm(
    real: &Path,
    overlay: &Path,
    session: &Path,
    rel: &str,
    top: bool,
    excluded: &dyn Fn(&str, &str, bool) -> bool,
    merges: &BTreeMap<String, aciddog_merge::Fmt>,
) -> Result<()> {
    let mut names: BTreeSet<String> = BTreeSet::new();
    for d in [real, overlay] {
        if let Ok(entries) = std::fs::read_dir(d) {
            for item in entries.flatten() {
                if let Some(n) = item.file_name().to_str() {
                    names.insert(n.to_string());
                }
            }
        }
    }
    for name in names {
        let child_rel = format!("{rel}/{name}");
        if excluded(&child_rel, &name, top) {
            continue;
        }
        let r = real.join(&name);
        let o = overlay.join(&name);
        let target = session.join(&name);

        if let Some(fmt) = merges.get(&child_rel) {
            let current = match std::fs::read_to_string(&r) {
                Ok(s) => Some(s),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e).context(format!("failed to read {}", r.display())),
            };
            let fragment = match std::fs::read_to_string(&o) {
                Ok(s) => aciddog_merge::parse_to_value(*fmt, &s)
                    .with_context(|| format!("bad overlay fragment {}", o.display()))?,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => serde_json::json!({}),
                Err(e) => return Err(e).context(format!("failed to read {}", o.display())),
            };
            let merged =
                aciddog_merge::merge_settings(*fmt, current.as_deref(), &fragment, &[], true)
                    .with_context(|| format!("failed to merge {child_rel}"))?;
            store::write_private(&target, merged.content.as_bytes())?;
            continue;
        }

        match (r.exists(), o.exists()) {
            (true, false) => {
                std::os::unix::fs::symlink(&r, &target)
                    .with_context(|| format!("failed to link {child_rel}"))?;
            }
            (false, true) => {
                std::os::unix::fs::symlink(&o, &target)
                    .with_context(|| format!("failed to link {child_rel}"))?;
            }
            (true, true) if r.is_dir() && o.is_dir() => {
                ensure_private_dir(&target)?;
                union_farm(&r, &o, &target, &child_rel, false, excluded, merges)?;
            }
            (true, true) => {
                if r.is_dir() != o.is_dir() {
                    eprintln!(
                        "aciddog-subman: warning: {child_rel} is a {} globally but a {} in the \
                         package overlay; the overlay wins",
                        if r.is_dir() { "directory" } else { "file" },
                        if o.is_dir() { "directory" } else { "file" },
                    );
                }
                std::os::unix::fs::symlink(&o, &target)
                    .with_context(|| format!("failed to link {child_rel}"))?;
            }
            (false, false) => {}
        }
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
