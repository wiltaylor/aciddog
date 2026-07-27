use std::io::Write;

use serde_json::{Value, json};

use super::rpc::RpcError;
use super::session::SessionShared;
use super::state::StateSignal;

/// Translate a key name (xterm conventions, emacs-ish modifier grammar) to
/// the byte sequence a terminal would send. `app_cursor` selects the DECCKM
/// variant for arrows/Home/End.
pub fn key_to_bytes(name: &str, app_cursor: bool) -> Option<Vec<u8>> {
    // Modifier grammar: C-x, M-x, S-Tab, C-Up, C-M-x ...
    let mut ctrl = false;
    let mut meta = false;
    let mut shift = false;
    let mut rest = name;
    loop {
        if let Some(r) = rest.strip_prefix("C-") {
            ctrl = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("M-") {
            meta = true;
            rest = r;
        } else if let Some(r) = rest.strip_prefix("S-") {
            shift = true;
            rest = r;
        } else {
            break;
        }
    }

    // xterm modifier parameter: 1 + (shift=1) + (meta=2) + (ctrl=4)
    let modparam = 1 + (shift as u8) + ((meta as u8) << 1) + ((ctrl as u8) << 2);
    let csi_mod = |base: char| -> Vec<u8> {
        if modparam == 1 {
            if app_cursor && matches!(base, 'A' | 'B' | 'C' | 'D' | 'H' | 'F') {
                format!("\x1bO{base}").into_bytes()
            } else {
                format!("\x1b[{base}").into_bytes()
            }
        } else {
            format!("\x1b[1;{modparam}{base}").into_bytes()
        }
    };
    let csi_tilde = |num: u8| -> Vec<u8> {
        if modparam == 1 {
            format!("\x1b[{num}~").into_bytes()
        } else {
            format!("\x1b[{num};{modparam}~").into_bytes()
        }
    };

    let base: Vec<u8> = match rest {
        "Enter" | "Return" => vec![b'\r'],
        "Tab" if shift => return Some(b"\x1b[Z".to_vec()),
        "Tab" => vec![b'\t'],
        "Escape" | "Esc" => vec![0x1b],
        "Space" => vec![b' '],
        "Backspace" => vec![0x7f],
        "Up" => return Some(csi_mod('A')),
        "Down" => return Some(csi_mod('B')),
        "Right" => return Some(csi_mod('C')),
        "Left" => return Some(csi_mod('D')),
        "Home" => return Some(csi_mod('H')),
        "End" => return Some(csi_mod('F')),
        "Insert" => return Some(csi_tilde(2)),
        "Delete" => return Some(csi_tilde(3)),
        "PageUp" => return Some(csi_tilde(5)),
        "PageDown" => return Some(csi_tilde(6)),
        "F1" => b"\x1bOP".to_vec(),
        "F2" => b"\x1bOQ".to_vec(),
        "F3" => b"\x1bOR".to_vec(),
        "F4" => b"\x1bOS".to_vec(),
        "F5" => return Some(csi_tilde(15)),
        "F6" => return Some(csi_tilde(17)),
        "F7" => return Some(csi_tilde(18)),
        "F8" => return Some(csi_tilde(19)),
        "F9" => return Some(csi_tilde(20)),
        "F10" => return Some(csi_tilde(21)),
        "F11" => return Some(csi_tilde(23)),
        "F12" => return Some(csi_tilde(24)),
        s => {
            let mut chars = s.chars();
            let (Some(c), None) = (chars.next(), chars.next()) else {
                return None;
            };
            let mut bytes = if ctrl {
                let upper = c.to_ascii_uppercase();
                if !upper.is_ascii() {
                    return None;
                }
                vec![(upper as u8) & 0x1f]
            } else {
                c.to_string().into_bytes()
            };
            if meta {
                bytes.insert(0, 0x1b);
            }
            return Some(bytes);
        }
    };

    let mut bytes = base;
    if ctrl && rest.len() == 1 {
        // handled above
    }
    if meta {
        bytes.insert(0, 0x1b);
    }
    Some(bytes)
}

pub async fn handle_send(shared: &SessionShared, params: Value) -> Result<Value, RpcError> {
    let items = params
        .get("input")
        .and_then(Value::as_array)
        .ok_or_else(|| RpcError::invalid_params("missing 'input' array"))?;
    let delay_ms = params.get("delay_ms").and_then(Value::as_u64).unwrap_or(0);

    let app_cursor = shared.emu.lock().unwrap().application_cursor();

    // Pre-translate everything so a bad key name fails before any bytes hit
    // the PTY.
    let mut chunks: Vec<Vec<u8>> = Vec::with_capacity(items.len());
    for item in items {
        if let Some(key) = item.get("key").and_then(Value::as_str) {
            let bytes = key_to_bytes(key, app_cursor)
                .ok_or_else(|| RpcError::invalid_params(format!("unknown key name: {key}")))?;
            chunks.push(bytes);
        } else if let Some(text) = item.get("text").and_then(Value::as_str) {
            chunks.push(text.as_bytes().to_vec());
        } else if let Some(paste) = item.get("paste").and_then(Value::as_str) {
            let mut bytes = b"\x1b[200~".to_vec();
            bytes.extend_from_slice(paste.as_bytes());
            bytes.extend_from_slice(b"\x1b[201~");
            chunks.push(bytes);
        } else {
            return Err(RpcError::invalid_params(
                "each input item needs 'key', 'text' or 'paste'",
            ));
        }
    }

    let written = send_chunks(
        &shared.pty_writer,
        &shared.signals_tx,
        chunks,
        std::time::Duration::from_millis(delay_ms),
    )
    .await
    .map_err(|e| RpcError::internal(format!("pty write failed: {e}")))?;

    Ok(json!({"written": written}))
}

/// Write chunks to the PTY with an optional inter-chunk delay, then nudge the
/// state engine (input while blocked usually means the question was
/// answered). Shared by `keys.send` and the taskbridge idle driver.
pub async fn send_chunks(
    pty_writer: &std::sync::Arc<std::sync::Mutex<Box<dyn Write + Send>>>,
    signals_tx: &tokio::sync::mpsc::Sender<StateSignal>,
    chunks: Vec<Vec<u8>>,
    delay: std::time::Duration,
) -> std::io::Result<usize> {
    let written = chunks.len();
    for (i, chunk) in chunks.into_iter().enumerate() {
        {
            let mut w = pty_writer.lock().unwrap();
            w.write_all(&chunk).and_then(|_| w.flush())?;
        }
        if !delay.is_zero() && i + 1 < written {
            tokio::time::sleep(delay).await;
        }
    }
    let _ = signals_tx.send(StateSignal::Input { user: false }).await;
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_keys() {
        assert_eq!(key_to_bytes("Enter", false).unwrap(), b"\r");
        assert_eq!(key_to_bytes("Escape", false).unwrap(), vec![0x1b]);
        assert_eq!(key_to_bytes("Up", false).unwrap(), b"\x1b[A");
        assert_eq!(key_to_bytes("Up", true).unwrap(), b"\x1bOA");
        assert_eq!(key_to_bytes("Delete", false).unwrap(), b"\x1b[3~");
    }

    #[test]
    fn modifiers() {
        assert_eq!(key_to_bytes("C-c", false).unwrap(), vec![0x03]);
        assert_eq!(key_to_bytes("M-x", false).unwrap(), vec![0x1b, b'x']);
        assert_eq!(key_to_bytes("C-Up", false).unwrap(), b"\x1b[1;5A");
        assert_eq!(key_to_bytes("S-Tab", false).unwrap(), b"\x1b[Z");
        assert_eq!(key_to_bytes("C-M-p", false).unwrap(), vec![0x1b, 0x10]);
    }

    #[test]
    fn unknown_key_is_none() {
        assert!(key_to_bytes("NotAKey", false).is_none());
    }
}
