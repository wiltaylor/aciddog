//! Freshest-token-wins fan-out across a shared credential workspace.
//!
//! `sync <provider> <name> --dir <ws> [--from <harness>]` reads the
//! provider's OAuth token from every harness subtree in the workspace plus
//! the account snapshot, picks the freshest (highest expiry — OAuth refresh
//! rotates the refresh token, so the newest one is the only one guaranteed
//! to keep working), and rewrites everything stale: sibling subtrees, the
//! snapshot, and — when the account is globally active — the live home
//! copies and the pi/omp global entries subman owns.
//!
//! aciddog-run invokes this from its credential file watcher on every
//! observed change and on session exit. Idempotence is the loop breaker:
//! adapters only write when content differs, so a sync triggered by a
//! sync's own writes finds nothing stale and stops the cascade.

use std::os::fd::AsRawFd;
use std::path::Path;

use anyhow::{Context, Result};

use crate::dirs::{Dirs, ensure_private_dir};
use crate::harness::{self, Token};
use crate::provider::ProviderId;
use crate::store;

/// The runner's workspace marker (shape: aciddog-run/src/runner/creds.rs).
const RUN_MARKER: &str = ".aciddog-session.json";

pub fn sync(
    dirs: &Dirs,
    id: ProviderId,
    name: &str,
    ws: &Path,
    from: Option<&str>,
    locked: bool,
) -> Result<()> {
    store::validate_name(name)?;

    // Lock order matters: the runner holds its creds-root flock while
    // shelling out to subman (which then takes the store flock), so
    // creds-root → store is the established nesting. Taking the creds lock
    // first also closes the delete race — a workspace being removed by
    // `CredSession::finish`/sweep cannot vanish under us mid-write. When
    // the CALLER is the runner's exit/rebuild path it already holds that
    // flock (not reentrant across processes) and passes --locked.
    let _creds_lock = if locked {
        None
    } else {
        Some(lock_creds_root(dirs)?)
    };
    let _store_lock = store::lock(dirs)?;

    if !ws.join(RUN_MARKER).exists() {
        println!("workspace {} is gone; nothing to sync", ws.display());
        return Ok(());
    }
    let meta = store::load_meta(dirs, id, name)?;
    anyhow::ensure!(!id.harnesses().is_empty(), "{id} has no harness CLIs");
    // None = the snapshot itself is the source of truth (zai's API key).
    let home = id.home_harness();

    // Candidates: every enabled harness whose subtree exists, plus the
    // snapshot.
    let files = store::files_dir(dirs, id, name);
    let mut candidates: Vec<(String, std::path::PathBuf, Option<Token>)> = Vec::new();
    for h in store::effective_harnesses(&meta) {
        if harness::subtree(id, &h).is_none() {
            continue;
        }
        let root = ws.join(&h);
        if !root.exists() {
            continue;
        }
        let token = harness::read_token(id, &h, &root).unwrap_or_else(|e| {
            eprintln!("aciddog-subman: warning: unreadable {h} credentials in workspace: {e:#}");
            None
        });
        candidates.push((h, root, token));
    }
    let snapshot = harness::read_snapshot(id, &files).unwrap_or_else(|e| {
        eprintln!("aciddog-subman: warning: unreadable snapshot for {id}/{name}: {e:#}");
        None
    });

    // Freshest wins; ties prefer --from (the harness whose write triggered
    // this sync), then the home harness, then the snapshot's ordering.
    let mut freshest: Option<&Token> = None;
    let mut freshest_rank = i64::MIN;
    let rank_of = |h: Option<&str>, t: &Token| -> i64 {
        // Two-level key packed into one comparison: expiry dominates,
        // source preference breaks ties.
        let pref = match h {
            Some(x) if from == Some(x) => 2,
            Some(x) if Some(x) == home => 1,
            _ => 0,
        };
        t.expires_ms.unwrap_or(0) * 4 + pref
    };
    for (h, _, token) in &candidates {
        if let Some(t) = token {
            let r = rank_of(Some(h), t);
            if r > freshest_rank {
                freshest_rank = r;
                freshest = Some(t);
            }
        }
    }
    if let Some(t) = &snapshot {
        let r = rank_of(None, t);
        if r > freshest_rank {
            freshest = Some(t);
        }
    }
    let Some(freshest) = freshest.cloned() else {
        println!(
            "no {id} credentials found in {}; nothing to sync",
            ws.display()
        );
        return Ok(());
    };

    let mut wrote = 0usize;
    for (h, root, _) in &candidates {
        match harness::write_token(id, h, root, &freshest) {
            Ok(true) => wrote += 1,
            Ok(false) => {}
            Err(e) => eprintln!("aciddog-subman: warning: failed to sync {h} subtree: {e:#}"),
        }
    }
    match harness::write_snapshot(id, &files, &freshest) {
        Ok(true) => wrote += 1,
        Ok(false) => {}
        Err(e) => eprintln!("aciddog-subman: warning: failed to sync the snapshot: {e:#}"),
    }

    // The globally active account also keeps the live home copies current,
    // so a later `switch` sync-back can't resurrect a stale token.
    let state = store::load_state(dirs)?;
    if store::active_name(&state, id) == Some(name) {
        if let Some(home) = home {
            match harness::write_token(id, home, &dirs.home, &freshest) {
                Ok(true) => wrote += 1,
                Ok(false) => {}
                Err(e) => {
                    eprintln!("aciddog-subman: warning: failed to sync live {home} creds: {e:#}")
                }
            }
        }
        for h in store::effective_harnesses(&meta) {
            if Some(h.as_str()) == home || harness::subtree(id, &h).is_none() {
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
            match harness::write_token(id, &h, &dirs.home, &freshest) {
                Ok(true) => wrote += 1,
                Ok(false) => {}
                Err(e) => {
                    eprintln!("aciddog-subman: warning: failed to sync global {h} entry: {e:#}")
                }
            }
        }
    }

    println!(
        "synced {id}/{name}: {wrote} target{} updated",
        if wrote == 1 { "" } else { "s" }
    );
    Ok(())
}

struct CredsLock(std::fs::File);

impl Drop for CredsLock {
    fn drop(&mut self) {
        let _ = unsafe { libc::flock(self.0.as_raw_fd(), libc::LOCK_UN) };
    }
}

/// The runner's creds-root flock, `<run-runtime>/creds/.lock` (shape:
/// aciddog-run/src/runner/creds.rs).
fn lock_creds_root(dirs: &Dirs) -> Result<CredsLock> {
    let root = dirs.run_runtime().join("creds");
    ensure_private_dir(&root)
        .with_context(|| format!("failed to create credentials root {}", root.display()))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(root.join(".lock"))?;
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error())
            .context("failed to lock credential workspaces");
    }
    Ok(CredsLock(file))
}
