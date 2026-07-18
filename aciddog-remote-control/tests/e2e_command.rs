//! End-to-end tests for command machines and VNC control: spawn the real
//! daemon binary against a temp tree, register a command machine whose PTY is
//! a local shell, and drive a stub RFB server for screenshot/input.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Daemon {
    _tmp: tempfile::TempDir,
    child: Child,
    socket: PathBuf,
    admin_token: String,
}

impl Daemon {
    fn start() -> Daemon {
        Self::start_with(&[])
    }

    fn start_with(extra_env: &[(&str, &str)]) -> Daemon {
        let tmp = tempfile::TempDir::new().unwrap();
        let socket = tmp.path().join("daemon.sock");
        let admin_path = tmp
            .path()
            .join(".config/aciddog-remote-control/admin.token");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aciddog-remote-control"));
        // No master key: the daemon runs locked, which is all command
        // machines and VNC control need. Isolate all state under the temp
        // home; dirs.rs resolves config/data/state from it.
        cmd.arg("daemon")
            .arg("--native-listen")
            .arg("127.0.0.1:0")
            .env("ACIDDOG_REMOTE_HOME_OVERRIDE", tmp.path())
            .env("ACIDDOG_REMOTE_RUNTIME_DIR", tmp.path().join("run"))
            .env("ACIDDOG_REMOTE_SOCKET", &socket)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_STATE_HOME")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        for (key, value) in extra_env {
            cmd.env(key, value);
        }
        let child = cmd.spawn().expect("daemon spawns");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if UnixStream::connect(&socket).is_ok() && admin_path.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let admin_token = std::fs::read_to_string(&admin_path)
            .expect("admin token written")
            .trim()
            .to_string();
        Daemon {
            _tmp: tmp,
            child,
            socket,
            admin_token,
        }
    }

    fn rpc_raw(&self, auth: &str, method: &str, params: Value) -> Value {
        let stream = UnixStream::connect(&self.socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        writeln!(
            writer,
            "{}",
            json!({"id": 1, "method": method, "params": params, "auth": auth})
        )
        .unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn admin(&self, method: &str, params: Value) -> Value {
        let resp = self.rpc_raw(&self.admin_token.clone(), method, params);
        assert!(
            resp.get("error").is_none_or(Value::is_null),
            "admin {method} failed: {resp}"
        );
        resp["result"].clone()
    }

    fn agent(&self, token: &str, method: &str, params: Value) -> Value {
        let resp = self.rpc_raw(token, method, params);
        assert!(
            resp.get("error").is_none_or(Value::is_null),
            "agent {method} failed: {resp}"
        );
        resp["result"].clone()
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn command_machine_shell_round_trip() {
    let d = Daemon::start();
    d.admin(
        "machine.add_command",
        json!({
            "name": "env-sh",
            "display_name": "throwaway shell",
            "command": {"argv": ["/bin/sh"]}
        }),
    );
    let token = d.admin(
        "session.issue",
        json!({"workspace": "ws", "agent": "coder", "grants": []}),
    )["token"]
        .as_str()
        .unwrap()
        .to_string();
    let granted = d.admin(
        "session.grant",
        json!({
            "workspace": "ws",
            "agent": "coder",
            "grant": {"machine": "env-sh", "interactive": true}
        }),
    );
    assert_eq!(granted["granted"], 1);

    // The granted machine appears online in the agent's machine list.
    let machines = d.agent(&token, "machine.list", json!({}))["machines"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(machines.len(), 1);
    assert_eq!(machines[0]["name"], "env-sh");
    assert_eq!(machines[0]["kind"], "command");
    assert_eq!(machines[0]["online"], true);

    let shell = d.agent(&token, "shell.open", json!({"machine": "env-sh"}))["shell"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    d.agent(
        &token,
        "shell.exec",
        json!({"shell": shell, "command": "echo hello-env", "close": true}),
    );
    let output = read_until_exit(&d, &token, &shell);
    assert!(
        output.contains("hello-env"),
        "expected command output, got: {output:?}"
    );

    // Deleting the machine strips the grant so the shell can't be reopened.
    d.admin("machine.delete", json!({"machine": "env-sh"}));
    let resp = d.rpc_raw(&token, "shell.open", json!({"machine": "env-sh"}));
    assert!(resp.get("error").is_some(), "grant should be gone: {resp}");
}

#[test]
fn pair_check_validates_codes_without_consuming_them() {
    use base64::Engine;
    // pair.create needs an unlocked daemon (a master key).
    let key = base64::engine::general_purpose::STANDARD.encode([9u8; 32]);
    let d = Daemon::start_with(&[("ACIDDOG_REMOTE_MASTER_KEY", key.as_str())]);
    let created = d.admin("pair.create", json!({}));
    let code = created["code"].as_str().unwrap();
    let decoded = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(code)
        .unwrap();
    let pair: Value = serde_json::from_slice(&decoded).unwrap();
    let token = pair["token"].as_str().unwrap();
    // Checking is non-consuming: it succeeds any number of times.
    assert_eq!(d.admin("pair.check", json!({"token": token}))["ok"], true);
    assert_eq!(d.admin("pair.check", json!({"token": token}))["ok"], true);
    let bad = d.rpc_raw(
        &d.admin_token.clone(),
        "pair.check",
        json!({"token": "nope"}),
    );
    assert!(bad.get("error").is_some(), "garbage tokens must fail");
}

#[test]
fn vnc_screenshot_and_input_over_stub_server() {
    let d = Daemon::start();
    let sock = d._tmp.path().join("vnc.sock");
    let (events_tx, events_rx) = mpsc::channel();
    let listener = UnixListener::bind(&sock).unwrap();
    // Detached: the accept loop blocks until the process exits.
    std::thread::spawn(move || stub_rfb_server(listener, events_tx));

    d.admin(
        "machine.add_command",
        json!({
            "name": "env-vm",
            "command": {"argv": ["/bin/sh"]},
            "vnc": {"kind": "unix", "path": sock.to_str().unwrap()}
        }),
    );
    let token = d.admin(
        "session.issue",
        json!({"workspace": "ws", "agent": "coder", "grants": []}),
    )["token"]
        .as_str()
        .unwrap()
        .to_string();
    // Without the vnc grant flag, control is refused.
    d.admin(
        "session.grant",
        json!({"workspace": "ws", "agent": "coder", "grant": {"machine": "env-vm"}}),
    );
    let denied = d.rpc_raw(&token, "vnc.screenshot", json!({"machine": "env-vm"}));
    assert!(
        denied.get("error").is_some(),
        "vnc should require the grant"
    );

    // Grant vnc and capture a screenshot of the canned 4x2 framebuffer.
    d.admin(
        "session.grant",
        json!({"workspace": "ws", "agent": "coder", "grant": {"machine": "env-vm", "vnc": true}}),
    );
    let shot = d.agent(&token, "vnc.screenshot", json!({"machine": "env-vm"}));
    assert_eq!(shot["width"], 4);
    assert_eq!(shot["height"], 2);
    let png = std::fs::read(shot["path"].as_str().unwrap()).unwrap();
    assert_eq!(&png[1..4], b"PNG", "output is a PNG");

    // Inject a click; the stub records the pointer message.
    d.agent(
        &token,
        "vnc.input",
        json!({"machine": "env-vm", "events": [{"type": "click", "x": 2, "y": 1}]}),
    );
    let mut saw_pointer = false;
    while let Ok(msg) = events_rx.recv_timeout(Duration::from_secs(5)) {
        if msg == 5 {
            saw_pointer = true;
            break;
        }
    }
    assert!(saw_pointer, "stub RFB server should receive a PointerEvent");
}

fn read_until_exit(d: &Daemon, token: &str, shell: &str) -> String {
    use base64::Engine;
    let mut cursor = 0u64;
    let mut out = String::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        let v = d.agent(
            token,
            "shell.read",
            json!({"shell": shell, "cursor": cursor}),
        );
        let data = base64::engine::general_purpose::STANDARD
            .decode(v["data"].as_str().unwrap_or(""))
            .unwrap();
        out.push_str(&String::from_utf8_lossy(&data));
        cursor = v["cursor"].as_u64().unwrap_or(cursor);
        if v["shell"]["exited"].as_bool().unwrap_or(false) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    out
}

/// Minimal RFB 3.8 server: auth-less handshake, a 4x2 framebuffer, and it
/// forwards each client message type over `events` so tests can assert input.
/// Each agent RPC opens a fresh connection, so accept in a loop until the
/// receiver hangs up.
fn stub_rfb_server(listener: UnixListener, events: mpsc::Sender<u8>) {
    listener
        .set_nonblocking(false)
        .expect("blocking accept loop");
    while let Ok((stream, _)) = listener.accept() {
        if serve_rfb_connection(stream, &events).is_err() {
            return;
        }
    }
}
fn serve_rfb_connection(
    mut stream: UnixStream,
    events: &mpsc::Sender<u8>,
) -> Result<(), std::sync::mpsc::SendError<u8>> {
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let width: u16 = 4;
    let height: u16 = 2;
    // ProtocolVersion.
    stream.write_all(b"RFB 003.008\n").unwrap();
    let mut client_ver = [0u8; 12];
    stream.read_exact(&mut client_ver).unwrap();
    // Security: offer None only.
    stream.write_all(&[1, 1]).unwrap();
    let mut chosen = [0u8; 1];
    stream.read_exact(&mut chosen).unwrap();
    stream.write_all(&0u32.to_be_bytes()).unwrap(); // SecurityResult OK
    // ClientInit.
    let mut shared = [0u8; 1];
    stream.read_exact(&mut shared).unwrap();
    // ServerInit: framebuffer size + pixel format + name.
    stream.write_all(&width.to_be_bytes()).unwrap();
    stream.write_all(&height.to_be_bytes()).unwrap();
    stream.write_all(&[32, 24, 0, 1]).unwrap();
    stream.write_all(&255u16.to_be_bytes()).unwrap();
    stream.write_all(&255u16.to_be_bytes()).unwrap();
    stream.write_all(&255u16.to_be_bytes()).unwrap();
    stream.write_all(&[16, 8, 0, 0, 0, 0]).unwrap();
    stream.write_all(&4u32.to_be_bytes()).unwrap();
    stream.write_all(b"stub").unwrap();

    loop {
        let mut kind = [0u8; 1];
        if stream.read_exact(&mut kind).is_err() {
            return Ok(());
        }
        events.send(kind[0])?;
        // Read the fixed message tail; on short read the client hung up.
        let tail = match kind[0] {
            0 => 19, // SetPixelFormat
            2 => {
                let mut hdr = [0u8; 3]; // SetEncodings header
                if stream.read_exact(&mut hdr).is_err() {
                    return Ok(());
                }
                u16::from_be_bytes([hdr[1], hdr[2]]) as usize * 4
            }
            3 => 9, // FramebufferUpdateRequest
            4 => 7, // KeyEvent
            5 => 5, // PointerEvent
            _ => return Ok(()),
        };
        let mut body = vec![0u8; tail];
        if stream.read_exact(&mut body).is_err() {
            return Ok(());
        }
        if kind[0] == 3 {
            // Answer with a Raw rect covering the whole screen (BGRX pixels).
            let mut msg = Vec::new();
            msg.extend_from_slice(&[0, 0]); // type + padding
            msg.extend_from_slice(&1u16.to_be_bytes()); // rects
            msg.extend_from_slice(&0u16.to_be_bytes()); // x
            msg.extend_from_slice(&0u16.to_be_bytes()); // y
            msg.extend_from_slice(&width.to_be_bytes());
            msg.extend_from_slice(&height.to_be_bytes());
            msg.extend_from_slice(&0i32.to_be_bytes()); // Raw
            for _ in 0..(width as usize * height as usize) {
                msg.extend_from_slice(&[10, 20, 30, 0]); // b, g, r, x
            }
            if stream.write_all(&msg).is_err() {
                return Ok(());
            }
        }
    }
}
