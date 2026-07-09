//! Lifecycle management for the harness CLIs themselves:
//! `aicore harness install|update|list`.
//!
//! Each harness has a built-in install/update command (upstream installer or
//! npm); `harness "<name>" { install_cmd = "…" / update_cmd = "…" }` in
//! config.wcl overrides it — the right tool when a harness came from a
//! system package manager.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

use crate::config::Config;
use crate::pkg::capability::HarnessId;
use crate::pkg::harness::{detect_all, harness_impl};

struct Defaults {
    install: &'static str,
    update: &'static str,
}

/// Built-in commands, verified against the upstream install docs as of
/// mid-2026. Config overrides always win.
fn defaults(id: HarnessId) -> Defaults {
    match id {
        HarnessId::Claude => Defaults {
            install: "curl -fsSL https://claude.ai/install.sh | bash",
            update: "claude update",
        },
        HarnessId::Codex => Defaults {
            install: "npm install -g @openai/codex@latest",
            update: "npm install -g @openai/codex@latest",
        },
        HarnessId::Copilot => Defaults {
            install: "npm install -g @github/copilot@latest",
            update: "npm install -g @github/copilot@latest",
        },
        HarnessId::Opencode => Defaults {
            install: "curl -fsSL https://opencode.ai/install | bash",
            update: "opencode upgrade",
        },
        HarnessId::Pi => Defaults {
            install: "npm install -g @earendil-works/pi-coding-agent@latest",
            update: "npm install -g @earendil-works/pi-coding-agent@latest",
        },
        HarnessId::Omp => Defaults {
            install: "npm install -g @oh-my-pi/pi-coding-agent@latest",
            update: "npm install -g @oh-my-pi/pi-coding-agent@latest",
        },
    }
}

fn parse_harness(name: &str) -> Result<HarnessId> {
    HarnessId::parse(name).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown harness '{name}' (expected one of: {})",
            HarnessId::ALL.map(|h| h.name()).join(", ")
        )
    })
}

fn binary_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// A binary under /usr or /opt belongs to a system package manager —
/// upstream installers/npm would fight it (or silently shadow it).
fn system_managed(bin: &Path) -> bool {
    bin.starts_with("/usr") || bin.starts_with("/opt")
}

fn resolve_command(id: HarnessId, config: &Config, install: bool) -> Result<(String, bool)> {
    let overrides = config.runner.harness.get(id.name());
    let configured = if install {
        overrides.and_then(|o| o.install_cmd.clone())
    } else {
        overrides.and_then(|o| o.update_cmd.clone())
    };
    if let Some(cmd) = configured {
        return Ok((cmd, true));
    }

    // Guard against clobbering a system-package-manager install.
    if let Some(bin) = binary_path(id.name())
        && system_managed(&bin)
    {
        bail!(
            "{} is system-managed ({}) — updating it here would conflict with your \
             package manager.\nSet an override in config.wcl instead, e.g.:\n\n  \
             runner {{\n    harness \"{}\" {{\n      {}_cmd = \"paru -S {}\"\n    }}\n  }}",
            id.name(),
            bin.display(),
            id.name(),
            if install { "install" } else { "update" },
            id.name(),
        );
    }

    let d = defaults(id);
    Ok((
        (if install { d.install } else { d.update }).to_string(),
        false,
    ))
}

fn run_shell(cmd: &str) -> Result<()> {
    let status = Command::new("sh")
        .arg("-c")
        .arg(cmd)
        .status()
        .with_context(|| format!("failed to run: {cmd}"))?;
    if !status.success() {
        bail!("command failed with {status}: {cmd}");
    }
    Ok(())
}

