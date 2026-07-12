use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

use anyhow::{Context, Result};
use serde_json::{Value, json};

use crate::dirs::Dirs;

pub fn call(dirs: &Dirs, method: &str, params: Value, admin: bool) -> Result<Value> {
    let stream = UnixStream::connect(dirs.socket()).context("memory daemon is not running")?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let auth = if admin {
        std::fs::read_to_string(dirs.admin_token())
            .context("read memory administrator credential")?
            .trim()
            .to_string()
    } else {
        std::env::var("ACIDDOG_MEMORY_TOKEN")
            .context("no agent memory capability; this agent has no granted vaults")?
    };
    writeln!(
        writer,
        "{}",
        json!({"jsonrpc":"2.0","id":1,"method":method,"params":params,"auth":auth})
    )?;
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let value: Value = serde_json::from_str(&line)?;
    if let Some(error) = value.get("error") {
        anyhow::bail!(
            "{}",
            error["message"].as_str().unwrap_or("memory daemon error")
        );
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}
