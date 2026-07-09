//! YAML merging for omp's config.yml. Round-trips through serde_json::Value
//! (no maintained comment-preserving YAML editor exists), so comments in the
//! target file are lost — the deploy engine warns once per file.

use anyhow::{Context, Result};
use serde_json::Value;

use super::{MergeOutcome, Written};

fn to_json(current: Option<&str>) -> Result<Value> {
    match current {
        Some(s) if !s.trim().is_empty() => {
            let y: serde_yaml_ng::Value =
                serde_yaml_ng::from_str(s).context("target settings file is not valid YAML")?;
            serde_json::to_value(y).context("YAML did not convert to JSON")
        }
        _ => Ok(Value::Object(Default::default())),
    }
}

fn to_yaml_string(root: &Value) -> Result<String> {
    serde_yaml_ng::to_string(root).context("failed to serialize YAML")
}

pub fn merge(
    current: Option<&str>,
    fragment: &Value,
    previous: &[Written],
    force: bool,
) -> Result<MergeOutcome> {
    let mut root = to_json(current)?;
    let (written, conflicts) = super::json::merge_value(&mut root, fragment, previous, force)?;
    Ok(MergeOutcome {
        content: to_yaml_string(&root)?,
        written,
        conflicts,
    })
}

pub fn remove(current: &str, written: &[Written], force: bool) -> Result<MergeOutcome> {
    let mut root = to_json(Some(current))?;
    let conflicts = super::json::remove_value(&mut root, written, force);
    Ok(MergeOutcome {
        content: to_yaml_string(&root)?,
        written: vec![],
        conflicts,
    })
}
