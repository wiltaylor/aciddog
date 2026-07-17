use serde_json::Value;

/// Exit codes: the machine contract alongside stderr messages.
/// 0 = success, 2 = usage (clap's own).
pub const EXIT_API: i32 = 1;
pub const EXIT_AUTH: i32 = 3;
pub const EXIT_CONN: i32 = 4;

/// An error carrying its process exit code. `main` downcasts the anyhow chain
/// to find it; plain errors exit with [`EXIT_API`].
#[derive(Debug)]
pub struct CodedError {
    pub code: i32,
    pub msg: String,
}

impl std::fmt::Display for CodedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl std::error::Error for CodedError {}

pub fn coded(code: i32, msg: impl Into<String>) -> anyhow::Error {
    anyhow::Error::new(CodedError {
        code,
        msg: msg.into(),
    })
}

/// Pretty-print a JSON payload to stdout (the `--json` contract: the unwrapped
/// forge `data` / raw bridge body, never the envelope).
pub fn print_json(v: &Value) {
    match serde_json::to_string_pretty(v) {
        Ok(s) => println!("{s}"),
        Err(_) => println!("{v}"),
    }
}

/// Render rows as aligned columns (the aciddog-env `templates` style).
pub fn print_table(headers: &[&str], rows: &[Vec<String>]) {
    let mut widths: Vec<usize> = headers.iter().map(|h| h.len()).collect();
    for row in rows {
        for (i, cell) in row.iter().enumerate() {
            if i < widths.len() {
                widths[i] = widths[i].max(cell.len());
            }
        }
    }
    let line = |cells: Vec<&str>| {
        let mut out = String::new();
        for (i, cell) in cells.iter().enumerate() {
            if i > 0 {
                out.push_str("  ");
            }
            if i + 1 == cells.len() {
                out.push_str(cell);
            } else {
                out.push_str(&format!("{cell:<w$}", w = widths[i]));
            }
        }
        out
    };
    println!("{}", line(headers.to_vec()));
    for row in rows {
        println!("{}", line(row.iter().map(|s| s.as_str()).collect()));
    }
}

/// Best-effort string field from a JSON object.
pub fn str_field(v: &Value, key: &str) -> String {
    match v.get(key) {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(other) => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coded_error_downcasts() {
        let e = coded(EXIT_AUTH, "nope");
        assert_eq!(e.downcast_ref::<CodedError>().unwrap().code, EXIT_AUTH);
    }

    #[test]
    fn str_field_handles_shapes() {
        let v = serde_json::json!({"a": "x", "b": 3, "c": null});
        assert_eq!(str_field(&v, "a"), "x");
        assert_eq!(str_field(&v, "b"), "3");
        assert_eq!(str_field(&v, "c"), "");
        assert_eq!(str_field(&v, "d"), "");
    }
}
