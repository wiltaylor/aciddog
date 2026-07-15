//! Format-aware settings merging with a three-way guard.
//!
//! A settings fragment is decomposed into leaves (scalars and arrays;
//! objects recurse). Each leaf write is recorded so update/undeploy can
//! distinguish "still what we wrote" (safe to replace/remove) from "user
//! edited it" (keep theirs, warn, require --force).
//!
//! Special case: an array whose elements are objects carrying an "_aicore"
//! marker key merges by *appending* (replacing same-marker entries), used
//! for claude's hooks.<Event> arrays where clobbering user hooks would be
//! hostile.

mod json;
mod toml;
mod yaml;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const MARKER_KEY: &str = "_aicore";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fmt {
    Json,
    Toml,
    Yaml,
}

/// One recorded leaf write, kept in deploy state for the three-way guard.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Written {
    /// JSON pointer, e.g. "/permissions/allow".
    pub pointer: String,
    #[serde(flatten)]
    pub kind: WrittenKind,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum WrittenKind {
    /// We set this leaf to exactly this value.
    Replace { value: Value },
    /// We appended these marker-tagged entries to an array.
    AppendMarked { entries: Vec<Value> },
}

#[derive(Debug, Default)]
pub struct MergeOutcome {
    pub content: String,
    pub written: Vec<Written>,
    /// Pointers left untouched because the user changed them since our
    /// last write (three-way conflict).
    pub conflicts: Vec<String>,
}

/// Merge `fragment` into `current` (file content; None = file absent).
/// `previous` is what we recorded for this file on the last deploy.
pub fn merge_settings(
    fmt: Fmt,
    current: Option<&str>,
    fragment: &Value,
    previous: &[Written],
    force: bool,
) -> Result<MergeOutcome> {
    match fmt {
        Fmt::Json => json::merge(current, fragment, previous, force),
        Fmt::Toml => toml::merge(current, fragment, previous, force),
        Fmt::Yaml => yaml::merge(current, fragment, previous, force),
    }
}

/// Remove everything recorded in `written` from `current`, guarding leaves
/// the user has since edited. Returns None when the file was absent.
pub fn remove_settings(
    fmt: Fmt,
    current: Option<&str>,
    written: &[Written],
    force: bool,
) -> Result<Option<MergeOutcome>> {
    let Some(current) = current else {
        return Ok(None);
    };
    let out = match fmt {
        Fmt::Json => json::remove(current, written, force)?,
        Fmt::Toml => toml::remove(current, written, force)?,
        Fmt::Yaml => yaml::remove(current, written, force)?,
    };
    Ok(Some(out))
}

/// Parse a settings file's content into a JSON value, per format. Used by
/// callers that treat one file as a fragment to merge into another (e.g.
/// subman composing a per-subscription overlay over the global settings).
pub fn parse_to_value(fmt: Fmt, content: &str) -> Result<Value> {
    match fmt {
        Fmt::Json if content.trim().is_empty() => Ok(Value::Object(Default::default())),
        Fmt::Json => serde_json::from_str(content).context("content is not valid JSON"),
        Fmt::Toml => toml::parse_to_json(content),
        Fmt::Yaml if content.trim().is_empty() => Ok(Value::Object(Default::default())),
        Fmt::Yaml => {
            let y: serde_yaml_ng::Value =
                serde_yaml_ng::from_str(content).context("content is not valid YAML")?;
            serde_json::to_value(y).context("YAML did not convert to JSON")
        }
    }
}

/// Decompose a fragment into leaf paths. Arrays and scalars are leaves;
/// objects recurse. An empty object is ignored.
pub(crate) fn leaves(fragment: &Value) -> Vec<(Vec<String>, &Value)> {
    let mut out = Vec::new();
    fn walk<'v>(v: &'v Value, path: &mut Vec<String>, out: &mut Vec<(Vec<String>, &'v Value)>) {
        match v {
            Value::Object(map) => {
                for (k, child) in map {
                    path.push(k.clone());
                    walk(child, path, out);
                    path.pop();
                }
            }
            other => out.push((path.clone(), other)),
        }
    }
    walk(fragment, &mut Vec::new(), &mut out);
    out
}

pub(crate) fn pointer_of(path: &[String]) -> String {
    let mut s = String::new();
    for seg in path {
        s.push('/');
        s.push_str(&seg.replace('~', "~0").replace('/', "~1"));
    }
    s
}

/// True when every element of the array is an object carrying the aicore
/// marker key — the signal for append-merge semantics.
pub(crate) fn is_marked_array(v: &Value) -> bool {
    match v {
        Value::Array(items) if !items.is_empty() => {
            items.iter().all(|i| i.get(MARKER_KEY).is_some())
        }
        _ => false,
    }
}

pub(crate) fn marker_of(v: &Value) -> Option<&str> {
    v.get(MARKER_KEY)?.as_str()
}

