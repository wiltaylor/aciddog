//! `webui` — a tiny CLI agents (and any program) use to drive the web-herdr UI.
//!
//!   webui open <url>     open <url> as a web tab in the caller's workspace
//!
//! It talks to the bridge's local agent socket ($WEBUI_AGENT_SOCK, default
//! ~/.webui/agent.sock). Also usable as the default browser: `webui open <url>`.

use std::io::Write;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("open") => {
            let Some(url) = args.get(1) else {
                eprintln!("usage: webui open <url>");
                std::process::exit(2);
            };
            let workspace_id = std::env::var("HERDR_WORKSPACE_ID").unwrap_or_default();
            let msg = format!(
                "{{\"cmd\":\"open_url\",\"workspace_id\":{},\"url\":{}}}\n",
                json_str(&workspace_id),
                json_str(url),
            );
            match send(&msg) {
                Ok(()) => println!("opened {url} in the web UI"),
                Err(e) => {
                    eprintln!("webui: {e}");
                    std::process::exit(1);
                }
            }
        }
        _ => {
            eprintln!("usage: webui open <url>");
            std::process::exit(2);
        }
    }
}

fn socket_path() -> PathBuf {
    if let Ok(p) = std::env::var("WEBUI_AGENT_SOCK") {
        if !p.trim().is_empty() {
            return PathBuf::from(p);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".into());
    PathBuf::from(home).join(".webui").join("agent.sock")
}

fn send(msg: &str) -> Result<(), String> {
    let path = socket_path();
    let mut stream = UnixStream::connect(&path)
        .map_err(|e| format!("cannot reach the web UI at {} ({e})", path.display()))?;
    stream
        .write_all(msg.as_bytes())
        .map_err(|e| format!("write failed: {e}"))?;
    Ok(())
}

/// Minimal JSON string encoding (avoids pulling serde into the CLI).
fn json_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
