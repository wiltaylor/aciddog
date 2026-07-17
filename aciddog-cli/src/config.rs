use std::path::Path;

use aciddog_common::wcl::{value_as_string, value_as_u64};
use anyhow::{Context, Result};
use wcl_lang::Document;

pub const DEFAULT_URL: &str = "http://127.0.0.1:8787";

/// aciddog CLI configuration, loaded from WCL with compiled-in defaults.
/// The file is entirely optional; every key is optional.
///
/// ```wcl
/// cli {
///   url = "http://127.0.0.1:8787"   // bridge base URL
///   timeout_secs = 30                // per-request timeout
/// }
/// ```
#[derive(Debug, Clone)]
pub struct Config {
    pub url: Option<String>,
    pub timeout_secs: u64,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            url: None,
            timeout_secs: 30,
        }
    }
}

impl Config {
    pub fn load(path: &Path) -> Result<Config> {
        let cfg = if path.exists() {
            let doc = Document::from_file(path)
                .map_err(|e| anyhow::anyhow!("{e:?}"))
                .with_context(|| format!("failed to parse config {}", path.display()))?;
            Config::from_document(&doc)
        } else {
            Config::default()
        };
        Ok(cfg)
    }

    fn from_document(doc: &Document) -> Config {
        let mut cfg = Config::default();
        let Some(cli) = doc.get("cli") else {
            return cfg;
        };
        if let Some(v) = cli.child("url").and_then(|r| r.value().ok())
            && let Some(s) = value_as_string(&v)
        {
            cfg.url = Some(s);
        }
        if let Some(v) = cli.child("timeout_secs").and_then(|r| r.value().ok())
            && let Some(n) = value_as_u64(&v)
        {
            cfg.timeout_secs = n;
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
        assert_eq!(cfg.url, None);
        assert_eq!(cfg.timeout_secs, 30);
    }

    #[test]
    fn cli_block_overrides() {
        let cfg = parse(
            r#"
cli {
  url = "http://bridge:8080"
  timeout_secs = 90
}
"#,
        );
        assert_eq!(cfg.url.as_deref(), Some("http://bridge:8080"));
        assert_eq!(cfg.timeout_secs, 90);
    }
}
