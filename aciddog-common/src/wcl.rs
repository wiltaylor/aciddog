use wcl_lang::Value;

/// A WCL scalar as a string (any string-ish variant).
pub fn value_as_string(v: &Value) -> Option<String> {
    match v {
        Value::Utf8(s) | Value::Ascii(s) | Value::Identifier(s) | Value::Symbol(s) => {
            Some(s.clone())
        }
        _ => None,
    }
}

/// A WCL scalar as a bool.
pub fn value_as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

/// A WCL scalar as a u64 (any non-negative integer variant).
pub fn value_as_u64(v: &Value) -> Option<u64> {
    match v {
        Value::I8(n) => u64::try_from(*n).ok(),
        Value::I16(n) => u64::try_from(*n).ok(),
        Value::I32(n) => u64::try_from(*n).ok(),
        Value::I64(n) => u64::try_from(*n).ok(),
        Value::I128(n) => u64::try_from(*n).ok(),
        Value::Isize(n) => u64::try_from(*n).ok(),
        Value::U8(n) => Some(u64::from(*n)),
        Value::U16(n) => Some(u64::from(*n)),
        Value::U32(n) => Some(u64::from(*n)),
        Value::U64(n) => Some(*n),
        Value::U128(n) => u64::try_from(*n).ok(),
        Value::Usize(n) => u64::try_from(*n).ok(),
        _ => None,
    }
}
