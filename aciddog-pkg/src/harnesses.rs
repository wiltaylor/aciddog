//! Lifecycle management for the harness CLIs themselves:
//! `aciddog-pkg harness install|update|list`.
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

pub(crate) fn binary_path(name: &str) -> Option<PathBuf> {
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
    let overrides = config.harness.get(id.name());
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
             harness \"{}\" {{\n    {}_cmd = \"paru -S {}\"\n  }}",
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

pub fn install(
    name: &str,
    config: &Config,
    dirs: &crate::dirs::Dirs,
    dry_run: bool,
    no_discover: bool,
) -> Result<()> {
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
        Some(v) => {
            println!("{} installed: {v}", id.name());
            if !no_discover {
                discover_tools_best_effort(id, dirs, config);
            }
        }
        None => println!(
            "{} installed (binary not on PATH yet — you may need a new shell)",
            id.name()
        ),
    }
    Ok(())
}

/// Post-install/update tool discovery: refreshes the toggleable-tool
/// catalog for the new version. Best-effort — the harness is often not
/// logged in yet (container first boot), and a failed discovery must never
/// fail the install.
fn discover_tools_best_effort(id: HarnessId, dirs: &crate::dirs::Dirs, config: &Config) {
    match crate::tool_discovery::discover(id, dirs, config) {
        Ok(record) => println!("{}: discovered {} tools", id.name(), record.tools.len()),
        Err(e) => eprintln!(
            "aciddog-pkg: warning: {} tool discovery skipped ({e:#}) — run 'aciddog-pkg harness tools --discover {}' after logging in",
            id.name(),
            id.name()
        ),
    }
}

pub fn update(
    names: &[String],
    config: &Config,
    dirs: &crate::dirs::Dirs,
    dry_run: bool,
    no_discover: bool,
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
        match (&before, &after) {
            (Some(b), Some(a)) if b == a => println!("{}: {a} (already current)", id.name()),
            (Some(b), Some(a)) => println!("{}: {b} -> {a}", id.name()),
            (_, Some(a)) => println!("{}: {a}", id.name()),
            _ => {}
        }
        if !no_discover && after.is_some() {
            discover_tools_best_effort(id, dirs, config);
        }
    }
    if !failures.is_empty() {
        bail!("failed to update: {}", failures.join(", "));
    }
    Ok(())
}

/// One row of `harness list`, also the `--json` wire shape consumed by the
/// aciddog-web bridge.
#[derive(Debug, serde::Serialize)]
pub struct HarnessStatus {
    pub harness: &'static str,
    pub detected: bool,
    pub binary: Option<String>,
    pub system_managed: bool,
    pub version: Option<String>,
    /// Tools an agent definition can toggle off for this harness —
    /// runtime-discovered when available, static fallback otherwise.
    pub tools: Vec<crate::tool_discovery::ToolEntry>,
    /// When the tool list was discovered from the live harness; None =
    /// static fallback.
    pub tools_discovered_at: Option<String>,
    /// Per-session system prompt modes supported by Aciddog's built-in
    /// runner adapter. Copilot requires persistent custom-agent files and is
    /// intentionally empty here.
    pub system_prompt_modes: Vec<&'static str>,
}

fn system_prompt_modes(id: HarnessId) -> Vec<&'static str> {
    match id {
        HarnessId::Copilot => vec![],
        _ => vec!["append", "replace"],
    }
}

pub fn statuses(dirs: &crate::dirs::Dirs) -> Vec<HarnessStatus> {
    HarnessId::ALL
        .iter()
        .map(|&id| {
            let bin = binary_path(id.name());
            let (tools, tools_discovered_at) = crate::tool_discovery::effective_tools(dirs, id);
            HarnessStatus {
                harness: id.name(),
                detected: harness_impl(id).detect(&dirs.home),
                system_managed: bin.as_deref().is_some_and(system_managed),
                binary: bin.map(|p| p.display().to_string()),
                version: version_of(id.name()),
                tools,
                tools_discovered_at,
                system_prompt_modes: system_prompt_modes(id),
            }
        })
        .collect()
}

