//! The host side of the script API: everything screen/keys/state functions
//! need, behind one trait so handler automation (in-process) and
//! `aciddog-run script run` (remote over the socket) share the same script-facing
//! surface.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

use crate::runner::emu::Emulator;
use crate::runner::keys::key_to_bytes;
use crate::runner::state::{AgentState, SignalClass, StateSignal, StateSnapshot};

#[derive(Debug, Clone)]
pub enum KeyItem {
    Key(String),
    Text(String),
    Paste(String),
}

pub trait ScriptHost: Send + Sync {
    /// Full visible screen as text rows.
    fn screen_rows(&self) -> Result<Vec<String>, String>;
    /// The bottom `n` rows (where prompts, spinners and dialogs live).
    fn bottom_rows(&self, n: u16) -> Result<Vec<String>, String>;
    fn send(&self, items: &[KeyItem]) -> Result<(), String>;
    /// Current agent state as its wire name ("idle", "working", ...).
    fn state(&self) -> Result<String, String>;
    /// Report an authoritative state observation from the script.
    fn report(&self, state: AgentState) -> Result<(), String>;
    /// The session's exit code once the child is gone.
    fn exited(&self) -> Option<i32>;
}

/// Late-binding host handle. Handler contexts are built before the PTY and
/// emulator exist; screen/keys/state closures capture this and error until
/// `bind` is called.
#[derive(Clone, Default)]
pub struct LateHost(Arc<OnceLock<Arc<dyn ScriptHost>>>);

impl LateHost {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn bound(host: Arc<dyn ScriptHost>) -> Self {
        let late = Self::default();
        late.bind(host);
        late
    }

    pub fn bind(&self, host: Arc<dyn ScriptHost>) {
        let _ = self.0.set(host);
    }

    pub fn get(&self) -> Result<&Arc<dyn ScriptHost>, String> {
        self.0
            .get()
            .ok_or_else(|| "session io not available yet (launch phase)".to_string())
    }
}

/// In-process host: direct access to the live session's emulator and PTY.
pub struct SessionIoHost {
    pub emu: Arc<Mutex<Emulator>>,
    pub pty_writer: Arc<Mutex<Box<dyn Write + Send>>>,
    pub signals_tx: tokio::sync::mpsc::Sender<StateSignal>,
    pub state_rx: tokio::sync::watch::Receiver<StateSnapshot>,
    pub exited_rx: tokio::sync::watch::Receiver<Option<i32>>,
}

pub fn state_name(state: AgentState) -> String {
    match serde_json::to_value(state) {
        Ok(serde_json::Value::String(s)) => s,
        _ => "unknown".to_string(),
    }
}

impl ScriptHost for SessionIoHost {
    fn screen_rows(&self) -> Result<Vec<String>, String> {
        Ok(self.emu.lock().unwrap().bottom_rows(u16::MAX))
    }

    fn bottom_rows(&self, n: u16) -> Result<Vec<String>, String> {
        Ok(self.emu.lock().unwrap().bottom_rows(n))
    }

    fn send(&self, items: &[KeyItem]) -> Result<(), String> {
        let app_cursor = self.emu.lock().unwrap().application_cursor();
        // Pre-translate so a bad key name fails before any bytes hit the PTY.
        let mut chunks: Vec<Vec<u8>> = Vec::with_capacity(items.len());
        for item in items {
            match item {
                KeyItem::Key(name) => chunks.push(
                    key_to_bytes(name, app_cursor)
                        .ok_or_else(|| format!("unknown key name: {name}"))?,
                ),
                KeyItem::Text(text) => chunks.push(text.as_bytes().to_vec()),
                KeyItem::Paste(paste) => {
                    let mut bytes = b"\x1b[200~".to_vec();
                    bytes.extend_from_slice(paste.as_bytes());
                    bytes.extend_from_slice(b"\x1b[201~");
                    chunks.push(bytes);
                }
            }
        }
        {
            let mut w = self.pty_writer.lock().unwrap();
            for chunk in &chunks {
                w.write_all(chunk)
                    .and_then(|_| w.flush())
                    .map_err(|e| format!("pty write failed: {e}"))?;
            }
        }
        // Nudge the state engine like keys.send does: input while blocked
        // usually answers the question. try_send: never block a runtime
        // thread; a dropped nudge self-corrects on the next signal.
        let _ = self.signals_tx.try_send(StateSignal::Input);
        Ok(())
    }

