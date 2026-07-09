use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::{
    Decision, MergeOutcome, Written, WrittenKind, decide, is_marked_array, leaves, marker_of,
    pointer_of, previous_replace,
};

pub fn merge(
    current: Option<&str>,
    fragment: &Value,
    previous: &[Written],
    force: bool,
) -> Result<MergeOutcome> {
    let mut root: Value = match current {
        Some(s) if !s.trim().is_empty() => {
            serde_json::from_str(s).context("target settings file is not valid JSON")?
        }
        _ => json!({}),
    };
    let outcome = merge_value(&mut root, fragment, previous, force)?;
    Ok(MergeOutcome {
        content: serde_json::to_string_pretty(&root)? + "\n",
        written: outcome.0,
        conflicts: outcome.1,
    })
}

/// Shared by json and yaml (which round-trips through Value).
pub(crate) fn merge_value(
    root: &mut Value,
    fragment: &Value,
    previous: &[Written],
    force: bool,
) -> Result<(Vec<Written>, Vec<String>)> {
    let mut written = Vec::new();
    let mut conflicts = Vec::new();

    for (path, new) in leaves(fragment) {
        let pointer = pointer_of(&path);
        if is_marked_array(new) {
            let entries = new.as_array().unwrap().clone();
            let slot = ensure_path(root, &path)?;
            match slot {
                Value::Array(arr) => {
                    // Replace same-marker entries, append the rest.
                    let markers: Vec<&str> = entries.iter().filter_map(marker_of).collect();
                    arr.retain(|e| marker_of(e).is_none_or(|m| !markers.contains(&m)));
                    arr.extend(entries.iter().cloned());
                }
                empty @ (Value::Null | Value::Object(_)) if is_empty(empty) => {
                    *empty = Value::Array(entries.clone());
                }
                other => {
                    // Existing non-array value: honour the guard.
                    match decide(
                        Some(other),
                        previous_replace(previous, &pointer),
                        new,
                        force,
                    ) {
                        Decision::Write => *other = Value::Array(entries.clone()),
                        Decision::Conflict => {
                            conflicts.push(pointer);
                            continue;
                        }
                    }
                }
            }
            written.push(Written {
                pointer,
                kind: WrittenKind::AppendMarked { entries },
            });
        } else {
            let cur = root.pointer(&pointer);
            match decide(cur, previous_replace(previous, &pointer), new, force) {
                Decision::Conflict => conflicts.push(pointer),
                Decision::Write => {
                    let slot = ensure_path(root, &path)?;
                    *slot = new.clone();
                    written.push(Written {
                        pointer,
                        kind: WrittenKind::Replace { value: new.clone() },
                    });
                }
            }
        }
    }
    Ok((written, conflicts))
}

pub fn remove(current: &str, written: &[Written], force: bool) -> Result<MergeOutcome> {
    let mut root: Value =
        serde_json::from_str(current).context("target settings file is not valid JSON")?;
    let conflicts = remove_value(&mut root, written, force);
    Ok(MergeOutcome {
        content: serde_json::to_string_pretty(&root)? + "\n",
        written: vec![],
        conflicts,
    })
}

pub(crate) fn remove_value(root: &mut Value, written: &[Written], force: bool) -> Vec<String> {
    let mut conflicts = Vec::new();
    for w in written {
        match &w.kind {
            WrittenKind::Replace { value } => {
                let cur = root.pointer(&w.pointer);
                match cur {
                    None => {}
                    Some(cur) if cur == value || force => remove_pointer(root, &w.pointer),
                    Some(_) => conflicts.push(w.pointer.clone()),
                }
            }
            WrittenKind::AppendMarked { entries } => {
                let markers: Vec<&str> = entries.iter().filter_map(marker_of).collect();
                if let Some(Value::Array(arr)) = root.pointer_mut(&w.pointer) {
                    arr.retain(|e| marker_of(e).is_none_or(|m| !markers.contains(&m)));
                    if arr.is_empty() {
                        remove_pointer(root, &w.pointer);
                    }
                }
            }
        }
    }
    prune_empty_objects(root);
    conflicts
}

fn is_empty(v: &Value) -> bool {
    match v {
        Value::Null => true,
        Value::Object(m) => m.is_empty(),
        _ => false,
    }
}

/// Walk/create the object spine down to the leaf slot.
fn ensure_path<'a>(root: &'a mut Value, path: &[String]) -> Result<&'a mut Value> {
    let mut cur = root;
    for seg in path {
        if !cur.is_object() {
            *cur = json!({});
        }
        cur = cur
            .as_object_mut()
            .unwrap()
            .entry(seg.clone())
            .or_insert(Value::Null);
    }
    Ok(cur)
}

fn remove_pointer(root: &mut Value, pointer: &str) {
    let Some((parent_ptr, key)) = pointer.rsplit_once('/') else {
        return;
    };
    let key = key.replace("~1", "/").replace("~0", "~");
    let parent = if parent_ptr.is_empty() {
        Some(root)
    } else {
        root.pointer_mut(parent_ptr)
    };
    if let Some(Value::Object(map)) = parent {
        map.remove(&key);
    }
}

/// Drop object keys whose value became an empty object after removal.
fn prune_empty_objects(v: &mut Value) -> bool {
    match v {
        Value::Object(map) => {
            let keys: Vec<String> = map.keys().cloned().collect();
            for k in keys {
                if prune_empty_objects(map.get_mut(&k).unwrap()) {
                    map.remove(&k);
                }
            }
            map.is_empty()
        }
        _ => false,
    }
}
