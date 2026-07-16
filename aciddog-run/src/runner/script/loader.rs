//! Handler script resolution: a user script in `<config>/handlers/` beats
//! the embedded built-in of the same name; anything else falls back to
//! screen heuristics.

use std::path::PathBuf;

use anyhow::{Context, Result};

use crate::dirs::Dirs;
use crate::runner::state::adapter::{HarnessAdapter, HeuristicsOnly};

use super::adapter::ScriptAdapter;

/// Built-in handlers, embedded at build time.
pub const EMBEDDED: &[(&str, &str)] = &[
    (
        "claude",
        include_str!("../../../assets/handlers/claude.wscript"),
    ),
    (
        "codex",
        include_str!("../../../assets/handlers/codex.wscript"),
    ),
    (
        "copilot",
        include_str!("../../../assets/handlers/copilot.wscript"),
    ),
    (
        "opencode",
        include_str!("../../../assets/handlers/opencode.wscript"),
    ),
    ("pi", include_str!("../../../assets/handlers/pi.wscript")),
    ("omp", include_str!("../../../assets/handlers/omp.wscript")),
];

pub fn user_handler_path(dirs: &Dirs, harness: &str) -> PathBuf {
    dirs.config
        .join("handlers")
        .join(format!("{harness}.wscript"))
}

/// Resolve the adapter for a harness: user script → embedded script →
/// heuristics-only fallback.
pub fn adapter_for(harness: &str, dirs: &Dirs) -> Result<Box<dyn HarnessAdapter>> {
    let user = user_handler_path(dirs, harness);
    if user.is_file() {
        let source = std::fs::read_to_string(&user)
            .with_context(|| format!("failed to read {}", user.display()))?;
        let adapter = ScriptAdapter::compile(harness, &source).map_err(|e| {
            anyhow::anyhow!("{}", render_error(&user.display().to_string(), &source, e))
        })?;
        return Ok(Box::new(adapter));
    }
    if let Some((_, source)) = EMBEDDED.iter().find(|(name, _)| *name == harness) {
        // An embedded handler failing to compile is a build bug; unit tests
        // compile all of them.
        let adapter = ScriptAdapter::compile(harness, source).map_err(|e| {
            anyhow::anyhow!(
                "{}",
                render_error(&format!("<built-in {harness}>"), source, e)
            )
        })?;
        return Ok(Box::new(adapter));
    }
    Ok(Box::new(HeuristicsOnly))
}

/// Render a compile/signature error with source positions — handler authors
/// see this when their script is rejected at launch.
pub fn render_error(path: &str, source: &str, err: wscript::Error) -> String {
    match err {
        wscript::Error::Compile(diags) => {
            let mut out = format!("{path}: script failed to compile");
            for d in &diags {
                let (line, col) = line_col(source, d.span.lo as usize);
                out.push_str(&format!(
                    "\n  [{}] {}:{line}:{col}: {}",
                    d.code, path, d.message
                ));
                if let Some(help) = d
                    .help
                    .as_deref()
                    .or_else(|| wscript::diag_default_help(d.code))
                {
                    out.push_str(&format!("\n        help: {help}"));
                }
            }
            out
        }
        other => format!("{path}: {other}"),
    }
}

fn line_col(source: &str, offset: usize) -> (u32, u32) {
    let (mut line, mut col) = (1u32, 1u32);
    for (i, c) in source.char_indices() {
        if i >= offset {
            break;
        }
        if c == '\n' {
            line += 1;
            col = 1;
        } else {
            col += 1;
        }
    }
    (line, col)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::script::host::LateHost;

    #[test]
    fn all_embedded_handlers_compile() {
        let ctx = crate::runner::script::handler_context(&LateHost::new());
        for (name, source) in EMBEDDED {
            if let Err(e) = ctx.compile(source) {
                panic!(
                    "embedded handler {name} does not compile:\n{}",
                    render_error(name, source, e)
                );
            }
        }
    }

    #[test]
    fn broken_script_reports_span() {
        let Err(err) = ScriptAdapter::compile("bad", "fn prepare_launch(") else {
            panic!("truncated script must not compile");
        };
        let msg = render_error("bad.wscript", "fn prepare_launch(", err);
        assert!(
            msg.contains("bad.wscript:1:"),
            "should carry line:col, got:\n{msg}"
        );
    }

    #[test]
    fn missing_prepare_launch_is_rejected() {
        let source = "fn rules() -> Rules { Rules { errors: [], blocked: [], busy: [], idle: [], scan_rows: 0, idle_after_ms: 0, debounce_ms: 0 } }";
        let Err(err) = ScriptAdapter::compile("empty", source) else {
            panic!("handler without prepare_launch must be rejected");
        };
        assert!(matches!(err, wscript::Error::Signature(_)));
    }
}
