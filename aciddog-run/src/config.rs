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
    pub system_prompts: HashMap<String, crate::system_prompt::SystemPrompt>,
    pub task: TaskConfig,
}

impl Default for RunnerConfig {
    fn default() -> Self {
        RunnerConfig {
            scrollback: 10_000,
            harness: HashMap::new(),
            system_prompts: HashMap::new(),
            task: TaskConfig::default(),
        }
    }
}

/// aciddog-task integration (`runner { task { … } }`). Off by default; the
/// `--task-agent` flag and the `ACIDDOG_TASK_AGENT` env override it.
#[derive(Debug, Clone)]
pub struct TaskConfig {
    pub enabled: bool,
    /// Persistent agent name to register interactive sessions under.
    pub agent_name: Option<String>,
    /// Minimum gap between task nudges while the agent sits idle.
    pub nudge_interval_ms: u64,
    /// Consecutive nudges without a state change before giving up.
    pub max_nudges: u32,
}

impl Default for TaskConfig {
    fn default() -> Self {
        TaskConfig {
            enabled: false,
            agent_name: None,
            nudge_interval_ms: 60_000,
            max_nudges: 3,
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
}

impl Config {
    pub fn load(path: Option<&Path>, dirs: &crate::dirs::Dirs) -> Result<Config> {
        let path = match path {
            Some(p) => p.to_path_buf(),
            None => dirs.config_file(),
        };
        let mut config = if path.exists() {
            let doc = Document::from_file(&path)
                .map_err(|e| anyhow::anyhow!("{e:?}"))
                .with_context(|| format!("failed to parse config {}", path.display()))?;
            Config::from_document(&doc)
        } else {
            Config::default()
        };
        config.runner.system_prompts = crate::system_prompt::read_defaults(&dirs.config)?;
        Ok(config)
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
                if sub.kind() == "task" {
                    for f in sub.fields() {
                        let Ok(v) = f.value() else { continue };
                        match f.name() {
                            "enabled" => {
                                if let Some(b) = value_as_bool(v) {
                                    cfg.runner.task.enabled = b;
                                }
                            }
                            "agent_name" => cfg.runner.task.agent_name = value_as_string(v),
                            "nudge_interval_ms" => {
                                if let Some(n) = value_as_u64(v) {
                                    cfg.runner.task.nudge_interval_ms = n;
                                }
                            }
                            "max_nudges" => {
                                if let Some(n) = value_as_u64(v) {
                                    cfg.runner.task.max_nudges = n as u32;
                                }
                            }
                            _ => {}
                        }
                    }
                    continue;
                }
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

    #[test]
    fn load_applies_harness_defaults_without_a_main_config() {
        let temp = tempfile::tempdir().unwrap();
        let dirs = crate::dirs::Dirs {
            home: temp.path().into(),
            config: temp.path().join("config"),
            runtime: temp.path().join("runtime"),
            cache: temp.path().join("cache"),
            state: temp.path().join("state"),
        };
        std::fs::create_dir_all(&dirs.config).unwrap();
        std::fs::write(
            crate::system_prompt::defaults_path(&dirs.config),
            "harness \"codex\" { system_prompt = \"Be concise\" }\n",
        )
        .unwrap();
        let config = Config::load(None, &dirs).unwrap();
        assert_eq!(config.runner.system_prompts["codex"].text, "Be concise");
    }
}
