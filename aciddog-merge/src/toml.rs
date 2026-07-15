//! TOML merging via toml_edit: comments and formatting outside the touched
//! keys survive. Only Replace-leaf semantics — marked-array append is a
//! claude (JSON) concern.

use anyhow::{Context, Result, bail};
use serde_json::Value;
use toml_edit::{DocumentMut, Item, value as tvalue};

use super::{
    Decision, MergeOutcome, Written, WrittenKind, decide, leaves, pointer_of, previous_replace,
};

pub fn merge(
    current: Option<&str>,
    fragment: &Value,
    previous: &[Written],
    force: bool,
) -> Result<MergeOutcome> {
    let mut doc: DocumentMut = current
        .unwrap_or("")
        .parse()
        .context("target settings file is not valid TOML")?;

    let mut written = Vec::new();
    let mut conflicts = Vec::new();
    for (path, new) in leaves(fragment) {
        let pointer = pointer_of(&path);
        let cur = get_path(&doc, &path);
        match decide(
            cur.as_ref(),
            previous_replace(previous, &pointer),
            new,
            force,
        ) {
            Decision::Conflict => conflicts.push(pointer),
            Decision::Write => {
                set_path(&mut doc, &path, new)?;
                written.push(Written {
                    pointer,
                    kind: WrittenKind::Replace { value: new.clone() },
                });
            }
        }
    }
    Ok(MergeOutcome {
        content: doc.to_string(),
        written,
        conflicts,
    })
}

pub fn remove(current: &str, written: &[Written], force: bool) -> Result<MergeOutcome> {
    let mut doc: DocumentMut = current
        .parse()
        .context("target settings file is not valid TOML")?;
    let mut conflicts = Vec::new();
    for w in written {
        let WrittenKind::Replace { value } = &w.kind else {
            continue;
        };
        let path = pointer_segments(&w.pointer);
        match get_path(&doc, &path) {
            None => {}
            Some(cur) if &cur == value || force => remove_path(&mut doc, &path),
            Some(_) => conflicts.push(w.pointer.clone()),
        }
    }
    Ok(MergeOutcome {
        content: doc.to_string(),
        written: vec![],
        conflicts,
    })
}

/// Parse a whole TOML document into a JSON value (for fragment-style reads).
pub(crate) fn parse_to_json(content: &str) -> Result<Value> {
    let doc: DocumentMut = content.parse().context("content is not valid TOML")?;
    item_to_json(doc.as_item()).context("TOML did not convert to JSON")
}

fn pointer_segments(pointer: &str) -> Vec<String> {
    pointer
        .split('/')
        .skip(1)
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect()
}

fn get_path(doc: &DocumentMut, path: &[String]) -> Option<Value> {
    let mut item: &Item = doc.as_item();
    for seg in path {
        item = item.as_table_like()?.get(seg)?;
    }
    item_to_json(item)
}

fn item_to_json(item: &Item) -> Option<Value> {
    match item {
        Item::Value(v) => toml_value_to_json(v),
        Item::Table(t) => {
            let mut map = serde_json::Map::new();
            for (k, v) in t.iter() {
                map.insert(k.to_string(), item_to_json(v)?);
            }
            Some(Value::Object(map))
        }
        Item::ArrayOfTables(tables) => {
            let mut arr = Vec::new();
            for t in tables.iter() {
                let mut map = serde_json::Map::new();
                for (k, v) in t.iter() {
                    map.insert(k.to_string(), item_to_json(v)?);
                }
                arr.push(Value::Object(map));
            }
            Some(Value::Array(arr))
        }
        Item::None => None,
    }
}

fn toml_value_to_json(v: &toml_edit::Value) -> Option<Value> {
    use toml_edit::Value as T;
    Some(match v {
        T::String(s) => Value::String(s.value().clone()),
        T::Integer(i) => Value::Number((*i.value()).into()),
        T::Float(f) => serde_json::Number::from_f64(*f.value()).map(Value::Number)?,
        T::Boolean(b) => Value::Bool(*b.value()),
        T::Datetime(d) => Value::String(d.value().to_string()),
        T::Array(a) => Value::Array(a.iter().filter_map(toml_value_to_json).collect()),
        T::InlineTable(t) => {
            let mut map = serde_json::Map::new();
            for (k, v) in t.iter() {
                map.insert(k.to_string(), toml_value_to_json(v)?);
            }
            Value::Object(map)
        }
    })
}

fn json_to_toml_value(v: &Value) -> Result<toml_edit::Value> {
    use toml_edit::Value as T;
    Ok(match v {
        Value::String(s) => T::from(s.as_str()),
        Value::Bool(b) => T::from(*b),
        Value::Number(n) if n.is_i64() => T::from(n.as_i64().unwrap()),
        Value::Number(n) if n.is_u64() => T::from(n.as_u64().unwrap() as i64),
        Value::Number(n) => T::from(n.as_f64().unwrap_or(0.0)),
        Value::Array(items) => {
            let mut arr = toml_edit::Array::new();
            for i in items {
                arr.push(json_to_toml_value(i)?);
            }
            T::Array(arr)
        }
        Value::Object(map) => {
            let mut table = toml_edit::InlineTable::new();
            for (k, v) in map {
                table.insert(k, json_to_toml_value(v)?);
            }
            T::InlineTable(table)
        }
        Value::Null => bail!("cannot write null into TOML"),
    })
}

fn set_path(doc: &mut DocumentMut, path: &[String], new: &Value) -> Result<()> {
    let Some((leaf, parents)) = path.split_last() else {
        bail!("empty settings path");
    };
    let mut item: &mut Item = doc.as_item_mut();
    for seg in parents {
        let table = item
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("cannot descend into non-table '{seg}'"))?;
        if !table.contains_key(seg) {
            let mut t = toml_edit::Table::new();
            t.set_implicit(true);
            table.insert(seg, Item::Table(t));
        }
        item = table.get_mut(seg).unwrap();
    }
    let table = item
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("cannot set key '{leaf}' on non-table"))?;
    table.insert(leaf, tvalue(json_to_toml_value(new)?));
    Ok(())
}

fn remove_path(doc: &mut DocumentMut, path: &[String]) {
    let Some((leaf, parents)) = path.split_last() else {
        return;
    };
    let mut item: &mut Item = doc.as_item_mut();
    for seg in parents {
        let Some(t) = item.as_table_mut() else { return };
        let Some(next) = t.get_mut(seg) else { return };
        item = next;
    }
    if let Some(t) = item.as_table_mut() {
        t.remove(leaf);
    }
    // Prune now-empty implicit parent tables.
    prune(doc.as_table_mut(), path);
}

fn prune(table: &mut toml_edit::Table, path: &[String]) {
    if path.len() <= 1 {
        return;
    }
    let seg = &path[0];
    if let Some(Item::Table(child)) = table.get_mut(seg).map(|i| &mut *i) {
        prune(child, &path[1..]);
        if child.is_empty() {
            table.remove(seg);
        }
    }
}
