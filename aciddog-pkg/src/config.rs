use std::collections::HashMap;
use std::path::Path;

pub use aciddog_common::wcl::{value_as_string, value_as_u64};
use anyhow::{Context, Result};
use wcl_lang::Document;

/// aciddog-pkg configuration, loaded from WCL with compiled-in defaults. The
/// file is entirely optional. Per-harness overrides live here: install/update
/// commands (the right tool when a harness came from a system package manager
/// instead of its upstream installer) and the tool-discovery model.
///
/// ```wcl
/// harness "opencode" {
///   install_cmd    = "paru -S opencode"
///   update_cmd     = "paru -S opencode"
///   discover_model = "big-pro-max"    // model `harness tools --discover` uses
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct Config {
    pub harness: HashMap<String, HarnessOverrides>,
}

#[derive(Debug, Clone, Default)]
pub struct HarnessOverrides {
    /// Override how `aciddog-pkg harness install` manages this harness.
    pub install_cmd: Option<String>,
    /// Override how `aciddog-pkg harness update` manages this harness.
    pub update_cmd: Option<String>,
    /// Model tool discovery runs on (`harness tools --discover`); default is
    /// a cheap per-harness pick.
    pub discover_model: Option<String>,
}

impl Config {
    pub fn load(path: Option<&Path>, dirs: &crate::dirs::Dirs) -> Result<Config> {
        let path = match path {
            Some(p) => p.to_path_buf(),
            None => dirs.config_file(),
        };
        if !path.exists() {
            return Ok(Config::default());
        }
        let doc = Document::from_file(&path)
            .map_err(|e| anyhow::anyhow!("{e:?}"))
            .with_context(|| format!("failed to parse config {}", path.display()))?;
        Ok(Config::from_document(&doc))
    }

    fn from_document(doc: &Document) -> Config {
        let mut cfg = Config::default();
        for block in doc.blocks() {
            if block.kind() != "harness" {
                continue;
            }
            let Some(name) = block
                .labels()
                .ok()
                .and_then(|ls| ls.into_iter().next())
                .and_then(|v| value_as_string(&v))
            else {
                continue;
            };
            let o = HarnessOverrides {
                install_cmd: block
                    .field("install_cmd")
                    .and_then(|f| f.value().ok())
                    .and_then(value_as_string),
                update_cmd: block
                    .field("update_cmd")
                    .and_then(|f| f.value().ok())
                    .and_then(value_as_string),
                discover_model: block
                    .field("discover_model")
                    .and_then(|f| f.value().ok())
                    .and_then(value_as_string),
            };
            cfg.harness.insert(name, o);
        }
        cfg
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn parse(src: &str) -> Config {
        let mut f = tempfile::NamedTempFile::with_suffix(".wcl").unwrap();
        f.write_all(src.as_bytes()).unwrap();
        let doc = Document::from_file(f.path()).unwrap();
        Config::from_document(&doc)
    }

    #[test]
    fn defaults_when_empty() {
        let cfg = parse("");
        assert!(cfg.harness.is_empty());
    }

    #[test]
    fn harness_overrides() {
        let cfg = parse(
            r#"
harness "opencode" {
  install_cmd = "paru -S opencode"
  update_cmd = "paru -S opencode"
}
"#,
        );
        let h = &cfg.harness["opencode"];
        assert_eq!(h.install_cmd.as_deref(), Some("paru -S opencode"));
        assert_eq!(h.update_cmd.as_deref(), Some("paru -S opencode"));
    }
}
