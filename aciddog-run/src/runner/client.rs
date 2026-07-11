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

pub fn list_sessions(dirs: &Dirs, json_output: bool) -> Result<()> {
    let sessions = registry::list(dirs)?;
    if json_output {
        let rows: Vec<_> = sessions
            .iter()
            .map(|s| {
                let info = session_info(s);
                serde_json::json!({
                    "pid": s.pid,
                    "harness": s.harness,
                    "cwd": s.cwd,
                    "socket": s.socket,
                    "started_at": s.started_at,
                    "version": s.aciddog_run_version,
                    "state": info.as_ref().and_then(|v| v["state"].as_str()),
                    "attachments": info.as_ref().and_then(|v| v["attachments"].as_u64()),
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({"sessions":rows}))?
        );
        return Ok(());
    }
    if sessions.is_empty() {
        println!("no running sessions");
        return Ok(());
    }
    println!(
        "{:<8} {:<10} {:<8} {:<28} CWD",
        "PID", "HARNESS", "ATTACHED", "STARTED"
    );
    for s in sessions {
        let attached = session_info(&s)
            .and_then(|v| v["attachments"].as_u64())
            .map_or_else(|| "?".into(), |n| n.to_string());
        println!(
            "{:<8} {:<10} {:<8} {:<28} {}",
            s.pid, s.harness, attached, s.started_at, s.cwd
        );
    }
    Ok(())
}

fn session_info(entry: &registry::SessionEntry) -> Option<serde_json::Value> {
    let stream = UnixStream::connect(&entry.socket).ok()?;
    stream
        .set_read_timeout(Some(std::time::Duration::from_millis(250)))
        .ok()?;
    let mut writer = stream.try_clone().ok()?;
    writeln!(
        writer,
        "{}",
        serde_json::json!({
            "jsonrpc":"2.0", "id":1, "method":"session.info", "params":{}
        })
    )
    .ok()?;
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).ok()?;
    let value = serde_json::from_str::<serde_json::Value>(&line).ok()?;
    value["result"].as_object()?;
    Some(value["result"].clone())
}