/// The three-way decision for one Replace leaf.
pub(crate) enum Decision {
    Write,
    Conflict,
}

pub(crate) fn decide(
    current: Option<&Value>,
    previous: Option<&Value>,
    new: &Value,
    force: bool,
) -> Decision {
    match current {
        None => Decision::Write,
        Some(cur) if cur == new => Decision::Write, // already there
        Some(cur) => match previous {
            Some(prev) if cur == prev => Decision::Write,
            _ if force => Decision::Write,
            // The key exists with a value we did not put there (or the user
            // changed it since): keep theirs.
            _ => Decision::Conflict,
        },
    }
}

pub(crate) fn previous_replace<'a>(previous: &'a [Written], pointer: &str) -> Option<&'a Value> {
    previous
        .iter()
        .find_map(|w| match (&w.kind, w.pointer.as_str()) {
            (WrittenKind::Replace { value }, p) if p == pointer => Some(value),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn frag(v: Value) -> Value {
        v
    }

    #[test]
    fn json_deep_merge_and_replace() {
        let current = r#"{"model": "opus", "permissions": {"deny": ["x"]}, "keep": 1}"#;
        let fragment = frag(json!({
            "permissions": {"allow": ["Bash(cargo build:*)"]},
            "model": "sonnet"
        }));
        let out = merge_settings(Fmt::Json, Some(current), &fragment, &[], false).unwrap();
        let v: Value = serde_json::from_str(&out.content).unwrap();
        // "model" existed with a different value we never wrote -> conflict.
        assert_eq!(v["model"], "opus");
        assert_eq!(out.conflicts, vec!["/model"]);
        // Nested merge preserves sibling keys.
        assert_eq!(v["permissions"]["deny"][0], "x");
        assert_eq!(v["permissions"]["allow"][0], "Bash(cargo build:*)");
        assert_eq!(v["keep"], 1);
        assert_eq!(out.written.len(), 1);
    }

    #[test]
    fn json_three_way_replace_own_value() {
        // First deploy writes model=sonnet into an empty file.
        let out1 =
            merge_settings(Fmt::Json, None, &json!({"model": "sonnet"}), &[], false).unwrap();
        assert!(out1.conflicts.is_empty());
        // Redeploy with a new value: current == previous written -> replace.
        let out2 = merge_settings(
            Fmt::Json,
            Some(&out1.content),
            &json!({"model": "opus"}),
            &out1.written,
            false,
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out2.content).unwrap();
        assert_eq!(v["model"], "opus");
        assert!(out2.conflicts.is_empty());
        // User edits the value; redeploy without force keeps theirs.
        let user_edited = out2.content.replace("opus", "haiku");
        let out3 = merge_settings(
            Fmt::Json,
            Some(&user_edited),
            &json!({"model": "opus"}),
            &out2.written,
            false,
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out3.content).unwrap();
        assert_eq!(v["model"], "haiku");
        assert_eq!(out3.conflicts, vec!["/model"]);
        // --force wins.
        let out4 = merge_settings(
            Fmt::Json,
            Some(&user_edited),
            &json!({"model": "opus"}),
            &out2.written,
            true,
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out4.content).unwrap();
        assert_eq!(v["model"], "opus");
    }

    #[test]
    fn json_remove_guards_user_edits() {
        let out =
            merge_settings(Fmt::Json, None, &json!({"a": {"b": 1}, "c": 2}), &[], false).unwrap();
        // Removing restores an empty object -> pruned to {}.
        let removed = remove_settings(Fmt::Json, Some(&out.content), &out.written, false)
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(&removed.content).unwrap();
        assert_eq!(v, json!({}));

        // User changed a value we wrote: keep it on remove.
        let edited = out.content.replace('2', "99");
        let removed = remove_settings(Fmt::Json, Some(&edited), &out.written, false)
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(&removed.content).unwrap();
        assert_eq!(v["c"], 99);
        assert_eq!(removed.conflicts, vec!["/c"]);
    }

    #[test]
    fn marked_array_appends_and_removes() {
        let current = r#"{"hooks": {"Stop": [{"hooks": [{"command": "user-hook"}]}]}}"#;
        let fragment = json!({
            "hooks": {"Stop": [
                {"_aicore": "pkg/fmt-on-stop", "hooks": [{"command": "cargo fmt"}]}
            ]}
        });
        let out = merge_settings(Fmt::Json, Some(current), &fragment, &[], false).unwrap();
        let v: Value = serde_json::from_str(&out.content).unwrap();
        let stops = v["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stops.len(), 2, "user hook kept, ours appended");

        // Re-deploy: same marker replaces, no duplicates.
        let out2 = merge_settings(
            Fmt::Json,
            Some(&out.content),
            &fragment,
            &out.written,
            false,
        )
        .unwrap();
        let v: Value = serde_json::from_str(&out2.content).unwrap();
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 2);

        // Undeploy removes only ours.
        let removed = remove_settings(Fmt::Json, Some(&out2.content), &out2.written, false)
            .unwrap()
            .unwrap();
        let v: Value = serde_json::from_str(&removed.content).unwrap();
        let stops = v["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(stops.len(), 1);
        assert_eq!(stops[0]["hooks"][0]["command"], "user-hook");
    }

    #[test]
    fn marked_array_force_from_empty_previous_replaces_by_marker() {
        // Materialize-time composition path: previous=[] and force=true must
        // still replace same-marker entries instead of duplicating them.
        let fragment = json!({
            "hooks": {"Stop": [
                {"_aicore": "pkg/fmt-on-stop", "hooks": [{"command": "cargo fmt"}]}
            ]}
        });
        let out = merge_settings(Fmt::Json, None, &fragment, &[], true).unwrap();
        let out2 = merge_settings(Fmt::Json, Some(&out.content), &fragment, &[], true).unwrap();
        let v: Value = serde_json::from_str(&out2.content).unwrap();
        assert_eq!(v["hooks"]["Stop"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn toml_merge_preserves_comments() {
        let current = "# my precious comment\nmodel = \"gpt-5\"\n\n[projects.\"/home/x\"]\ntrust_level = \"trusted\" # inline note\n";
        let fragment = json!({"sandbox_mode": "workspace-write", "tui": {"theme": "dark"}});
        let out = merge_settings(Fmt::Toml, Some(current), &fragment, &[], false).unwrap();
        assert!(
            out.content.contains("# my precious comment"),
            "{}",
            out.content
        );
        assert!(out.content.contains("# inline note"), "{}", out.content);
        assert!(out.content.contains("sandbox_mode = \"workspace-write\""));
        assert!(out.content.contains("theme = \"dark\""));
        assert!(out.conflicts.is_empty());

        // Remove: comments still intact, our keys gone.
        let removed = remove_settings(Fmt::Toml, Some(&out.content), &out.written, false)
            .unwrap()
            .unwrap();
        assert!(removed.content.contains("# my precious comment"));
        assert!(!removed.content.contains("sandbox_mode"));
        assert!(!removed.content.contains("theme"), "{}", removed.content);
    }

    #[test]
    fn toml_conflict_keeps_user_value() {
        let current = "model = \"gpt-5\"\n";
        let out = merge_settings(
            Fmt::Toml,
            Some(current),
            &json!({"model": "o5"}),
            &[],
            false,
        )
        .unwrap();
        assert!(out.content.contains("gpt-5"));
        assert_eq!(out.conflicts, vec!["/model"]);
    }

    #[test]
    fn yaml_merge_round_trips() {
        let current = "theme:\n  dark: catppuccin\nsymbolPreset: nerd\n";
        let fragment =
            json!({"mcpServers": {"rust": {"command": "ra-mcp"}}, "theme": {"light": "latte"}});
        let out = merge_settings(Fmt::Yaml, Some(current), &fragment, &[], false).unwrap();
        let v: serde_yaml_ng::Value = serde_yaml_ng::from_str(&out.content).unwrap();
        assert_eq!(v["theme"]["dark"], "catppuccin");
        assert_eq!(v["theme"]["light"], "latte");
        assert_eq!(v["mcpServers"]["rust"]["command"], "ra-mcp");
        assert_eq!(v["symbolPreset"], "nerd");

        let removed = remove_settings(Fmt::Yaml, Some(&out.content), &out.written, false)
            .unwrap()
            .unwrap();
        let v: serde_yaml_ng::Value = serde_yaml_ng::from_str(&removed.content).unwrap();
        assert_eq!(v["theme"]["dark"], "catppuccin");
        assert!(v["theme"].get("light").is_none());
        assert!(v.get("mcpServers").is_none());
    }

    #[test]
    fn empty_file_creates_fragment_only() {
        let out = merge_settings(Fmt::Json, None, &json!({"a": 1}), &[], false).unwrap();
        let v: Value = serde_json::from_str(&out.content).unwrap();
        assert_eq!(v, json!({"a": 1}));
    }

    #[test]
    fn parse_to_value_round_trips_each_format() {
        let v = parse_to_value(Fmt::Json, r#"{"a": {"b": 1}}"#).unwrap();
        assert_eq!(v["a"]["b"], 1);
        assert_eq!(parse_to_value(Fmt::Json, "  ").unwrap(), json!({}));

        let v = parse_to_value(Fmt::Toml, "x = 1\n[tui]\ntheme = \"dark\"\n").unwrap();
        assert_eq!(v["x"], 1);
        assert_eq!(v["tui"]["theme"], "dark");

        let v = parse_to_value(Fmt::Yaml, "a:\n  b: 1\n").unwrap();
        assert_eq!(v["a"]["b"], 1);
        assert_eq!(parse_to_value(Fmt::Yaml, "").unwrap(), json!({}));
    }
}