pub fn list(dirs: &crate::dirs::Dirs, json: bool) -> Result<()> {
    let rows = statuses(dirs);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({ "harnesses": rows }))?
        );
        return Ok(());
    }
    println!(
        "{:<10} {:<10} {:<50} VERSION",
        "HARNESS", "DETECTED", "BINARY"
    );
    for row in rows {
        let mut bin = row.binary.unwrap_or_else(|| "-".to_string());
        if row.system_managed {
            bin.push_str(" (system)");
        }
        println!(
            "{:<10} {:<10} {:<50} {}",
            row.harness,
            if row.detected { "yes" } else { "no" },
            bin,
            row.version.unwrap_or_else(|| "-".to_string()),
        );
    }
    Ok(())
}

/// The tool catalog, keyed by harness name — runtime-discovered when a
/// cache record exists, static fallback otherwise. The read path never
/// probes binaries (one small JSON read per harness at most), so it is safe
/// on hot paths (the aciddog-web bridge validates agent-definition saves
/// against it). `--discover` probes the live harnesses first: a single
/// named harness is a hard error on failure; the discover-all sweep warns
/// per harness and fails only when every one failed.
pub fn tools(
    dirs: &crate::dirs::Dirs,
    config: &Config,
    discover: bool,
    harness: Option<&str>,
    json: bool,
) -> Result<()> {
    let mut discovered = serde_json::Map::new();
    if discover {
        let targets: Vec<HarnessId> = match harness {
            Some(name) => vec![parse_harness(name)?],
            None => {
                let detected = detect_all(&dirs.home);
                if detected.is_empty() {
                    bail!("no harnesses detected to discover tools from");
                }
                detected
            }
        };
        let mut failures = 0usize;
        let total = targets.len();
        for id in targets {
            match crate::tool_discovery::discover(id, dirs, config) {
                Ok(record) => {
                    eprintln!(
                        "aciddog-pkg: {}: discovered {} tools",
                        id.name(),
                        record.tools.len()
                    );
                    discovered.insert(
                        id.name().to_string(),
                        serde_json::json!({"ok": true, "count": record.tools.len()}),
                    );
                }
                Err(e) => {
                    failures += 1;
                    eprintln!(
                        "aciddog-pkg: warning: {} tool discovery failed: {e:#}",
                        id.name()
                    );
                    discovered.insert(
                        id.name().to_string(),
                        serde_json::json!({"ok": false, "error": format!("{e:#}")}),
                    );
                }
            }
        }
        if failures == total {
            bail!("tool discovery failed for every targeted harness");
        }
    } else if harness.is_some() {
        bail!("a harness argument only applies with --discover");
    }

    if json {
        let map: serde_json::Map<String, serde_json::Value> = HarnessId::ALL
            .iter()
            .map(|&id| {
                let (tools, _) = crate::tool_discovery::effective_tools(dirs, id);
                (
                    id.name().to_string(),
                    serde_json::to_value(tools).unwrap_or_default(),
                )
            })
            .collect();
        let mut body = serde_json::json!({ "tools": map });
        if discover {
            body["discovered"] = serde_json::Value::Object(discovered);
        }
        println!("{}", serde_json::to_string_pretty(&body)?);
        return Ok(());
    }
    for id in HarnessId::ALL {
        let (tools, discovered_at) = crate::tool_discovery::effective_tools(dirs, id);
        println!(
            "{}{}: {}",
            id.name(),
            discovered_at
                .map(|at| format!(" (discovered {at})"))
                .unwrap_or_default(),
            tools
                .iter()
                .map(|t| t.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    Ok(())
}

/// First line of `<bin> --version`, trimmed.
pub(crate) fn version_of(bin: &str) -> Option<String> {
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
        c.harness.insert(name.to_string(), overrides);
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

    #[test]
    fn system_prompt_modes_match_runner_support() {
        for id in HarnessId::ALL {
            let modes = system_prompt_modes(id);
            if id == HarnessId::Copilot {
                assert!(modes.is_empty());
            } else {
                assert_eq!(modes, ["append", "replace"]);
            }
        }
    }
}
