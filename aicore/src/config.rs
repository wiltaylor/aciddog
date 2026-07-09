use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use wcl_lang::{Document, Value};

/// AiCore configuration, loaded from WCL with compiled-in defaults.
/// The file is entirely optional; every key is optional.
///
/// ```wcl
/// runner {
///   scrollback = 20000
///
///   harness "claude" {
///     bin   = "/opt/claude/claude"
///     hooks = false
///     idle_after_ms = 20000
///     blocked_pattern = "Do you want"   // appended to built-ins
///   }
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct Config {
    pub runner: RunnerConfig,
}

#[derive(Debug, Clone)]
pub struct RunnerConfig {
    pub scrollback: usize,
    pub harness: HashMap<String, HarnessOverrides>,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        RunnerConfig {
            scrollback: 10_000,
            harness: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct HarnessOverrides {
    pub bin: Option<String>,
    /// Force-disable native hook integration (fall back to heuristics).
    pub hooks: Option<bool>,
    pub idle_after_ms: Option<u64>,
    pub debounce_ms: Option<u64>,
    pub idle_patterns: Vec<String>,
    pub busy_patterns: Vec<String>,
    pub blocked_patterns: Vec<String>,
    /// Override how `aicore harness install/update` manages this harness
    /// (e.g. a system package manager instead of the upstream installer).
    pub install_cmd: Option<String>,
    pub update_cmd: Option<String>,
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
        let Some(runner) = doc.get("runner") else {
            return cfg;
        };

        if let Some(v) = runner.child("scrollback").and_then(|r| r.value().ok())
            && let Some(n) = value_as_u64(&v)
        {
            cfg.runner.scrollback = n as usize;
        }

        if let Some(block) = runner.as_block() {
            for sub in block.blocks() {
                if sub.kind() != "harness" {
                    continue;
                }
                let Some(name) = sub
                    .labels()
                    .ok()
                    .and_then(|ls| ls.into_iter().next())
                    .and_then(|v| value_as_string(&v))
                else {
                    continue;
                };
                let mut h = HarnessOverrides::default();
                for f in sub.fields() {
                    let Ok(v) = f.value() else { continue };
                    match f.name() {
                        "bin" => h.bin = value_as_string(v),
                        "hooks" => h.hooks = value_as_bool(v),
                        "idle_after_ms" => h.idle_after_ms = value_as_u64(v),
                        "debounce_ms" => h.debounce_ms = value_as_u64(v),
                        "idle_pattern" => h.idle_patterns.extend(value_as_string(v)),
                        "busy_pattern" => h.busy_patterns.extend(value_as_string(v)),
                        "blocked_pattern" => h.blocked_patterns.extend(value_as_string(v)),
                        "install_cmd" => h.install_cmd = value_as_string(v),
                        "update_cmd" => h.update_cmd = value_as_string(v),
                        _ => {}
                    }
                }
                cfg.runner.harness.insert(name, h);
            }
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

pub fn value_as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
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
        assert_eq!(cfg.runner.scrollback, 10_000);
        assert!(cfg.runner.harness.is_empty());
    }

    #[test]
    fn runner_overrides() {
        let cfg = parse(
            r#"
runner {
  scrollback = 500

  harness "claude" {
    bin = "/opt/claude"
    hooks = false
    idle_after_ms = 1234
    blocked_pattern = "Do you want"
  }
}
"#,
        );
        assert_eq!(cfg.runner.scrollback, 500);
        let h = &cfg.runner.harness["claude"];
        assert_eq!(h.bin.as_deref(), Some("/opt/claude"));
        assert_eq!(h.hooks, Some(false));
        assert_eq!(h.idle_after_ms, Some(1234));
        assert_eq!(h.blocked_patterns, vec!["Do you want".to_string()]);
    }
}
