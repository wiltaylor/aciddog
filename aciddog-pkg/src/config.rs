use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use wcl_lang::{Document, Value};

/// aciddog-pkg configuration, loaded from WCL with compiled-in defaults. The
/// file is entirely optional. Only harness install/update overrides live here —
/// the right tool when a harness came from a system package manager instead of
/// its upstream installer.
///
/// ```wcl
/// harness "opencode" {
///   install_cmd = "paru -S opencode"
///   update_cmd  = "paru -S opencode"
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

pub fn value_as_string(v: &Value) -> Option<String> {
    match v {
        Value::Utf8(s) | Value::Ascii(s) | Value::Identifier(s) | Value::Symbol(s) => {
            Some(s.clone())
        }
        _ => None,
    }
}

pub fn value_as_u64(v: &Value) -> Option<u64> {
    match v {
        Value::I8(n) => u64::try_from(*n).ok(),
        Value::I16(n) => u64::try_from(*n).ok(),
        Value::I32(n) => u64::try_from(*n).ok(),
        Value::I64(n) => u64::try_from(*n).ok(),
        Value::I128(n) => u64::try_from(*n).ok(),
        Value::Isize(n) => u64::try_from(*n).ok(),
        Value::U8(n) => Some(u64::from(*n)),
        Value::U16(n) => Some(u64::from(*n)),
        Value::U32(n) => Some(u64::from(*n)),
        Value::U64(n) => Some(*n),
        Value::U128(n) => u64::try_from(*n).ok(),
        Value::Usize(n) => u64::try_from(*n).ok(),
        _ => None,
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
