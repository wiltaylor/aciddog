use std::collections::HashMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use wcl_lang::{Document, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum SystemPromptMode {
    Append,
    Replace,
}

impl SystemPromptMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Append => "append",
            Self::Replace => "replace",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "append" => Some(Self::Append),
            "replace" => Some(Self::Replace),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemPrompt {
    pub text: String,
    pub mode: SystemPromptMode,
}

pub fn defaults_path(config_dir: &Path) -> PathBuf {
    config_dir.join("harness-defaults.wcl")
}

/// UI-owned harness defaults. This deliberately lives beside, rather than
/// inside, config.wcl so structured UI saves cannot rewrite hand-authored
/// runner configuration.
pub fn read_defaults(config_dir: &Path) -> Result<HashMap<String, SystemPrompt>> {
    let path = defaults_path(config_dir);
    if !path.is_file() {
        return Ok(HashMap::new());
    }
    let doc = Document::from_file(&path)
        .map_err(|error| anyhow::anyhow!("{error:?}"))
        .with_context(|| format!("failed to parse {}", path.display()))?;
    let mut prompts = HashMap::new();
    for block in doc.blocks().filter(|block| block.kind() == "harness") {
        let Some(name) = block
            .labels()
            .ok()
            .and_then(|labels| labels.into_iter().next())
            .and_then(|value| value_as_string(&value))
        else {
            continue;
        };
        let text = block
            .field("system_prompt")
            .and_then(|field| field.value().ok())
            .and_then(value_as_string)
            .map(|value| value.trim_end().to_string())
            .filter(|value| !value.is_empty());
        let Some(text) = text else { continue };
        let raw_mode = block
            .field("system_prompt_mode")
            .and_then(|field| field.value().ok())
            .and_then(value_as_string)
            .unwrap_or_else(|| "append".into());
        let mode = SystemPromptMode::parse(&raw_mode).ok_or_else(|| {
            anyhow::anyhow!("harness {name:?} has invalid system_prompt_mode {raw_mode:?}")
        })?;
        prompts.insert(name, SystemPrompt { text, mode });
    }
    Ok(prompts)
}

fn value_as_string(value: &Value) -> Option<String> {
    match value {
        Value::Utf8(value)
        | Value::Ascii(value)
        | Value::Identifier(value)
        | Value::Symbol(value) => Some(value.clone()),
        _ => None,
    }
}

/// Compose a harness default with a per-session override. Append preserves the
/// default's relationship to the built-in prompt; Replace discards both.
pub fn resolve(
    default: Option<&SystemPrompt>,
    session_text: Option<&str>,
    session_mode: SystemPromptMode,
) -> Option<SystemPrompt> {
    let session_text = session_text
        .map(str::trim_end)
        .filter(|text| !text.is_empty());
    match (default, session_text) {
        (None, None) => None,
        (Some(default), None) => Some(default.clone()),
        (None, Some(text)) => Some(SystemPrompt {
            text: text.to_string(),
            mode: session_mode,
        }),
        (_, Some(text)) if session_mode == SystemPromptMode::Replace => Some(SystemPrompt {
            text: text.to_string(),
            mode: SystemPromptMode::Replace,
        }),
        (Some(default), Some(text)) => Some(SystemPrompt {
            text: format!("{}\n\n{text}", default.text),
            mode: default.mode,
        }),
    }
}

pub fn supported_modes(harness: &str) -> &'static [SystemPromptMode] {
    const BOTH: &[SystemPromptMode] = &[SystemPromptMode::Append, SystemPromptMode::Replace];
    match harness {
        "copilot" => &[],
        // User-defined harnesses own their handler contract; pass the prompt
        // through the WScript boundary so they can implement it too.
        _ => BOTH,
    }
}

/// Write prompt text into a private, content-addressed cache file. Identical
/// prompts reuse a file; different prompts cannot race or overwrite one
/// another.
pub fn materialize_text(cache_dir: &Path, label: &str, contents: &str) -> Result<PathBuf> {
    let dir = cache_dir.join("prompts");
    crate::dirs::ensure_private_dir(&dir)?;
    let hash = Sha256::digest(contents.as_bytes());
    let safe_label: String = label
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '-' {
                ch
            } else {
                '-'
            }
        })
        .collect();
    let path = dir.join(format!("{safe_label}-{:x}.txt", hash));
    if !path.exists() {
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => file.write_all(contents.as_bytes())?,
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
    }
    let mut permissions = std::fs::metadata(&path)?.permissions();
    permissions.set_mode(0o600);
    std::fs::set_permissions(&path, permissions)?;
    Ok(path)
}

pub fn toml_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch if ch.is_control() => out.push_str(&format!("\\u{:04x}", ch as u32)),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

pub fn validate_supported(harness: &str, mode: SystemPromptMode) -> Result<()> {
    if supported_modes(harness).contains(&mode) {
        Ok(())
    } else {
        bail!("harness '{harness}' does not support per-session system prompts")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prompt(text: &str, mode: SystemPromptMode) -> SystemPrompt {
        SystemPrompt {
            text: text.into(),
            mode,
        }
    }

    #[test]
    fn resolution_preserves_or_replaces_the_default_by_mode() {
        let append = prompt("default", SystemPromptMode::Append);
        let replace = prompt("default", SystemPromptMode::Replace);
        assert_eq!(
            resolve(Some(&append), None, SystemPromptMode::Append),
            Some(append.clone())
        );
        assert_eq!(
            resolve(Some(&append), Some("agent"), SystemPromptMode::Append),
            Some(prompt("default\n\nagent", SystemPromptMode::Append))
        );
        assert_eq!(
            resolve(Some(&replace), Some("agent"), SystemPromptMode::Append),
            Some(prompt("default\n\nagent", SystemPromptMode::Replace))
        );
        assert_eq!(
            resolve(Some(&append), Some("agent"), SystemPromptMode::Replace),
            Some(prompt("agent", SystemPromptMode::Replace))
        );
    }

    #[test]
    fn materialized_prompts_are_private_and_content_addressed() {
        let temp = tempfile::tempdir().unwrap();
        let first = materialize_text(temp.path(), "codex", "hello").unwrap();
        let same = materialize_text(temp.path(), "codex", "hello").unwrap();
        let other = materialize_text(temp.path(), "codex", "other").unwrap();
        assert_eq!(first, same);
        assert_ne!(first, other);
        assert_eq!(
            std::fs::metadata(first).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    #[test]
    fn toml_strings_escape_multiline_content() {
        assert_eq!(toml_string("say \"hi\"\nnext"), "\"say \\\"hi\\\"\\nnext\"");
    }

    #[test]
    fn defaults_file_loads_without_a_main_runner_config() {
        let temp = tempfile::tempdir().unwrap();
        std::fs::write(
            defaults_path(temp.path()),
            "harness \"claude\" {\n  system_prompt_mode = \"replace\"\n  system_prompt = \"Be careful\"\n}\n",
        )
        .unwrap();
        let defaults = read_defaults(temp.path()).unwrap();
        assert_eq!(
            defaults["claude"],
            prompt("Be careful", SystemPromptMode::Replace)
        );
    }
}
