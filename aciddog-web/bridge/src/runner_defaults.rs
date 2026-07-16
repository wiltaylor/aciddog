use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use axum::extract::State;
use axum::Json;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as JsonValue};
use wcl_lang::{Document, Value};

use crate::auth::AuthUser;
use crate::error::ApiError;
use crate::routes::AppState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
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

    fn parse(value: &str) -> Option<Self> {
        match value {
            "append" => Some(Self::Append),
            "replace" => Some(Self::Replace),
            _ => None,
        }
    }
}

impl Default for SystemPromptMode {
    fn default() -> Self {
        Self::Append
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HarnessPromptDefault {
    pub harness: String,
    pub prompt: String,
    pub mode: SystemPromptMode,
}

pub fn config_dir(home: &Path) -> PathBuf {
    std::env::var_os("ACIDDOG_RUN_CONFIG_DIR")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".config/aciddog-run"))
}

fn path(home: &Path) -> PathBuf {
    config_dir(home).join("harness-defaults.wcl")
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

pub fn read(home: &Path) -> Result<BTreeMap<String, HarnessPromptDefault>> {
    let path = path(home);
    if !path.is_file() {
        return Ok(BTreeMap::new());
    }
    let doc = Document::from_file(&path)
        .map_err(|error| anyhow::anyhow!("{error:?}"))
        .with_context(|| format!("parse {}", path.display()))?;
    let mut defaults = BTreeMap::new();
    for block in doc.blocks().filter(|block| block.kind() == "harness") {
        let Some(harness) = block
            .labels()
            .ok()
            .and_then(|labels| labels.into_iter().next())
            .and_then(|value| value_as_string(&value))
        else {
            continue;
        };
        let prompt = block
            .field("system_prompt")
            .and_then(|field| field.value().ok())
            .and_then(value_as_string)
            .map(|value| value.trim_end().to_string())
            .filter(|value| !value.is_empty());
        let Some(prompt) = prompt else { continue };
        let mode_text = block
            .field("system_prompt_mode")
            .and_then(|field| field.value().ok())
            .and_then(value_as_string)
            .unwrap_or_else(|| "append".into());
        let mode = SystemPromptMode::parse(&mode_text).ok_or_else(|| {
            anyhow::anyhow!("harness {harness:?} has invalid system_prompt_mode {mode_text:?}")
        })?;
        defaults.insert(
            harness.clone(),
            HarnessPromptDefault {
                harness,
                prompt,
                mode,
            },
        );
    }
    Ok(defaults)
}

fn quote(value: &str) -> String {
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

fn prompt_literal(prompt: &str) -> String {
    if !prompt.contains('\n') {
        return quote(prompt);
    }
    let heredoc_safe = !prompt.contains('\r')
        && prompt
            .lines()
            .any(|line| !line.is_empty() && !line.starts_with([' ', '\t']))
        && !prompt
            .lines()
            .any(|line| !line.is_empty() && line.chars().all(char::is_whitespace));
    if !heredoc_safe {
        return quote(prompt);
    }
    let mut tag = "SYSTEM_PROMPT".to_string();
    while prompt.lines().any(|line| line.trim() == tag) {
        tag.push('_');
    }
    format!("<<'{tag}'\n{prompt}\n{tag}")
}

pub fn write(home: &Path, defaults: &BTreeMap<String, HarnessPromptDefault>) -> Result<()> {
    let path = path(home);
    let Some(dir) = path.parent() else {
        anyhow::bail!("invalid defaults path");
    };
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    if defaults.is_empty() {
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        return Ok(());
    }
    let mut content = String::from("// Managed by Aciddog Harness settings.\n");
    for value in defaults.values() {
        content.push_str(&format!(
            "\nharness {} {{\n  system_prompt_mode = {}\n  system_prompt = {}\n}}\n",
            quote(&value.harness),
            quote(value.mode.as_str()),
            prompt_literal(&value.prompt),
        ));
    }
    let temp = dir.join(format!(".harness-defaults.wcl.{}.tmp", std::process::id()));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&temp)?;
    std::fs::set_permissions(&temp, std::fs::Permissions::from_mode(0o600))?;
    file.write_all(content.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&temp, &path)?;
    Ok(())
}

fn supports(harness: &str) -> bool {
    matches!(harness, "claude" | "codex" | "opencode" | "pi" | "omp")
}

pub async fn list_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<JsonValue>, ApiError> {
    let home = state.cfg.home.clone();
    let defaults = tokio::task::spawn_blocking(move || read(&home))
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
        .map_err(|error| ApiError::internal(format!("read harness defaults: {error:#}")))?;
    Ok(Json(
        json!({ "defaults": defaults.into_values().collect::<Vec<_>>() }),
    ))
}

#[derive(Deserialize)]
pub struct SaveReq {
    harness: String,
    #[serde(default)]
    prompt: String,
    #[serde(default)]
    mode: SystemPromptMode,
}

pub async fn save_handler(
    _auth: AuthUser,
    State(state): State<AppState>,
    Json(req): Json<SaveReq>,
) -> Result<Json<JsonValue>, ApiError> {
    if !crate::sessions::HARNESSES.contains(&req.harness.as_str()) {
        return Err(ApiError::bad_request("unknown harness"));
    }
    if !supports(&req.harness) && !req.prompt.trim().is_empty() {
        return Err(ApiError::bad_request(format!(
            "harness '{}' does not support per-session system prompts",
            req.harness
        )));
    }
    let _lock = state.runner_config_lock.lock().await;
    let home = state.cfg.home.clone();
    let harness = req.harness;
    let prompt = req.prompt.trim_end().to_string();
    let mode = req.mode;
    let defaults = tokio::task::spawn_blocking(move || {
        let mut defaults = read(&home)?;
        if prompt.trim().is_empty() {
            defaults.remove(&harness);
        } else {
            defaults.insert(
                harness.clone(),
                HarnessPromptDefault {
                    harness,
                    prompt,
                    mode,
                },
            );
        }
        write(&home, &defaults)?;
        Ok::<_, anyhow::Error>(defaults)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .map_err(|error| ApiError::bad_request(format!("save harness default: {error:#}")))?;
    Ok(Json(
        json!({ "defaults": defaults.into_values().collect::<Vec<_>>() }),
    ))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    #[test]
    fn defaults_round_trip_multiline_and_delete_cleanly() {
        let temp = tempfile::tempdir().unwrap();
        let mut defaults = BTreeMap::new();
        defaults.insert(
            "claude".into(),
            HarnessPromptDefault {
                harness: "claude".into(),
                prompt: "You are careful.\nKeep changes small.".into(),
                mode: SystemPromptMode::Replace,
            },
        );
        write(temp.path(), &defaults).unwrap();
        assert_eq!(read(temp.path()).unwrap(), defaults);
        assert_eq!(
            std::fs::metadata(path(temp.path()))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        defaults.clear();
        write(temp.path(), &defaults).unwrap();
        assert!(!path(temp.path()).exists());
    }
}