pub fn install(name: &str, config: &Config, dry_run: bool) -> Result<()> {
    let id = parse_harness(name)?;
    let (cmd, from_config) = resolve_command(id, config, true)?;
    println!(
        "installing {} via{}: {cmd}",
        id.name(),
        if from_config {
            " (config override)"
        } else {
            ""
        }
    );
    if dry_run {
        return Ok(());
    }
    run_shell(&cmd)?;
    match version_of(id.name()) {
        Some(v) => println!("{} installed: {v}", id.name()),
        None => println!(
            "{} installed (binary not on PATH yet — you may need a new shell)",
            id.name()
        ),
    }
    Ok(())
}

pub fn update(
    names: &[String],
    config: &Config,
    dirs: &crate::dirs::Dirs,
    dry_run: bool,
) -> Result<()> {
    let ids: Vec<HarnessId> = if names.is_empty() {
        let detected = detect_all(&dirs.home);
        if detected.is_empty() {
            bail!("no harnesses detected to update");
        }
        detected
    } else {
        names
            .iter()
            .map(|n| parse_harness(n))
            .collect::<Result<_>>()?
    };

    let mut failures = Vec::new();
    for id in ids {
        let before = version_of(id.name());
        let (cmd, from_config) = match resolve_command(id, config, false) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("skipping {}: {e:#}", id.name());
                failures.push(id.name());
                continue;
            }
        };
        println!(
            "updating {} via{}: {cmd}",
            id.name(),
            if from_config {
                " (config override)"
            } else {
                ""
            }
        );
        if dry_run {
            continue;
        }
        if let Err(e) = run_shell(&cmd) {
            eprintln!("update failed for {}: {e:#}", id.name());
            failures.push(id.name());
            continue;
        }
        let after = version_of(id.name());
        match (before, after) {
            (Some(b), Some(a)) if b == a => println!("{}: {a} (already current)", id.name()),
            (Some(b), Some(a)) => println!("{}: {b} -> {a}", id.name()),
            (_, Some(a)) => println!("{}: {a}", id.name()),
            _ => {}
        }
    }
    if !failures.is_empty() {
        bail!("failed to update: {}", failures.join(", "));
    }
    Ok(())
}

pub fn list(dirs: &crate::dirs::Dirs) -> Result<()> {
    println!(
        "{:<10} {:<10} {:<50} VERSION",
        "HARNESS", "DETECTED", "BINARY"
    );
    for id in HarnessId::ALL {
        let detected = harness_impl(id).detect(&dirs.home);
        let bin = binary_path(id.name());
        let managed = bin.as_deref().is_some_and(system_managed);
        println!(
            "{:<10} {:<10} {:<50} {}",
            id.name(),
            if detected { "yes" } else { "no" },
            bin.as_ref()
                .map(|p| {
                    let mut s = p.display().to_string();
                    if managed {
                        s.push_str(" (system)");
                    }
                    s
                })
                .unwrap_or_else(|| "-".to_string()),
            version_of(id.name()).unwrap_or_else(|| "-".to_string()),
        );
    }
    Ok(())
}

/// First line of `<bin> --version`, trimmed.
fn version_of(bin: &str) -> Option<String> {
    let out = Command::new(bin).arg("--version").output().ok()?;
    if !out.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&out.stdout);
    let line = line.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::HarnessOverrides;

    fn config_with(name: &str, overrides: HarnessOverrides) -> Config {
        let mut c = Config::default();
        c.runner.harness.insert(name.to_string(), overrides);
        c
    }

    #[test]
    fn config_override_wins() {
        let cfg = config_with(
            "opencode",
            HarnessOverrides {
                update_cmd: Some("paru -S opencode".to_string()),
                ..Default::default()
            },
        );
        let (cmd, from_config) = resolve_command(HarnessId::Opencode, &cfg, false).unwrap();
        assert_eq!(cmd, "paru -S opencode");
        assert!(from_config);
    }

    #[test]
    fn defaults_cover_all_harnesses() {
        for id in HarnessId::ALL {
            let d = defaults(id);
            assert!(!d.install.is_empty());
            assert!(!d.update.is_empty());
        }
    }

    #[test]
    fn unknown_harness_rejected() {
        assert!(parse_harness("vim").is_err());
    }
}
