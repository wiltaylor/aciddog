use anyhow::{Context, Result};
use futures::{SinkExt, StreamExt};
use serde_json::json;
use tokio_tungstenite::tungstenite::Message;

use crate::cli::TermCmd;
use crate::client::Ctx;
use crate::output::{EXIT_API, EXIT_AUTH, coded};

/// `aciddog term read <PANE>` — connect to the pane's terminal WebSocket
/// (forge widget wire protocol), capture the reset+scrollback replay frame
/// plus a short quiet window, print it, and close. Gives the controlling
/// agent eyes on any terminal pane without attaching interactively.
pub async fn run(ctx: &Ctx, cmd: TermCmd) -> Result<()> {
    let TermCmd::Read {
        pane_id,
        strip_ansi,
        cols,
        rows,
    } = cmd;
    let url = ctx.client.ws_url(&format!("/api/term/{pane_id}"));
    let (mut ws, _resp) = tokio_tungstenite::connect_async(&url)
        .await
        .with_context(|| format!("websocket connect failed: {url}"))?;
    ws.send(Message::Text(
        json!({"type": "start", "cols": cols, "rows": rows})
            .to_string()
            .into(),
    ))
    .await?;

    let mut bytes: Vec<u8> = Vec::new();
    let mut got_ready = false;
    loop {
        // After the replay lands, a quiet window ends the capture.
        let timeout = if bytes.is_empty() {
            std::time::Duration::from_secs(10)
        } else {
            std::time::Duration::from_millis(300)
        };
        let msg = match tokio::time::timeout(timeout, ws.next()).await {
            Ok(Some(m)) => m?,
            Ok(None) => break,
            Err(_) => break, // quiet — done
        };
        match msg {
            Message::Binary(b) => bytes.extend_from_slice(&b),
            Message::Text(t) => {
                let v: serde_json::Value = match serde_json::from_str(&t) {
                    Ok(v) => v,
                    Err(_) => continue,
                };
                match v.get("type").and_then(|x| x.as_str()) {
                    Some("ready") => got_ready = true,
                    Some("exit") => break,
                    _ => {}
                }
            }
            Message::Close(frame) => {
                if let Some(f) = frame {
                    match u16::from(f.code) {
                        4401 => return Err(coded(EXIT_AUTH, "terminal socket: unauthorized")),
                        4404 => return Err(coded(EXIT_API, format!("no such pane: {pane_id}"))),
                        _ => {}
                    }
                }
                break;
            }
            _ => {}
        }
    }
    let _ = ws.close(None).await;
    if !got_ready && bytes.is_empty() {
        anyhow::bail!("no terminal data received (is {pane_id} a terminal pane?)");
    }
    let text = String::from_utf8_lossy(&bytes);
    if strip_ansi {
        println!("{}", strip_ansi_codes(&text));
    } else {
        print!("{text}");
        println!();
    }
    Ok(())
}

/// Minimal ANSI stripper: CSI/OSC sequences and lone escapes.
fn strip_ansi_codes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\u{1b}' {
            if c == '\r' {
                continue;
            }
            out.push(c);
            continue;
        }
        match chars.peek() {
            Some('[') => {
                chars.next();
                // CSI: parameters then a final byte in @..~
                for c in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                // OSC: terminated by BEL or ESC \
                while let Some(c) = chars.next() {
                    if c == '\u{7}' {
                        break;
                    }
                    if c == '\u{1b}' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            _ => {
                chars.next();
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::strip_ansi_codes;

    #[test]
    fn strips_csi_and_osc() {
        assert_eq!(strip_ansi_codes("\u{1b}[31mred\u{1b}[0m"), "red");
        assert_eq!(strip_ansi_codes("\u{1b}]0;title\u{7}text"), "text");
        assert_eq!(strip_ansi_codes("plain\r\n"), "plain\n");
    }
}
