use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::time::Duration;

/// `aciddog-run _hook <harness> <event>` — invoked by harness hooks. Reads the
/// hook payload JSON from stdin, sends one `hook.event` to the session
/// socket named by $ACIDDOG_RUN_SOCKET, and always exits 0 so a broken socket
/// never breaks the harness. Must stay a no-op-on-failure fast path.
pub fn run(harness: &str, event: &str) -> i32 {
    let Some(socket) = std::env::var_os("ACIDDOG_RUN_SOCKET") else {
        return 0; // Not inside an aciddog-run session: inert.
    };

    let mut payload = String::new();
    // Hook payload arrives on stdin (may be empty or absent).
    let _ = std::io::stdin().take(1 << 20).read_to_string(&mut payload);
    let payload_json: serde_json::Value =
        serde_json::from_str(&payload).unwrap_or(serde_json::Value::Null);

    let request = serde_json::json!({
        "jsonrpc": "2.0",
        "id": null,
        "method": "hook.event",
        "params": { "harness": harness, "event": event, "payload": payload_json },
    });

    let _ = (|| -> std::io::Result<()> {
        let stream = UnixStream::connect(socket)?;
        stream.set_write_timeout(Some(Duration::from_millis(300)))?;
        let mut w = &stream;
        writeln!(w, "{request}")?;
        Ok(())
    })();

    0
}
