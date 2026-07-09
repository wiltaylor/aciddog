//! End-to-end runner tests: drive `aicore run` under a test-owned PTY with
//! the scriptable fake harness, poke the socket API, assert screen content,
//! state transitions and exit-code propagation. Headless-safe: the test
//! provides the PTY.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::{Value, json};

struct TestSession {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    // Keep the master alive or the session gets EOF/EIO.
    _master: Box<dyn portable_pty::MasterPty + Send>,
    _reader_thread: std::thread::JoinHandle<Vec<u8>>,
    _tmp: tempfile::TempDir,
    socket: PathBuf,
}

fn start_session(fake_script: Option<&str>) -> TestSession {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = tmp.path();
    for sub in ["rt", "cfg", "cache", "data", "state"] {
        std::fs::create_dir_all(base.join(sub)).unwrap();
    }
    let config_path = base.join("cfg/config.wcl");
    std::fs::write(
        &config_path,
        format!(
            r#"
runner {{
  harness "fake" {{
    bin = "{}"
    debounce_ms = 80
  }}
}}
"#,
            env!("CARGO_BIN_EXE_aicore-fake-harness")
        ),
    )
    .unwrap();

    let pty = native_pty_system()
        .openpty(PtySize { rows: 24, cols: 80, pixel_width: 0, pixel_height: 0 })
        .expect("openpty");

    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_aicore"));
    cmd.args(["--config", config_path.to_str().unwrap(), "run", "fake"]);
    cmd.env("AICORE_RUNTIME_DIR", base.join("rt"));
    cmd.env("AICORE_CACHE_DIR", base.join("cache"));
    cmd.env("AICORE_DATA_DIR", base.join("data"));
    cmd.env("AICORE_STATE_DIR", base.join("state"));
    if let Some(script) = fake_script {
        cmd.env("FAKE_SCRIPT", script);
    }
    let child = pty.slave.spawn_command(cmd).expect("spawn aicore");
    drop(pty.slave);

    // Drain the master so the runner's stdout writes never block.
    let mut reader = pty.master.try_clone_reader().unwrap();
    let reader_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        buf
    });

    // Wait for the session socket to appear.
    let rt_dir = base.join("rt");
    let deadline = Instant::now() + Duration::from_secs(10);
    let socket = loop {
        if let Some(sock) = find_socket(&rt_dir) {
            break sock;
        }
        assert!(Instant::now() < deadline, "session socket never appeared");
        std::thread::sleep(Duration::from_millis(50));
    };

    TestSession { child, _master: pty.master, _reader_thread: reader_thread, _tmp: tmp, socket }
}

fn find_socket(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let p = e.path();
        (p.extension().and_then(|x| x.to_str()) == Some("sock")).then_some(p)
    })
}

fn rpc(socket: &Path, method: &str, params: Value) -> Value {
    let stream = UnixStream::connect(socket).expect("connect");
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut writer = stream.try_clone().unwrap();
    writeln!(
        writer,
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).expect("read response");
    let v: Value = serde_json::from_str(&line).expect("valid json response");
    assert!(v["error"].is_null(), "rpc error from {method}: {}", v["error"]);
    v["result"].clone()
}

fn send_line(socket: &Path, text: &str) {
    let result = rpc(
        socket,
        "keys.send",
        json!({"input": [{"text": text}, {"key": "Enter"}]}),
    );
    assert_eq!(result["written"], 2);
}

fn wait_for_state(socket: &Path, want: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let state = rpc(socket, "state.get", json!({}));
        if state["state"] == want {
            return true;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    false
}

fn screen_text(socket: &Path) -> String {
    let snap = rpc(socket, "screen.get", json!({}));
    snap["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn screen_keys_and_heuristic_states() {
    let session = start_session(None);
    let sock = &session.socket;

    // Boot banner reaches the virtual screen.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if screen_text(sock).contains("FAKE HARNESS READY") {
            break;
        }
        assert!(Instant::now() < deadline, "banner never appeared:\n{}", screen_text(sock));
        std::thread::sleep(Duration::from_millis(50));
    }

    // Idle prompt from the banner.
    assert!(wait_for_state(sock, "idle", Duration::from_secs(5)), "initial idle");

    // Dialog -> blocked (heuristic).
    send_line(sock, "dialog");
    assert!(wait_for_state(sock, "blocked", Duration::from_secs(5)), "dialog blocked");
    assert!(screen_text(sock).contains("Do you want to proceed?"));

    // Spinner -> working.
    send_line(sock, "spin");
    assert!(wait_for_state(sock, "working", Duration::from_secs(5)), "spinner working");

    // Prompt -> idle again.
    send_line(sock, "prompt");
    assert!(wait_for_state(sock, "idle", Duration::from_secs(5)), "prompt idle");

    // session.info sanity.
    let info = rpc(sock, "session.info", json!({}));
    assert_eq!(info["harness"], "fake");
    assert_eq!(info["size"]["rows"], 24);
    assert_eq!(info["size"]["cols"], 80);
}

#[test]
fn authoritative_report_beats_heuristics() {
    let session = start_session(None);
    let sock = &session.socket;
    assert!(wait_for_state(sock, "idle", Duration::from_secs(5)));

    // Authoritative report wins immediately.
    send_line(sock, "report blocked");
    assert!(wait_for_state(sock, "blocked", Duration::from_secs(5)), "authoritative blocked");

    let state = rpc(sock, "state.get", json!({}));
    assert_eq!(state["source"], "fake");
}

#[test]
fn subscription_streams_changes_and_exit() {
    let session = start_session(None);
    let sock = &session.socket;
    assert!(wait_for_state(sock, "idle", Duration::from_secs(5)));

    // Open a subscription connection.
    let stream = UnixStream::connect(sock).unwrap();
    stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    let mut writer = stream.try_clone().unwrap();
    writeln!(writer, r#"{{"jsonrpc":"2.0","id":1,"method":"state.subscribe","params":{{}}}}"#)
        .unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).unwrap(); // subscribe ack

    send_line(sock, "dialog");
    line.clear();
    reader.read_line(&mut line).unwrap();
    let note: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(note["method"], "state.changed");
    assert_eq!(note["params"]["state"], "blocked");

    // Exit streams session.exited before the socket dies.
    send_line(sock, "exit 0");
    let mut saw_exit = false;
    for _ in 0..5 {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let note: Value = serde_json::from_str(&line).unwrap();
        if note["method"] == "session.exited" {
            assert_eq!(note["params"]["exit_code"], 0);
            saw_exit = true;
            break;
        }
    }
    assert!(saw_exit, "session.exited notification");
}

#[test]
fn exit_code_propagates() {
    let mut session = start_session(Some("sleep 200;exit 3"));
    let status = session.child.wait().expect("wait");
    assert_eq!(status.exit_code(), 3, "aicore must exit with the harness's code");
}
