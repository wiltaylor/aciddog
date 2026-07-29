//! End-to-end runner tests: drive `aciddog-run run` under a test-owned PTY with
//! the scriptable fake harness, poke the socket API, assert screen content,
//! state transitions and exit-code propagation. Headless-safe: the test
//! provides the PTY.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::{Value, json};

mod common;
use common::scrub_ambient_env;

struct TestSession {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    // Keep the master alive or the session gets EOF/EIO.
    _master: Box<dyn portable_pty::MasterPty + Send>,
    _reader_thread: std::thread::JoinHandle<Vec<u8>>,
    _tmp: tempfile::TempDir,
    socket: PathBuf,
}

fn start_session(fake_script: Option<&str>) -> TestSession {
    start_session_ext(fake_script, None)
}

fn start_session_ext(fake_script: Option<&str>, handler: Option<&str>) -> TestSession {
    start_session_full(fake_script, handler, &[])
}

/// `handler` installs a user handler script for the fake harness at
/// `<config>/handlers/fake.wscript`. `run_flags` go between `run` and the
/// harness positional (e.g. `--model`).
fn start_session_full(
    fake_script: Option<&str>,
    handler: Option<&str>,
    run_flags: &[&str],
) -> TestSession {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = tmp.path();
    for sub in ["rt", "cfg", "cache", "data", "state"] {
        std::fs::create_dir_all(base.join(sub)).unwrap();
    }
    if let Some(handler) = handler {
        std::fs::create_dir_all(base.join("cfg/handlers")).unwrap();
        std::fs::write(base.join("cfg/handlers/fake.wscript"), handler).unwrap();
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
            env!("CARGO_BIN_EXE_aciddog-run-fake-harness")
        ),
    )
    .unwrap();

    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .expect("openpty");

    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_aciddog-run"));
    // These sessions want no task identity at all: without this they would
    // inherit an outer agent's and talk to the real daemon on its socket.
    scrub_ambient_env(&mut cmd);
    cmd.args(["--config", config_path.to_str().unwrap(), "run"]);
    cmd.args(run_flags.iter().copied());
    cmd.arg("fake");
    cmd.env("ACIDDOG_RUN_RUNTIME_DIR", base.join("rt"));
    cmd.env("ACIDDOG_RUN_CONFIG_DIR", base.join("cfg"));
    cmd.env("ACIDDOG_RUN_CACHE_DIR", base.join("cache"));
    cmd.env("ACIDDOG_RUN_DATA_DIR", base.join("data"));
    cmd.env("ACIDDOG_RUN_STATE_DIR", base.join("state"));
    if let Some(script) = fake_script {
        cmd.env("FAKE_SCRIPT", script);
    }
    let child = pty.slave.spawn_command(cmd).expect("spawn aciddog-run");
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

    TestSession {
        child,
        _master: pty.master,
        _reader_thread: reader_thread,
        _tmp: tmp,
        socket,
    }
}

fn find_socket(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let p = e.path();
        (p.extension().and_then(|x| x.to_str()) == Some("sock")).then_some(p)
    })
}

