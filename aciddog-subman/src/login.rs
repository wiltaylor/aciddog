//! `login` orchestration: stash live credentials so the harness starts
//! logged out, run its interactive login flow, then archive the fresh
//! credentials as a new (or re-authenticated) account.

use std::io::Read;

use anyhow::{Context, Result};

use crate::config::Config;
use crate::dirs::Dirs;
use crate::provider::{LoginFlow, ProviderId, login_flow};
use crate::store;
use crate::swap;

pub fn login(
    dirs: &Dirs,
    config: &Config,
    id: ProviderId,
    name: Option<String>,
    api_key: Option<String>,
    no_discover: bool,
) -> Result<()> {
    let name = name.unwrap_or_else(|| "default".to_string());
    store::validate_name(&name)?;

    let overrides = config.overrides(id.name());
    let flow = login_flow(id);

    match flow {
        LoginFlow::ApiKey => login_api_key(dirs, id, &name, api_key),
        LoginFlow::Command { bin, args, note } => {
            if api_key.is_some() {
                anyhow::bail!("--api-key only applies to providers without a harness login (zai)");
            }
            let (bin, args): (String, Vec<String>) = match &overrides.login_cmd {
                Some(cmd) => {
                    let mut parts = cmd.split_whitespace().map(str::to_string);
                    let bin = parts.next().context("empty login_cmd in config")?;
                    (bin, parts.collect())
                }
                None => (
                    bin.to_string(),
                    args.iter().map(|s| s.to_string()).collect(),
                ),
            };
            login_command(dirs, id, &name, &bin, &args, note)?;
            // Best-effort model discovery on the fresh login. Runs after
            // login_command so its store lock has been released —
            // run_discovery must stay lock-free (the headless session
            // shells `subman materialize/collect`, which take the flock).
            // Never fails the login.
            if !no_discover {
                eprintln!(
                    "aciddog-subman: discovering models… (spawns a headless {id} session; takes up to a minute)"
                );
                match crate::ops::run_discovery(dirs, id, &name) {
                    Ok(models) => {
                        crate::ops::apply_discovered(dirs, id, &name, models.clone())?;
                        println!("{} {} models: {}", id, name, models.join(", "));
                    }
                    Err(e) => eprintln!(
                        "aciddog-subman: warning: model discovery failed: {e:#}\n  retry later with: aciddog-subman models {id} {name} --discover"
                    ),
                }
            }
            Ok(())
        }
    }
}

/// Re-login keeps an account's edited model list; new accounts start from
/// the provider defaults.
fn seeded_models(existing: Option<&store::Meta>, id: ProviderId) -> Vec<String> {
    existing
        .filter(|m| !m.models.is_empty())
        .map(|m| m.models.clone())
        .unwrap_or_else(|| {
            crate::provider::default_models(id)
                .iter()
                .map(|s| s.to_string())
                .collect()
        })
}

fn login_api_key(dirs: &Dirs, id: ProviderId, name: &str, api_key: Option<String>) -> Result<()> {
    let key = match api_key.as_deref() {
        Some("-") => {
            let mut buf = String::new();
            std::io::stdin()
                .read_to_string(&mut buf)
                .context("failed to read API key from stdin")?;
            buf.trim().to_string()
        }
        Some(k) => k.trim().to_string(),
        None => prompt_secret(&format!("{id} API key: "))?,
    };
    if key.is_empty() {
        anyhow::bail!("empty API key");
    }

    let _lock = store::lock(dirs)?;
    let existing = store::load_meta(dirs, id, name).ok();
    store::write_private(
        &store::files_dir(dirs, id, name).join("apikey"),
        key.as_bytes(),
    )?;
    let now = store::now_iso();
    store::save_meta(
        dirs,
        &store::Meta {
            name: name.to_string(),
            provider: id.name().to_string(),
            models: seeded_models(existing.as_ref(), id),
            harnesses: existing
                .as_ref()
                .map(|m| m.harnesses.clone())
                .unwrap_or_default(),
            created_at: existing
                .map(|m| m.created_at)
                .unwrap_or_else(|| now.clone()),
            last_used_at: now,
            label: None,
            plan: None,
        },
    )?;
    let mut state = store::load_state(dirs)?;
    state.active.insert(id.name().to_string(), name.to_string());
    store::save_state(dirs, &state)?;
    println!("stored {id} API key as '{name}' (now active)");
    Ok(())
}

