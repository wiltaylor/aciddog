use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use wcl_lang::{Document, Value};

/// aciddog-subman configuration, loaded from WCL with compiled-in defaults.
/// The file is entirely optional. Overrides exist because both the login
/// commands and the usage endpoints are provider-owned surfaces that can
/// change out from under us.
///
/// ```wcl
/// provider "claude" {
///   login_cmd = "claude /login"
///   usage_url = "https://api.anthropic.com/api/oauth/usage"
/// }
/// ```
#[derive(Debug, Clone, Default)]
pub struct Config {
    pub provider: HashMap<String, ProviderOverrides>,
}

#[derive(Debug, Clone, Default)]
pub struct ProviderOverrides {
    /// Override the interactive login command (split on whitespace).
    pub login_cmd: Option<String>,
    /// Override the usage endpoint URL.
    pub usage_url: Option<String>,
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
            if block.kind() != "provider" {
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
            let o = ProviderOverrides {
                login_cmd: block
                    .field("login_cmd")
                    .and_then(|f| f.value().ok())
                    .and_then(value_as_string),
                usage_url: block
                    .field("usage_url")
                    .and_then(|f| f.value().ok())
                    .and_then(value_as_string),
            };
            cfg.provider.insert(name, o);
        }
        cfg
    }

    pub fn overrides(&self, provider: &str) -> ProviderOverrides {
        self.provider.get(provider).cloned().unwrap_or_default()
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
        assert!(parse("").provider.is_empty());
    }

    #[test]
    fn provider_overrides() {
        let cfg = parse(
            r#"
provider "claude" {
  login_cmd = "claude /login"
  usage_url = "https://example.test/usage"
}
"#,
        );
        let o = cfg.overrides("claude");
        assert_eq!(o.login_cmd.as_deref(), Some("claude /login"));
        assert_eq!(o.usage_url.as_deref(), Some("https://example.test/usage"));
        assert!(cfg.overrides("zai").login_cmd.is_none());
    }
}
