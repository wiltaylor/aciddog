//! The `aciddog-run script` CLI: run automation against a live session, type-check
//! scripts, and emit interface files for editor support.

use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow};
use wscript::Vm;

use crate::dirs::Dirs;
use crate::runner::registry;

use super::host::{LateHost, RpcHost};
use super::{automation_context, call_entry, handler_context, loader, modules};

/// Run an automation script against a live session over its socket. The
/// script's entry point is `main()` (or `automate()` for handler-shaped
/// scripts), returning `unit` or `Result[unit, string]`.
pub fn run(dirs: &Dirs, session: Option<u32>, file: &Path) -> Result<i32> {
    let source = std::fs::read_to_string(file)
        .with_context(|| format!("failed to read {}", file.display()))?;
    let entry = registry::pick(dirs, session)?;

    let host = LateHost::bound(Arc::new(RpcHost::new(entry.socket.clone().into())));
    let ctx = automation_context(&host);
    let unit = ctx.compile(&source).map_err(|e| {
        anyhow!(
            "{}",
            loader::render_error(&file.display().to_string(), &source, e)
        )
    })?;

    let name = if unit.exports.contains_key("main") {
        "main"
    } else {
        "automate"
    };
    // This is a CLI thread, not the session's runtime: blocking waits are
    // the whole point, and print/println go to the terminal.
    modules::allow_blocking();
    let mut vm = Vm::new(&ctx);
    match call_entry(&mut vm, &unit, name) {
        Ok(()) => Ok(0),
        Err(msg) => {
            eprintln!("aciddog-run: script error: {msg}");
            Ok(1)
        }
    }
}

/// Type-check a script against the aciddog-run API without running it.
pub fn check(file: &Path, handler: bool) -> Result<i32> {
    let source = std::fs::read_to_string(file)
        .with_context(|| format!("failed to read {}", file.display()))?;
    let host = LateHost::new();
    let ctx = if handler {
        handler_context(&host)
    } else {
        automation_context(&host)
    };
    match ctx.compile_verbose(&source) {
        Ok((unit, warnings)) => {
            for w in &warnings {
                println!("warning: [{}] {}", w.code, w.message);
            }
            if handler && !unit.exports.contains_key("prepare_launch") {
                println!(
                    "warning: handler defines no `prepare_launch` — it will be rejected at launch"
                );
            }
            println!("{}: ok", file.display());
            Ok(0)
        }
        Err(diags) => {
            eprintln!(
                "{}",
                loader::render_error(
                    &file.display().to_string(),
                    &source,
                    wscript::Error::Compile(diags)
                )
            );
            Ok(1)
        }
    }
}

/// The interface text for the handler API (superset of the automation API).
pub fn interface_text() -> String {
    handler_context(&LateHost::new()).interface_text()
}

/// Write `aciddog-run.wscripti` (+ a `wscript.toml` if absent) into a directory so
/// `wscript check` / the LSP can typecheck handler and automation scripts.
pub fn write_interface(out_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(out_dir)?;
    let iface = out_dir.join("aciddog-run.wscripti");
    std::fs::write(&iface, interface_text())
        .with_context(|| format!("failed to write {}", iface.display()))?;
    println!("wrote {}", iface.display());

    let manifest = out_dir.join("wscript.toml");
    if !manifest.exists() {
        std::fs::write(&manifest, "interfaces = [\"aciddog-run.wscripti\"]\n")?;
        println!("wrote {}", manifest.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    /// The committed interface file must match the registered host API.
    #[test]
    fn committed_interface_is_fresh() {
        let committed = include_str!("../../../assets/handlers/aciddog-run.wscripti");
        assert_eq!(
            committed,
            super::interface_text(),
            "assets/handlers/aciddog-run.wscripti is stale — regenerate with \
             `aciddog-run script interface --out assets/handlers/`"
        );
    }
}
