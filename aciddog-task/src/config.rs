use std::path::Path;

use anyhow::{Context, Result};
use wcl_lang::{Document, Value};

/// aciddog-task configuration, loaded from WCL with compiled-in defaults.
/// The file is entirely optional; every key is optional.
///
/// ```wcl
/// task {
///   run_bin = "/opt/aciddog-run"   // binary used to spawn ephemeral agents
///   prune_days = 30                // default age for `mail prune`
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Config {
    /// Binary used to spawn ephemeral agents. `$ACIDDOG_TASK_RUN_BIN` wins over
    /// the config value; default `aciddog-run` (PATH lookup).
    pub run_bin: String,
    pub prune_days: u32,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            run_bin: "aciddog-run".into(),
            prune_days: 30,
        }
    }
}

impl Config {
    pub fn load(path: Option<&Path>, dirs: &crate::dirs::Dirs) -> Result<Config> {
        let path = match path {
            Some(p) => p.to_path_buf(),
            None => dirs.config_file(),
        };
        let mut cfg = if path.exists() {
            let doc = Document::from_file(&path)
                .map_err(|e| anyhow::anyhow!("{e:?}"))
                .with_context(|| format!("failed to parse config {}", path.display()))?;
            Config::from_document(&doc)
        } else {
            Config::default()
        };
        if let Ok(bin) = std::env::var("ACIDDOG_TASK_RUN_BIN")
            && !bin.is_empty()
        {
            cfg.run_bin = bin;
        }
        Ok(cfg)
    }

    fn from_document(doc: &Document) -> Config {
        let mut cfg = Config::default();
        let Some(task) = doc.get("task") else {
            return cfg;
        };
        if let Some(v) = task.child("run_bin").and_then(|r| r.value().ok())
            && let Some(s) = value_as_string(&v)
        {
            cfg.run_bin = s;
        }
        if let Some(v) = task.child("prune_days").and_then(|r| r.value().ok())
            && let Some(n) = value_as_u64(&v)
        {
            cfg.prune_days = n as u32;
        }
        cfg
    }
}

fn value_as_string(v: &Value) -> Option<String> {
    match v {
        Value::Utf8(s) | Value::Ascii(s) | Value::Identifier(s) | Value::Symbol(s) => {
            Some(s.clone())
        }
        _ => None,
    }
}

fn value_as_u64(v: &Value) -> Option<u64> {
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
        assert_eq!(cfg.run_bin, "aciddog-run");
        assert_eq!(cfg.prune_days, 30);
    }

    #[test]
    fn task_overrides() {
        let cfg = parse(
            r#"
task {
  run_bin = "/opt/run"
  prune_days = 7
}
"#,
        );
        assert_eq!(cfg.run_bin, "/opt/run");
        assert_eq!(cfg.prune_days, 7);
    }
}
