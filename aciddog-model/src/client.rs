//! CLI client over the daemon socket. All calls are administrator calls
//! authenticated with the admin token file.

use std::io::{BufRead, BufReader, Write};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use crate::dirs::Dirs;

fn call(dirs: &Dirs, method: &str, params: Value) -> Result<Value> {
    let stream = std::os::unix::net::UnixStream::connect(dirs.socket())
        .context("model daemon is not running")?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let auth = std::fs::read_to_string(dirs.admin_token())?
        .trim()
        .to_string();
    writeln!(
        writer,
        "{}",
        json!({"id":1,"method":method,"params":params,"auth":auth})
    )?;
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let value: Value = serde_json::from_str(&line)?;
    if let Some(error) = value.get("error") {
        bail!("{}", error["message"].as_str().unwrap_or("daemon error"))
    }
    Ok(value.get("result").cloned().unwrap_or(Value::Null))
}

pub fn print_call(dirs: &Dirs, method: &str, params: Option<&str>) -> Result<()> {
    let p = params
        .map(serde_json::from_str)
        .transpose()?
        .unwrap_or_else(|| json!({}));
    println!("{}", serde_json::to_string_pretty(&call(dirs, method, p)?)?);
    Ok(())
}