fn rpc(socket: &Path, method: &str, params: Value) -> Value {
    let stream = UnixStream::connect(socket).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    writeln!(
        writer,
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .expect("read response");
    let v: Value = serde_json::from_str(&line).expect("valid json response");
    assert!(
        v["error"].is_null(),
        "rpc error from {method}: {}",
        v["error"]
    );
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

fn attach_terminal(socket: &Path, rows: u16, cols: u16) -> UnixStream {
    let stream = UnixStream::connect(socket).expect("connect terminal");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    writeln!(
        writer,
        "{}",
        json!({
            "jsonrpc":"2.0", "id":91, "method":"terminal.attach",
            "params":{"rows":rows,"cols":cols}
        })
    )
    .unwrap();
    let mut response = String::new();
    BufReader::new(stream.try_clone().unwrap())
        .read_line(&mut response)
        .unwrap();
    let value: Value = serde_json::from_str(&response).unwrap();
    assert_eq!(value["result"]["attached"], true);
    stream
}

fn wait_for_attachments(socket: &Path, wanted: u64) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if rpc(socket, "session.info", json!({}))["attachments"] == wanted {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "attachment count never became {wanted}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn session_survives_loss_of_original_terminal() {
    let mut session = start_session(Some("sleep 5000"));
    let sock = session.socket.clone();
    session.child.kill().expect("kill initial attach client");
    let _ = session.child.wait();

    wait_for_attachments(&sock, 0);
    assert!(screen_text(&sock).contains("FAKE HARNESS READY"));
    let host_pid = sock
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap()
        .parse::<i32>()
        .unwrap();
    unsafe { libc::kill(host_pid, libc::SIGHUP) };
    std::thread::sleep(Duration::from_millis(50));
    assert!(screen_text(&sock).contains("FAKE HARNESS READY"));
    send_line(&sock, "exit 0");
}

#[test]
fn mirrored_terminals_use_smallest_size() {
    let session = start_session(Some("sleep 5000"));
    wait_for_attachments(&session.socket, 1);

    let first = attach_terminal(&session.socket, 30, 100);
    wait_for_attachments(&session.socket, 2);
    let second = attach_terminal(&session.socket, 20, 70);
    wait_for_attachments(&session.socket, 3);
    let info = rpc(&session.socket, "session.info", json!({}));
    assert_eq!(info["size"], json!({"rows":20,"cols":70}));

    drop(second);
    wait_for_attachments(&session.socket, 2);
    let info = rpc(&session.socket, "session.info", json!({}));
    assert_eq!(info["size"], json!({"rows":24,"cols":80}));

    drop(first);
    send_line(&session.socket, "exit 0");
}

#[test]
fn sessions_json_reports_live_state_and_attachments() {
    let session = start_session(Some("sleep 5000"));
    wait_for_attachments(&session.socket, 1);
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aciddog-run"));
    scrub_ambient_env(&mut cmd);
    let output = cmd
        .args(["sessions", "--json"])
        .env("ACIDDOG_RUN_RUNTIME_DIR", session._tmp.path().join("rt"))
        .output()
        .unwrap();
    assert!(output.status.success());
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let row = &value["sessions"][0];
    assert_eq!(row["harness"], "fake");
    assert_eq!(row["attachments"], 1);
    assert!(row["state"].is_string());
    send_line(&session.socket, "exit 0");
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
        assert!(
            Instant::now() < deadline,
            "banner never appeared:\n{}",
            screen_text(sock)
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // Idle prompt from the banner.
    assert!(
        wait_for_state(sock, "idle", Duration::from_secs(5)),
        "initial idle"
    );

    // Dialog -> blocked (heuristic).
    send_line(sock, "dialog");
    assert!(
        wait_for_state(sock, "blocked", Duration::from_secs(5)),
        "dialog blocked"
    );
    assert!(screen_text(sock).contains("Do you want to proceed?"));

    // Spinner -> working.
    send_line(sock, "spin");
    assert!(
        wait_for_state(sock, "working", Duration::from_secs(5)),
        "spinner working"
    );

    // Prompt -> idle again.
    send_line(sock, "prompt");
    assert!(
        wait_for_state(sock, "idle", Duration::from_secs(5)),
        "prompt idle"
    );

    // session.info sanity.
    let info = rpc(sock, "session.info", json!({}));
    assert_eq!(info["harness"], "fake");
    assert_eq!(info["size"]["rows"], 24);
    assert_eq!(info["size"]["cols"], 80);
}

#[test]
fn streamed_error_occurrences_do_not_replay_from_scrollback() {
    let handler = r#"
fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
    Ok(Plan {
        args: ctx.user_args,
        env: [],
        hooks: false,
        waiting_subagents: false,
        trust_blocked_from_hooks: false,
    })
}

fn rules() -> Rules {
    Rules {
        errors: ["(?i)disk\\s+quota\\s+exceeded"],
        auth: [],
        blocked: [],
        busy: [],
        idle: ["❯\\s*$"],
        scan_rows: 0,
        idle_after_ms: 1000,
        debounce_ms: 50,
    }
}
"#;
    let session = start_session_ext(None, Some(handler));
    let sock = &session.socket;
    assert!(wait_for_state(sock, "idle", Duration::from_secs(5)));

    send_line(sock, "say Disk quota exceeded");
    assert!(
        wait_for_state(sock, "error", Duration::from_secs(5)),
        "new output occurrence becomes an error"
    );

    // Input acknowledges the interactive error and the next prompt recovers
    // idle. The original line still exists in terminal history, but history
    // is not replayed through the occurrence detector.
    send_line(sock, "prompt");
    assert!(
        wait_for_state(sock, "idle", Duration::from_secs(5)),
        "stale terminal history must not restore the old error"
    );

    // A genuinely new occurrence must remain detectable.
    send_line(sock, "say Disk quota exceeded");
    assert!(wait_for_state(sock, "error", Duration::from_secs(5)));
    send_line(sock, "exit 0");
}

#[test]
fn authoritative_report_beats_heuristics() {
    let session = start_session(None);
    let sock = &session.socket;
    assert!(wait_for_state(sock, "idle", Duration::from_secs(5)));

    // Authoritative report wins immediately.
    send_line(sock, "report blocked");
    assert!(
        wait_for_state(sock, "blocked", Duration::from_secs(5)),
        "authoritative blocked"
    );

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
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    writeln!(
        writer,
        r#"{{"jsonrpc":"2.0","id":1,"method":"state.subscribe","params":{{}}}}"#
    )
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

/// A user handler script whose `automate()` waits for the permission dialog
/// on screen and answers it by driving the fake harness back to its prompt.
#[test]
fn handler_automation_answers_dialog() {
    let handler = r#"
use screen
use keys

fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
    Ok(Plan {
        args: ctx.user_args,
        env: [],
        hooks: false,
        waiting_subagents: false,
        trust_blocked_from_hooks: false,
    })
}

fn rules() -> Rules {
    Rules {
        errors: [],
        auth: [],
        blocked: ["Do you want"],
        busy: ["esc to interrupt"],
        idle: ["❯\\s*$"],
        scan_rows: 0,
        idle_after_ms: 0,
        debounce_ms: 0,
    }
}

fn automate() -> Result[unit, string] {
    screen::wait_for("Do you want to proceed\\?", 15000)?
    // Answer the dialog: the fake harness reads line commands, so typing
    // `prompt` + Enter redraws its idle prompt.
    keys::text("prompt")?
    keys::send("Enter")?
    Ok(())
}
"#;
    let session = start_session_ext(None, Some(handler));
    let sock = &session.socket;
    assert!(
        wait_for_state(sock, "idle", Duration::from_secs(5)),
        "initial idle"
    );

    // Raise the dialog; the handler's automation thread must clear it
    // without any input from us.
    send_line(sock, "dialog");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if !screen_text(sock).contains("Do you want to proceed?") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "automation never answered the dialog:\n{}",
            screen_text(sock)
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        wait_for_state(sock, "idle", Duration::from_secs(5)),
        "idle after dismissal"
    );
}

/// The same expect-style flow, but driven from outside the session with
/// `aciddog-run script run` over the socket.
#[test]
fn script_run_drives_a_session_remotely() {
    let session = start_session(None);
    let sock = &session.socket;
    assert!(
        wait_for_state(sock, "idle", Duration::from_secs(5)),
        "initial idle"
    );

    send_line(sock, "dialog");
    assert!(
        wait_for_state(sock, "blocked", Duration::from_secs(5)),
        "dialog blocked"
    );

    let base = session._tmp.path();
    let script_path = base.join("answer-dialog.wscript");
    std::fs::write(
        &script_path,
        r#"
use screen
use keys
use state

fn main() -> Result[unit, string] {
    screen::wait_for("Do you want to proceed\\?", 10000)?
    keys::text("prompt")?
    keys::send("Enter")?
    state::wait("idle", 10000)?
    Ok(())
}
"#,
    )
    .unwrap();

    let pid: u32 = sock
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse().ok())
        .expect("socket name is <pid>.sock");
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aciddog-run"));
    scrub_ambient_env(&mut cmd);
    let output = cmd
        .args([
            "script",
            "run",
            script_path.to_str().unwrap(),
            "--session",
            &pid.to_string(),
        ])
        .env("ACIDDOG_RUN_RUNTIME_DIR", base.join("rt"))
        .env("ACIDDOG_RUN_CONFIG_DIR", base.join("cfg"))
        .env("ACIDDOG_RUN_CACHE_DIR", base.join("cache"))
        .env("ACIDDOG_RUN_DATA_DIR", base.join("data"))
        .env("ACIDDOG_RUN_STATE_DIR", base.join("state"))
        .output()
        .expect("run aciddog-run script run");
    assert!(
        output.status.success(),
        "script run failed:\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    assert!(
        wait_for_state(sock, "idle", Duration::from_secs(5)),
        "idle after script"
    );
    assert!(!screen_text(sock).contains("Do you want to proceed?"));
}

