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
///
/// Everything outside that shape is ignored — and says so, via
/// [`Loaded::warnings`]. A key at document root is valid WCL and parses
/// without error, so silence there reads as "the file had no effect" and is
/// indistinguishable from having no file at all.
#[derive(Debug, Clone)]
pub struct Config {
    pub url: Option<String>,
    pub timeout_secs: u64,
}

/// The keys the `cli` block understands; anything else in there is ignored.
const KNOWN_KEYS: &[&str] = &["url", "timeout_secs"];
/// The top-level blocks this file understands.
const KNOWN_BLOCKS: &[&str] = &["cli"];

/// A parsed config plus everything the loader had to ignore to get there.
pub struct Loaded {
    pub cfg: Config,
    /// Non-fatal complaints, ready to print — the file is optional by design.
    pub warnings: Vec<String>,
    /// The file existed (drives the "where did this URL come from" hint).
    pub present: bool,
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
    pub fn load(path: &Path) -> Result<Loaded> {
        if !path.exists() {
            return Ok(Loaded {
                cfg: Config::default(),
                warnings: Vec::new(),
                present: false,
            });
        }
        let doc = Document::from_file(path)
            .map_err(|e| anyhow::anyhow!("{e:?}"))
            .with_context(|| format!("failed to parse config {}", path.display()))?;
        let (cfg, warnings) = Config::from_document(&doc, path);
        Ok(Loaded {
            cfg,
            warnings,
            present: true,
        })
    }

    fn from_document(doc: &Document, path: &Path) -> (Config, Vec<String>) {
        let mut cfg = Config::default();
        let mut warnings = Vec::new();
        let p = path.display();

        // Keys at document root are ignored whether or not a `cli` block also
        // exists — this is the shape that reads as a working config and is not.
        let stray: Vec<String> = doc.fields().map(|f| quoted(f.name())).collect();
        if !stray.is_empty() {
            warnings.push(format!(
                "{p}: ignoring top-level key(s) {} — CLI settings must sit inside a `cli {{ }}` block",
                stray.join(", ")
            ));
        }

        let unknown_blocks: Vec<String> = doc
            .blocks()
            .map(|b| b.kind().to_string())
            .filter(|k| !KNOWN_BLOCKS.contains(&k.as_str()))
            .map(|k| quoted(&k))
            .collect();
        if !unknown_blocks.is_empty() {
            warnings.push(format!(
                "{p}: ignoring unknown top-level block(s) {} — the only config block is `cli`",
                unknown_blocks.join(", ")
            ));
        }

        let Some(cli) = doc.get("cli") else {
            return (cfg, warnings);
        };

        let unknown_keys: Vec<String> = cli
            .fields()
            .filter_map(|r| r.as_field().map(|f| f.name().to_string()))
            .filter(|n| !KNOWN_KEYS.contains(&n.as_str()))
            .map(|n| quoted(&n))
            .collect();
        if !unknown_keys.is_empty() {
            warnings.push(format!(
                "{p}: ignoring unknown key(s) {} in `cli` — known keys: {}",
                unknown_keys.join(", "),
                KNOWN_KEYS.join(", ")
            ));
        }

        // A key that is present but unusable — wrong type, or a value that
        // won't even evaluate — warns rather than falling through to the
        // default in silence.
        if let Some(r) = cli.child("url") {
            match r.value().ok().as_ref().and_then(value_as_string) {
                Some(s) => cfg.url = Some(s),
                None => warnings.push(format!("{p}: ignoring `cli.url` — expected a string")),
            }
        }
        if let Some(r) = cli.child("timeout_secs") {
            match r.value().ok().as_ref().and_then(value_as_u64) {
                Some(n) => cfg.timeout_secs = n,
                None => warnings.push(format!(
                    "{p}: ignoring `cli.timeout_secs` — expected a non-negative integer"
                )),
            }
        }

        (cfg, warnings)
    }
}

fn quoted(name: &str) -> String {
    format!("`{name}`")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn parse(src: &str) -> (Config, Vec<String>, String) {
        let mut f = tempfile::NamedTempFile::with_suffix(".wcl").unwrap();
        f.write_all(src.as_bytes()).unwrap();
        let doc = Document::from_file(f.path()).unwrap();
        let (cfg, warnings) = Config::from_document(&doc, f.path());
        (cfg, warnings, f.path().display().to_string())
    }

    #[test]
    fn defaults_when_empty() {
        let (cfg, warnings, _) = parse("");
        assert_eq!(cfg.url, None);
        assert_eq!(cfg.timeout_secs, 30);
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn cli_block_overrides() {
        let (cfg, warnings, _) = parse(
            r#"
cli {
  url = "http://bridge:8080"
  timeout_secs = 90
}
"#,
        );
        assert_eq!(cfg.url.as_deref(), Some("http://bridge:8080"));
        assert_eq!(cfg.timeout_secs, 90);
        // A correct file must stay silent — this warns on every command.
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn top_level_key_is_ignored_with_a_warning() {
        let (cfg, warnings, path) = parse("url = \"http://127.0.0.1:8080\"\n");
        assert_eq!(cfg.url, None);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        let w = &warnings[0];
        assert!(w.contains(&path), "{w}");
        assert!(w.contains("`url`"), "{w}");
        assert!(w.contains("cli { }"), "{w}");
    }

    #[test]
    fn top_level_key_warns_even_alongside_a_cli_block() {
        let (cfg, warnings, _) = parse(
            r#"
url = "http://stray:1"
cli {
  url = "http://bridge:8080"
}
"#,
        );
        assert_eq!(cfg.url.as_deref(), Some("http://bridge:8080"));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("top-level key(s) `url`"),
            "{warnings:?}"
        );
    }

    #[test]
    fn unknown_key_inside_cli_warns() {
        let (cfg, warnings, _) = parse(
            r#"
cli {
  url = "http://bridge:8080"
  bogus = 1
}
"#,
        );
        assert_eq!(cfg.url.as_deref(), Some("http://bridge:8080"));
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("unknown key(s) `bogus`"),
            "{warnings:?}"
        );
        assert!(
            warnings[0].contains("known keys: url, timeout_secs"),
            "{warnings:?}"
        );
    }

    #[test]
    fn wrong_typed_value_warns_instead_of_falling_back_silently() {
        let (cfg, warnings, _) = parse("cli {\n  timeout_secs = \"30\"\n}\n");
        assert_eq!(cfg.timeout_secs, 30);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("`cli.timeout_secs` — expected a non-negative integer"),
            "{warnings:?}"
        );

        let (cfg, warnings, _) = parse("cli {\n  url = 8080\n}\n");
        assert_eq!(cfg.url, None);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("`cli.url` — expected a string"),
            "{warnings:?}"
        );
    }

    #[test]
    fn unknown_top_level_block_warns() {
        let (cfg, warnings, _) = parse("client {\n  url = \"http://bridge:8080\"\n}\n");
        assert_eq!(cfg.url, None);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("unknown top-level block(s) `client`"),
            "{warnings:?}"
        );
        assert!(
            warnings[0].contains("the only config block is `cli`"),
            "{warnings:?}"
        );
    }
}