    fn state(&self) -> Result<String, String> {
        Ok(state_name(self.state_rx.borrow().state))
    }

    fn report(&self, state: AgentState) -> Result<(), String> {
        self.signals_tx
            .try_send(StateSignal::Proposal {
                source: "script:automation".to_string(),
                proposed: state,
                class: SignalClass::Authoritative,
                detail: None,
            })
            .map_err(|e| format!("state engine unavailable: {e}"))
    }

    fn exited(&self) -> Option<i32> {
        *self.exited_rx.borrow()
    }
}

/// Remote host for `aciddog-run script run`: the same script API over a live
/// session's JSON-RPC socket. One connection per call — robust against the
/// session going away mid-script.
pub struct RpcHost {
    socket: PathBuf,
}

impl RpcHost {
    pub fn new(socket: PathBuf) -> Self {
        RpcHost { socket }
    }

    fn call(&self, method: &str, params: serde_json::Value) -> Result<serde_json::Value, String> {
        let stream = std::os::unix::net::UnixStream::connect(&self.socket)
            .map_err(|e| format!("session socket unavailable: {e}"))?;
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(10)))
            .map_err(|e| e.to_string())?;
        let mut writer = stream.try_clone().map_err(|e| e.to_string())?;
        let request =
            serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
        writeln!(writer, "{request}").map_err(|e| format!("rpc write failed: {e}"))?;
        let mut line = String::new();
        BufReader::new(stream)
            .read_line(&mut line)
            .map_err(|e| format!("rpc read failed: {e}"))?;
        let response: serde_json::Value =
            serde_json::from_str(&line).map_err(|e| format!("bad rpc response: {e}"))?;
        if let Some(err) = response.get("error").filter(|e| !e.is_null()) {
            return Err(format!(
                "rpc error from {method}: {}",
                err.get("message")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("?")
            ));
        }
        Ok(response["result"].clone())
    }

    fn lines(&self) -> Result<Vec<String>, String> {
        let snap = self.call("screen.get", serde_json::json!({}))?;
        Ok(snap["lines"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|l| l.as_str().unwrap_or_default().to_string())
                    .collect()
            })
            .unwrap_or_default())
    }
}

impl ScriptHost for RpcHost {
    fn screen_rows(&self) -> Result<Vec<String>, String> {
        self.lines()
    }

    fn bottom_rows(&self, n: u16) -> Result<Vec<String>, String> {
        let lines = self.lines()?;
        let start = lines.len().saturating_sub(n as usize);
        Ok(lines[start..].to_vec())
    }

    fn send(&self, items: &[KeyItem]) -> Result<(), String> {
        let input: Vec<serde_json::Value> = items
            .iter()
            .map(|item| match item {
                KeyItem::Key(k) => serde_json::json!({"key": k}),
                KeyItem::Text(t) => serde_json::json!({"text": t}),
                KeyItem::Paste(p) => serde_json::json!({"paste": p}),
            })
            .collect();
        self.call("keys.send", serde_json::json!({"input": input}))?;
        Ok(())
    }

    fn state(&self) -> Result<String, String> {
        let snap = self.call("state.get", serde_json::json!({}))?;
        snap["state"]
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| "state.get returned no state".to_string())
    }

    fn report(&self, state: AgentState) -> Result<(), String> {
        self.call(
            "state.report",
            serde_json::json!({"source": "script:cli", "state": state_name(state)}),
        )?;
        Ok(())
    }

    fn exited(&self) -> Option<i32> {
        // The socket disappears with the session; a failed connect is the
        // remote signal for "gone" (the exit code is not observable here).
        match std::os::unix::net::UnixStream::connect(&self.socket) {
            Ok(_) => None,
            Err(_) => Some(-1),
        }
    }
}