/// Headless spawn: `run --detach` needs no tty, prints ready JSON on stdout
/// and exits; the session answers RPC with the agent-name tag; `stop` tears
/// it down and the registry self-cleans.
#[test]
fn detach_spawns_headless_and_stop_cleans_up() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = tmp.path();
    for sub in ["rt", "cfg", "cache", "data", "state"] {
        std::fs::create_dir_all(base.join(sub)).unwrap();
    }
    let config_path = base.join("cfg/config.wcl");
    std::fs::write(
        &config_path,
        format!(
            "runner {{\n  harness \"fake\" {{\n    bin = \"{}\"\n  }}\n}}\n",
            env!("CARGO_BIN_EXE_aciddog-run-fake-harness")
        ),
    )
    .unwrap();
    let envs = [
        ("ACIDDOG_RUN_RUNTIME_DIR", base.join("rt")),
        ("ACIDDOG_RUN_CONFIG_DIR", base.join("cfg")),
        ("ACIDDOG_RUN_CACHE_DIR", base.join("cache")),
        ("ACIDDOG_RUN_DATA_DIR", base.join("data")),
        ("ACIDDOG_RUN_STATE_DIR", base.join("state")),
    ];

    // Plain process, no PTY — this is exactly the bridge's spawn path.
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aciddog-run"));
    scrub_ambient_env(&mut cmd);
    cmd.args([
        "--config",
        config_path.to_str().unwrap(),
        "run",
        "--detach",
        "--agent-name",
        "web-1",
        "fake",
    ])
    .env("FAKE_SCRIPT", "sleep 30000")
    .env_remove("TERM") // headless spawner env, like the bridge under supervisord
    .stdin(std::process::Stdio::null());
    for (k, v) in &envs {
        cmd.env(k, v);
    }
    let output = cmd.output().expect("run --detach");
    assert!(
        output.status.success(),
        "detach failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let ready: Value = serde_json::from_slice(&output.stdout).expect("ready JSON on stdout");
    let pid = ready["pid"].as_u64().expect("pid") as u32;
    let socket = PathBuf::from(ready["socket"].as_str().expect("socket path"));
    assert!(socket.exists(), "socket missing at {}", socket.display());

    // The session answers immediately (readiness gate) and carries the tag.
    let info = rpc(&socket, "session.info", json!({}));
    assert_eq!(info["harness"], "fake");
    assert_eq!(info["agent_name"], "web-1");
    assert_eq!(info["attachments"], 0);

    // With no TERM in the spawner's env, the host must set a color-capable
    // one — harnesses read TERM once at startup to decide on color output.
    let child_pid = info["child_pid"].as_u64().expect("child pid") as u32;
    let environ = std::fs::read(format!("/proc/{child_pid}/environ")).expect("read child environ");
    let has_term = environ
        .split(|b| *b == 0)
        .any(|kv| kv.starts_with(b"TERM=xterm-256color"));
    assert!(has_term, "harness TERM not defaulted to xterm-256color");

    // sessions --json exposes the tag too.
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aciddog-run"));
    scrub_ambient_env(&mut cmd);
    cmd.args(["sessions", "--json"]);
    for (k, v) in &envs {
        cmd.env(k, v);
    }
    let output = cmd.output().unwrap();
    let value: Value = serde_json::from_slice(&output.stdout).unwrap();
    let row = &value["sessions"][0];
    assert_eq!(row["pid"], pid);
    assert_eq!(row["agent_name"], "web-1");

    // stop: clean SIGTERM teardown, registry entry + socket gone.
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aciddog-run"));
    scrub_ambient_env(&mut cmd);
    cmd.args(["stop", "--session", &pid.to_string()]);
    for (k, v) in &envs {
        cmd.env(k, v);
    }
    let output = cmd.output().unwrap();
    assert!(
        output.status.success(),
        "stop failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let gone = !socket.exists() && !base.join(format!("rt/{pid}.json")).exists();
        if gone {
            break;
        }
        assert!(Instant::now() < deadline, "registry never cleaned up");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Model, user prompt and system prompt cross the WScript boundary and land
/// in the harness argv — including embedded newlines.
#[test]
fn model_and_prompts_reach_the_harness_argv() {
    let handler = r#"
fn prepare_launch(ctx: Launch) -> Result[Plan, string] {
    let args = ctx.user_args.clone()
    if ctx.model != "" {
        args.push("--model")
        args.push(ctx.model)
    }
    if ctx.prompt != "" {
        args.push(ctx.prompt)
    }
    if ctx.system_prompt != "" {
        args.push("--system-" + ctx.system_prompt_mode)
        args.push(ctx.system_prompt)
    }
    Ok(Plan {
        args: args,
        env: [],
        hooks: false,
        waiting_subagents: false,
        trust_blocked_from_hooks: false,
    })
}
"#;
    let session = start_session_full(
        None,
        Some(handler),
        &[
            "--model",
            "m-test",
            "--prompt",
            "hi\nthere",
            "--system-prompt-mode",
            "replace",
            "--system-prompt",
            "system\ntext",
        ],
    );
    let sock = &session.socket;
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let text = screen_text(sock);
        if text.contains("ARGS: --model | m-test | hi\\nthere | --system-replace | system\\ntext") {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "mapped argv never appeared:\n{text}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    send_line(sock, "exit 0");
}

#[test]
fn exit_code_propagates() {
    let mut session = start_session(Some("sleep 200;exit 3"));
    let status = session.child.wait().expect("wait");
    assert_eq!(
        status.exit_code(),
        3,
        "aciddog-run must exit with the harness's code"
    );
}

/// `--subscription` on an isolation-capable harness (claude, bin-overridden
/// to the fake) gives same-account sessions one shared credential workspace,
/// collects on teardown, and reclaims legacy dirs whose owner pid is dead.
#[test]
fn subscription_isolation_materializes_and_collects() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = tmp.path();
    for sub in ["rt", "cfg", "cache", "data", "state"] {
        std::fs::create_dir_all(base.join(sub)).unwrap();
    }
    let config_path = base.join("cfg/config.wcl");
    std::fs::write(
        &config_path,
        format!(
            "runner {{\n  harness \"claude\" {{\n    bin = \"{}\"\n  }}\n}}\n",
            env!("CARGO_BIN_EXE_aciddog-run-fake-harness")
        ),
    )
    .unwrap();

    // Stub subman: records every invocation; materialize also fabricates a
    // credential subtree and prints the JSON contract (`--harness` layout:
    // the mini-home lives at <dir>/<harness>/). `sync` just succeeds.
    let calls = base.join("calls.log");
    let stub = base.join("subman.sh");
    std::fs::write(
        &stub,
        format!(
            "#!/bin/sh\necho \"$@\" >> {calls}\nif [ \"$1\" = materialize ]; then\n  for a; do dir=$a; done\n  mkdir -p \"$dir/claude/.claude\"\n  echo secret > \"$dir/claude/.claude/.credentials.json\"\n  printf '{{\"dir\":\"%s\",\"env\":{{\"CLAUDE_CONFIG_DIR\":\"%s/claude/.claude\"}},\"provider\":\"claude\",\"name\":\"%s\",\"harness\":\"claude\"}}' \"$dir\" \"$dir\" \"$3\"\nfi\nexit 0\n",
            calls = calls.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    // A stale session dir owned by a dead pid: the sweep must collect+drop it.
    let stale = base.join("rt/creds/2147483646");
    std::fs::create_dir_all(&stale).unwrap();
    std::fs::write(
        stale.join(".aciddog-session.json"),
        r#"{"provider":"claude","name":"old","pid":2147483646}"#,
    )
    .unwrap();

    let envs = [
        ("ACIDDOG_RUN_RUNTIME_DIR", base.join("rt")),
        ("ACIDDOG_RUN_CONFIG_DIR", base.join("cfg")),
        ("ACIDDOG_RUN_CACHE_DIR", base.join("cache")),
        ("ACIDDOG_RUN_DATA_DIR", base.join("data")),
        ("ACIDDOG_RUN_STATE_DIR", base.join("state")),
        ("ACIDDOG_RUN_SUBMAN_BIN", stub.clone()),
    ];
    let start = || {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aciddog-run"));
        scrub_ambient_env(&mut cmd);
        cmd.args([
            "--config",
            config_path.to_str().unwrap(),
            "run",
            "--detach",
            "--subscription",
            "alt",
            "claude",
        ])
        .env("FAKE_SCRIPT", "sleep 30000")
        .stdin(std::process::Stdio::null());
        for (key, value) in &envs {
            cmd.env(key, value);
        }
        let output = cmd.output().expect("run --detach");
        assert!(
            output.status.success(),
            "detach failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let ready: Value = serde_json::from_slice(&output.stdout).expect("ready JSON");
        (
            ready["pid"].as_u64().expect("pid") as u32,
            PathBuf::from(ready["socket"].as_str().expect("socket path")),
        )
    };
    let (pid_a, socket_a) = start();
    let (pid_b, socket_b) = start();

    // Sweep reclaimed the stale dir (collect call recorded, dir gone).
    let log = std::fs::read_to_string(&calls).unwrap();
    assert!(
        log.lines().any(|l| l.starts_with("collect claude old")),
        "sweep collect missing: {log}"
    );
    assert!(!stale.exists(), "stale creds dir survived the sweep");
    assert_eq!(
        log.lines()
            .filter(|line| line.starts_with("materialize claude alt --harness claude"))
            .count(),
        1,
        "same-account sessions should materialize once: {log}"
    );

    // Both harness children point at the exact same account workspace.
    let cred_dir = base.join("rt/creds/claude/alt");
    let want = format!("CLAUDE_CONFIG_DIR={}/claude/.claude", cred_dir.display());
    for socket in [&socket_a, &socket_b] {
        let info = rpc(socket, "session.info", json!({}));
        let child_pid = info["child_pid"].as_u64().expect("child pid") as u32;
        let environ = std::fs::read(format!("/proc/{child_pid}/environ")).expect("child environ");
        assert!(
            environ
                .split(|byte| *byte == 0)
                .any(|kv| kv == want.as_bytes()),
            "harness env missing {want}"
        );
    }
    assert!(cred_dir.join("claude/.claude/.credentials.json").exists());
    assert!(cred_dir.join(format!(".aciddog-leases/{pid_a}")).exists());
    assert!(cred_dir.join(format!(".aciddog-leases/{pid_b}")).exists());
    // Leases carry the harness so per-subtree rebuilds can tell owners apart.
    let lease: Value = serde_json::from_slice(
        &std::fs::read(cred_dir.join(format!(".aciddog-leases/{pid_a}"))).unwrap(),
    )
    .expect("lease JSON");
    assert_eq!(lease["harness"], "claude");

    // A refresh written by either process is the same file its sibling
    // sees, and the file watcher pushes it out via `subman sync`.
    std::fs::write(
        cred_dir.join("claude/.claude/.credentials.json"),
        "refreshed-shared-token",
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(cred_dir.join("claude/.claude/.credentials.json")).unwrap(),
        "refreshed-shared-token"
    );
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let log = std::fs::read_to_string(&calls).unwrap();
        if log
            .lines()
            .any(|line| line.starts_with("sync claude alt") && line.contains("--from claude"))
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "watcher never ran subman sync: {log}"
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    let stop = |pid: u32, socket: &Path| {
        let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aciddog-run"));
        scrub_ambient_env(&mut cmd);
        cmd.args(["stop", "--session", &pid.to_string()]);
        for (key, value) in &envs {
            cmd.env(key, value);
        }
        assert!(cmd.output().unwrap().status.success());
        let deadline = Instant::now() + Duration::from_secs(5);
        while socket.exists() {
            assert!(Instant::now() < deadline, "session {pid} did not stop");
            std::thread::sleep(Duration::from_millis(50));
        }
    };

    // First exit syncs but cannot remove the workspace while B is leased.
    stop(pid_a, &socket_a);
    assert!(
        cred_dir.exists(),
        "shared workspace removed while B was live"
    );
    assert!(!cred_dir.join(format!(".aciddog-leases/{pid_a}")).exists());
    assert!(cred_dir.join(format!(".aciddog-leases/{pid_b}")).exists());

    // Last exit syncs the newest shared token into the store and removes
    // the workspace.
    stop(pid_b, &socket_b);
    let log = std::fs::read_to_string(&calls).unwrap();
    assert!(
        log.lines()
            .filter(|line| line.starts_with("sync claude alt"))
            .count()
            >= 2,
        "both exits should sync the shared credentials: {log}"
    );
    assert!(
        !cred_dir.exists(),
        "last lease did not remove shared workspace"
    );
}

/// User-override scrape script for the fake harness's /model picker: wait
/// for the idle prompt (fallback heuristics), open the picker, scrape the
/// `N. <name>` rows.
const FAKE_DISCOVER: &str = r#"
use screen
use keys
use state
use time
use re

fn discover() -> Result[List[string], string] {
    let deadline = time::now_ms() + 10000
    let ready = false
    while time::now_ms() < deadline {
        if state::get()? == "idle" {
            ready = true
            break
        }
        time::sleep_ms(100)
    }
    if !ready {
        return Err("timed out waiting for the fake prompt")
    }
    keys::text("/model")?
    keys::send("Enter")?
    match screen::wait_for("Select model", 5000) {
        Ok(_) => {}
        Err(e) => return Err(e)
    }
    let out = []
    for row in screen::lines()? {
        match re::captures("^\\s*❯?\\s*\\d+\\.\\s+(\\S+)", row)? {
            Some(caps) => {
                match caps.get(1) {
                    Some(name) => {
                        if !out.contains(name) {
                            out.push(name)
                        }
                    }
                    None => {}
                }
            }
            None => {}
        }
    }
    if out.len() == 0 {
        return Err("no picker rows matched")
    }
    Ok(out)
}
"#;

/// Build the temp tree + env for `discover models fake` runs: fake-harness
/// config plus the user-override scrape script.
fn discover_tree(base: &Path) -> (PathBuf, [(&'static str, PathBuf); 5]) {
    for sub in ["rt", "cfg", "cache", "data", "state"] {
        std::fs::create_dir_all(base.join(sub)).unwrap();
    }
    let config_path = base.join("cfg/config.wcl");
    std::fs::write(
        &config_path,
        format!(
            "runner {{\n  harness \"fake\" {{\n    bin = \"{}\"\n  }}\n}}\n",
            env!("CARGO_BIN_EXE_aciddog-run-fake-harness")
        ),
    )
    .unwrap();
    std::fs::create_dir_all(base.join("cfg/discover")).unwrap();
    std::fs::write(base.join("cfg/discover/fake.wscript"), FAKE_DISCOVER).unwrap();
    let envs = [
        ("ACIDDOG_RUN_RUNTIME_DIR", base.join("rt")),
        ("ACIDDOG_RUN_CONFIG_DIR", base.join("cfg")),
        ("ACIDDOG_RUN_CACHE_DIR", base.join("cache")),
        ("ACIDDOG_RUN_DATA_DIR", base.join("data")),
        ("ACIDDOG_RUN_STATE_DIR", base.join("state")),
    ];
    (config_path, envs)
}

/// `discover models` spawns a throwaway session, drives the /model picker
/// through the user-override script, prints the scraped ids as JSON and
/// tears the session down.
#[test]
fn discover_models_scrapes_the_fake_picker() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = tmp.path();
    let (config_path, envs) = discover_tree(base);

    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aciddog-run"));
    scrub_ambient_env(&mut cmd);
    cmd.args([
        "--config",
        config_path.to_str().unwrap(),
        "discover",
        "models",
        "fake",
        "--json",
    ])
    .stdin(std::process::Stdio::null());
    for (k, v) in &envs {
        cmd.env(k, v);
    }
    let output = cmd.output().expect("discover models");
    assert!(
        output.status.success(),
        "discover failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let value: Value = serde_json::from_slice(&output.stdout).expect("json on stdout");
    assert_eq!(value["harness"], "fake");
    assert_eq!(value["models"], json!(["alpha", "beta", "gamma"]));

    // The throwaway session is gone: no socket, no registry entry.
    assert!(
        find_socket(&base.join("rt")).is_none(),
        "discovery session survived"
    );
}

/// A harness that never reaches the idle prompt: discovery fails loud on
/// stderr with a nonzero exit, and the session is still torn down.
#[test]
fn discover_models_fails_loud_when_never_ready() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = tmp.path();
    let (config_path, envs) = discover_tree(base);

    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aciddog-run"));
    scrub_ambient_env(&mut cmd);
    cmd.args([
        "--config",
        config_path.to_str().unwrap(),
        "discover",
        "models",
        "fake",
        "--json",
    ])
    // A spinner forever: busy, never idle.
    .env("FAKE_SCRIPT", "spin;sleep 60000")
    .stdin(std::process::Stdio::null());
    for (k, v) in &envs {
        cmd.env(k, v);
    }
    let output = cmd.output().expect("discover models");
    assert!(!output.status.success(), "discover must fail");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("timed out waiting for the fake prompt"),
        "unexpected stderr: {stderr}"
    );
    assert!(
        find_socket(&base.join("rt")).is_none(),
        "discovery session survived the failure"
    );
}

/// A startup failure inside the detached session host surfaces the child's
/// actual error on the caller's stderr — not just a pointer at runner.log.
/// (Regression: "run omp once so it creates its database" was invisible to
/// the bridge, which only saw "failed during startup".)
#[test]
fn detach_startup_failure_quotes_the_child_error() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let base = tmp.path();
    for sub in ["rt", "cfg", "cache", "data", "state"] {
        std::fs::create_dir_all(base.join(sub)).unwrap();
    }
    // Stub subman whose materialize always refuses with a distinctive reason.
    let stub = base.join("subman.sh");
    std::fs::write(
        &stub,
        "#!/bin/sh\nif [ \"$1\" = materialize ]; then\n  echo 'aciddog-subman: error: agent.db missing — run omp once first' >&2\n  exit 1\nfi\nexit 0\n",
    )
    .unwrap();
    std::fs::set_permissions(&stub, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_aciddog-run"));
    scrub_ambient_env(&mut cmd);
    cmd.args(["run", "--detach", "--subscription", "alt", "claude"])
        .stdin(std::process::Stdio::null());
    for (key, sub) in [
        ("ACIDDOG_RUN_RUNTIME_DIR", "rt"),
        ("ACIDDOG_RUN_CONFIG_DIR", "cfg"),
        ("ACIDDOG_RUN_CACHE_DIR", "cache"),
        ("ACIDDOG_RUN_DATA_DIR", "data"),
        ("ACIDDOG_RUN_STATE_DIR", "state"),
    ] {
        cmd.env(key, base.join(sub));
    }
    cmd.env("ACIDDOG_RUN_SUBMAN_BIN", &stub);
    let output = cmd.output().expect("run --detach");
    assert!(
        !output.status.success(),
        "materialize failure must fail the spawn"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("run omp once first"),
        "child's error not surfaced: {stderr}"
    );
    assert!(
        !stderr.contains("failed during startup (see"),
        "should quote the reason, not point at the log: {stderr}"
    );
}

/// Every spawn here must start from an explicit aciddog environment: this file
/// runs `aciddog-run` through both builders and most of those sites set no
/// `ACIDDOG_TASK_SOCKET` of their own, so an unscrubbed one reaches the real
/// task daemon and registers over the top of the outer agent's record.
#[test]
fn every_aciddog_run_spawn_scrubs_the_ambient_environment() {
    common::assert_spawns_are_scrubbed(include_str!("e2e_runner.rs"));
}