fn login_command(
    dirs: &Dirs,
    id: ProviderId,
    name: &str,
    bin: &str,
    args: &[String],
    note: &str,
) -> Result<()> {
    // Held for the whole interactive flow: concurrent mutations would race
    // the stash. Reads (list/usage) don't take the lock.
    let _lock = store::lock(dirs)?;
    swap::check_live_sessions(dirs, id, false)?;

    let mut state = store::load_state(dirs)?;
    let active = store::active_name(&state, id).map(str::to_string);
    match &active {
        Some(current) => swap::sync_back(dirs, id, current)?,
        None => {
            if swap::live_required_present(&dirs.home, id) {
                anyhow::bail!(
                    "live {id} credentials exist but are not managed by subman; adopt them first with 'aciddog-subman import {id} <name>'"
                );
            }
        }
    }

    let stash = swap::stash_live(dirs, id)?;
    eprintln!("aciddog-subman: starting {bin} — {note}");
    let status = std::process::Command::new(bin)
        .args(args)
        .status()
        .with_context(|| format!("failed to start '{bin}' (is it installed?)"));

    let ok = match status {
        Ok(s) if s.success() => true,
        Ok(s) => {
            eprintln!("aciddog-subman: '{bin}' exited with {s}");
            false
        }
        Err(e) => {
            swap::unstash(&stash);
            return Err(e);
        }
    };

    if !ok || !swap::live_required_present(&dirs.home, id) {
        swap::unstash(&stash);
        if ok {
            anyhow::bail!(
                "login finished but no credentials appeared (expected {}){}; previous credentials restored",
                swap::expected_paths(id),
                swap::keyring_hint(id)
            );
        }
        anyhow::bail!("login failed; previous credentials restored");
    }

    // Archive the fresh login. Clear any prior snapshot for this name so a
    // re-login fully replaces it.
    let files = store::files_dir(dirs, id, name);
    let existing = store::load_meta(dirs, id, name).ok();
    if files.exists() {
        std::fs::remove_dir_all(&files)
            .with_context(|| format!("failed to clear {}", files.display()))?;
    }
    swap::sync_back(dirs, id, name)?;
    swap::snapshot_live_identity(dirs, id, name)?;
    let (label, plan) = crate::providers::describe(id, &dirs.home);
    let now = store::now_iso();
    store::save_meta(
        dirs,
        &store::Meta {
            name: name.to_string(),
            provider: id.name().to_string(),
            models: seeded_models(existing.as_ref(), id),
            harnesses: existing
                .as_ref()
                .map(|m| m.harnesses.clone())
                .unwrap_or_default(),
            created_at: existing
                .map(|m| m.created_at)
                .unwrap_or_else(|| now.clone()),
            last_used_at: now,
            label,
            plan,
        },
    )?;
    state.active.insert(id.name().to_string(), name.to_string());
    store::save_state(dirs, &state)?;
    swap::drop_stash(&stash);
    println!("logged in to {id} as '{name}' (now active)");
    Ok(())
}

/// Prompt on stderr and read a line from stdin with terminal echo disabled
/// (when stdin is a tty).
fn prompt_secret(prompt: &str) -> Result<String> {
    use std::io::{BufRead, Write};
    eprint!("{prompt}");
    std::io::stderr().flush().ok();

    let is_tty = unsafe { libc::isatty(libc::STDIN_FILENO) } == 1;
    let mut orig: Option<libc::termios> = None;
    if is_tty {
        let mut term: libc::termios = unsafe { std::mem::zeroed() };
        if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut term) } == 0 {
            orig = Some(term);
            term.c_lflag &= !libc::ECHO;
            unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &term) };
        }
    }
    let mut line = String::new();
    let res = std::io::stdin().lock().read_line(&mut line);
    if let Some(orig) = orig {
        unsafe { libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, &orig) };
        eprintln!();
    }
    res.context("failed to read API key")?;
    Ok(line.trim().to_string())
}
