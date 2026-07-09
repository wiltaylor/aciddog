use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

use anyhow::{Context, Result};

use super::registry;
use crate::dirs::Dirs;

pub fn rpc(
    dirs: &Dirs,
    session: Option<u32>,
    method: &str,
    params: Option<&str>,
    follow: bool,
) -> Result<()> {
    let entry = registry::pick(dirs, session)?;
    let stream = UnixStream::connect(&entry.socket)
        .with_context(|| format!("failed to connect to {}", entry.socket))?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);

    let params: serde_json::Value = match params {
        Some(p) => serde_json::from_str(p).context("params must be valid JSON")?,
        None => serde_json::json!({}),
    };
    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": method,
        "params": params,
    });
    writeln!(writer, "{request}")?;

    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let value: serde_json::Value = serde_json::from_str(&line)?;
        if let Some(err) = value.get("error").filter(|e| !e.is_null()) {
            anyhow::bail!(
                "rpc error {}: {}",
                err.get("code").and_then(|c| c.as_i64()).unwrap_or(0),
                err.get("message").and_then(|m| m.as_str()).unwrap_or("?")
            );
        }
        if value.get("id").is_some_and(|id| !id.is_null()) {
            println!("{}", serde_json::to_string_pretty(&value["result"])?);
            if !follow {
                break;
            }
        } else {
            // Notification.
            println!("{}", serde_json::to_string(&value)?);
        }
    }
    Ok(())
}

pub fn list_sessions(dirs: &Dirs) -> Result<()> {
    let sessions = registry::list(dirs)?;
    if sessions.is_empty() {
        println!("no running sessions");
        return Ok(());
    }
    println!("{:<8} {:<10} {:<28} CWD", "PID", "HARNESS", "STARTED");
    for s in sessions {
        println!(
            "{:<8} {:<10} {:<28} {}",
            s.pid, s.harness, s.started_at, s.cwd
        );
    }
    Ok(())
}
