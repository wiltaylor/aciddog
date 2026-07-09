//! `serde_json::Value` ↔ `DynValue` conversion. wscript-std keeps its own
//! converters `pub(crate)`, so hook payloads and signal details cross
//! through this mirror.

use wscript::std_modules::DynValue;

pub fn to_dyn(v: &serde_json::Value) -> DynValue {
    match v {
        serde_json::Value::Null => DynValue::Null,
        serde_json::Value::Bool(b) => DynValue::Bool(*b),
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                DynValue::Int(i)
            } else {
                DynValue::Float(n.as_f64().unwrap_or(f64::NAN))
            }
        }
        serde_json::Value::String(s) => DynValue::String(s.clone()),
        serde_json::Value::Array(items) => DynValue::List(items.iter().map(to_dyn).collect()),
        serde_json::Value::Object(entries) => DynValue::Map(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), to_dyn(v)))
                .collect(),
        ),
    }
}

pub fn to_serde(v: &DynValue) -> serde_json::Value {
    match v {
        DynValue::Null => serde_json::Value::Null,
        DynValue::Bool(b) => serde_json::Value::Bool(*b),
        DynValue::Int(n) => serde_json::Value::Number((*n).into()),
        DynValue::Float(f) => serde_json::Number::from_f64(*f)
            .map(serde_json::Value::Number)
            .unwrap_or(serde_json::Value::Null),
        DynValue::String(s) => serde_json::Value::String(s.clone()),
        DynValue::List(items) => serde_json::Value::Array(items.iter().map(to_serde).collect()),
        DynValue::Map(entries) => serde_json::Value::Object(
            entries
                .iter()
                .map(|(k, v)| (k.clone(), to_serde(v)))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips() {
        let v = serde_json::json!({
            "s": "text", "i": 42, "f": 1.5, "b": true, "n": null,
            "list": [1, "two", {"k": false}],
        });
        assert_eq!(to_serde(&to_dyn(&v)), v);
    }
}
