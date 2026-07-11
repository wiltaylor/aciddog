use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

use anyhow::{Context, Result};
use serde_json::Value;

use crate::dirs::Dirs;

/// Blocking NDJSON JSON-RPC client used by every non-daemon CLI subcommand.
pub struct Client {
    writer: UnixStream,
    reader: BufReader<UnixStream>,
    next_id: u64,
}

impl Client {
    pub fn connect(dirs: &Dirs) -> Result<Client> {
        let path = dirs.socket_path();
        let stream = UnixStream::connect(&path).map_err(|e| {
            anyhow::anyhow!(
                "daemon not running — start it with 'aciddog-task daemon' ({}: {e})",
                path.display()
            )
        })?;
        let writer = stream.try_clone()?;
        Ok(Client {
            writer,
            reader: BufReader::new(stream),
            next_id: 1,
        })
    }

    /// Call a method and return its result, skipping any interleaved
    /// notifications.
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        let request = serde_json::json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        });
        writeln!(self.writer, "{request}")?;

        let mut line = String::new();
        loop {
            line.clear();
            if self.reader.read_line(&mut line)? == 0 {
                anyhow::bail!("daemon closed the connection");
            }
            let value: Value = serde_json::from_str(&line)
                .with_context(|| format!("bad response line: {line}"))?;
            if value.get("id").and_then(Value::as_u64) != Some(id) {
                continue; // notification or stale response
            }
            if let Some(err) = value.get("error").filter(|e| !e.is_null()) {
                anyhow::bail!(
                    "{} (rpc error {})",
                    err.get("message").and_then(Value::as_str).unwrap_or("?"),
                    err.get("code").and_then(Value::as_i64).unwrap_or(0),
                );
            }
            return Ok(value.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    /// Subscribe and hand every `event` notification to `on_event`, forever
    /// (until the daemon goes away).
    pub fn watch(mut self, on_event: impl Fn(&Value)) -> Result<()> {
        self.call("subscribe", serde_json::json!({}))?;
        let mut line = String::new();
        loop {
            line.clear();
            if self.reader.read_line(&mut line)? == 0 {
                anyhow::bail!("daemon closed the connection");
            }
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if value.get("method").and_then(Value::as_str) == Some("event") {
                on_event(&value["params"]);
            }
        }
    }
}
