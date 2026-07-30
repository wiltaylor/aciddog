//! taskbridge e2e: run `aciddog-run run fake` under a test PTY with a mock
//! aciddog-task daemon socket, and assert registration, idle mail delivery
//! (+ack), task nudges and deregistration on exit.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::{Value, json};

mod common;
use common::scrub_ambient_env;

/// A minimal aciddog-task daemon: records every call, serves canned data.
struct MockDaemon {
    socket: PathBuf,
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    mail: Arc<Mutex<Vec<Value>>>,
    tasks: Arc<Mutex<Vec<Value>>>,
    chat: Arc<Mutex<Vec<Value>>>,
}

impl MockDaemon {
    fn start(dir: &Path) -> MockDaemon {
        std::fs::create_dir_all(dir).unwrap();
        let socket = dir.join("daemon.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let daemon = MockDaemon {
            socket,
            calls: Arc::new(Mutex::new(Vec::new())),
            mail: Arc::new(Mutex::new(Vec::new())),
            tasks: Arc::new(Mutex::new(Vec::new())),
            chat: Arc::new(Mutex::new(Vec::new())),
        };
        let state = MockState {
            calls: Arc::clone(&daemon.calls),
            mail: Arc::clone(&daemon.mail),
            tasks: Arc::clone(&daemon.tasks),
            chat: Arc::clone(&daemon.chat),
        };
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = state.clone();
                std::thread::spawn(move || serve_conn(stream, state));
            }
        });
        daemon
    }

    fn saw(&self, method: &str) -> bool {
        self.calls.lock().unwrap().iter().any(|(m, _)| m == method)
    }

    fn call_params(&self, method: &str) -> Option<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .find(|(m, _)| m == method)
            .map(|(_, p)| p.clone())
    }

    fn wait_for(&self, method: &str, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.saw(method) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        false
    }
}

#[derive(Clone)]
struct MockState {
    calls: Arc<Mutex<Vec<(String, Value)>>>,
    mail: Arc<Mutex<Vec<Value>>>,
    tasks: Arc<Mutex<Vec<Value>>>,
    chat: Arc<Mutex<Vec<Value>>>,
}

fn serve_conn(stream: UnixStream, state: MockState) {
    let MockState {
        calls,
        mail,
        tasks,
        chat,
    } = state;
    let mut writer = match stream.try_clone() {
        Ok(w) => w,
        Err(_) => return,
    };
    let reader = BufReader::new(stream);
    for line in reader.lines() {
        let Ok(line) = line else { break };
        let Ok(req) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let method = req["method"].as_str().unwrap_or("").to_string();
        let params = req["params"].clone();
        let id = req["id"].clone();
        calls.lock().unwrap().push((method.clone(), params.clone()));
        let result = match method.as_str() {
            // The real daemon resolves an `id` register to that agent record,
            // so echo the requested id back: a session that registers under a
            // borrowed identity must not be able to hide behind a canned
            // `a-test` in the mail/task queries that follow.
            "agent.register" => {
                let resolved = params["id"].as_str().unwrap_or("a-test");
                json!({"agent": {"id": resolved, "name": "tester"}})
            }
            "agent.deregister" => json!({"agent": {"id": "a-test"}}),
            "subscribe" => json!({"subscribed": true, "seq": 0}),
            "daemon.info" => json!({"version": "test", "pid": 0, "seq": 0}),
            // Addressed like the real daemon: a mailbox holds one agent's mail,
            // so a session listing someone else's is visible as theft.
            "mail.list" => {
                let mailbox = params["mailbox"].as_str().unwrap_or("").to_string();
                let messages: Vec<Value> = mail
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|m| m["to"] == mailbox.as_str())
                    .cloned()
                    .collect();
                json!({"messages": messages})
            }
            "mail.ack" => {
                let acked: Vec<String> = params["ids"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_owned)
                            .collect()
                    })
                    .unwrap_or_default();
                mail.lock()
                    .unwrap()
                    .retain(|m| !acked.iter().any(|id| m["id"] == id.as_str()));
                json!({"acked": acked.len()})
            }
            "chat.pending" => {
                // Honour the single-chat scoping a dedicated instance asks for.
                let only = params["chat"].as_str().map(str::to_owned);
                let pending: Vec<Value> = chat
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|p| only.as_deref().is_none_or(|c| p["chat"] == c))
                    .cloned()
                    .collect();
                json!({"pending": pending})
            }
            "chat.ack" => {
                chat.lock()
                    .unwrap()
                    .retain(|p| p["message"]["id"] != params["message"]);
                json!({"ok": true})
            }
            "task.list" => {
                let assignee = params["assignee"].as_str().unwrap_or("").to_string();
                let matching: Vec<Value> = tasks
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|t| t["assignee"] == assignee.as_str())
                    .cloned()
                    .collect();
                json!({"tasks": matching})
            }
            "column.list" => json!({"columns": [
                {"id": "c-in-progress", "board": "ws1", "name": "In Progress",
                 "order": 0, "status": "in_progress"},
                {"id": "c-done", "board": "ws1", "name": "Done",
                 "order": 1, "status": "done"},
            ]}),
            _ => json!({}),
        };
        let response = json!({"jsonrpc": "2.0", "id": id, "result": result});
        if writeln!(writer, "{response}").is_err() {
            break;
        }
    }
}

struct TestSession {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
    _reader_thread: std::thread::JoinHandle<Vec<u8>>,
    _tmp: tempfile::TempDir,
    socket: PathBuf,
}

/// How one test session is launched. `Default` is the plain named session.
#[derive(Default)]
struct SessionOpts<'a> {
    mail_worker: bool,
    /// A dedicated chat instance: `ACIDDOG_CHAT_ID` scoped, and deliberately
    /// launched *without* `--task-agent` — it must never register an identity.
    chat_id: Option<&'a str>,
    /// A ticket-owned session: `ACIDDOG_TASK_TASK` plus the workspace-owned
    /// chat-log root the web bridge supplies.
    task_id: Option<&'a str>,
    /// Planted *before* the scrub: the variables a test run from inside an
    /// agent session would otherwise inherit.
    ambient: &'a [(&'a str, &'a str)],
    /// Planted *after* the scrub, so the child sees precisely what a child of
    /// an agent session sees. Combined with `stray` this is the impostor shape.
    inherited: &'a [(&'a str, &'a str)],
    /// Launch with no identity of its own: no `--task-agent`, no
    /// `--task-agent-id`. What `cargo test`, a script, or a command typed in an
    /// agent's shell produces.
    stray: bool,
}

/// Start `aciddog-run --task-agent tester run fake` against the mock daemon.
fn start_session(daemon: &MockDaemon) -> TestSession {
    start_session_opts(daemon, SessionOpts::default())
}

fn start_session_mode(daemon: &MockDaemon, mail_worker: bool) -> TestSession {
    start_session_opts(
        daemon,
        SessionOpts {
            mail_worker,
            ..SessionOpts::default()
        },
    )
}

fn start_chat_session(daemon: &MockDaemon, chat_id: &str) -> TestSession {
    start_session_opts(
        daemon,
        SessionOpts {
            chat_id: Some(chat_id),
            ..SessionOpts::default()
        },
    )
}

/// Like `start_session`, but with `ambient` planted on the child environment
/// *before* the scrub — standing in for the variables a test run from inside
/// an agent session would otherwise inherit.
fn start_session_with_ambient(daemon: &MockDaemon, ambient: &[(&str, &str)]) -> TestSession {
    start_session_opts(
        daemon,
        SessionOpts {
            ambient,
            ..SessionOpts::default()
        },
    )
}

fn start_task_session(daemon: &MockDaemon, task_id: &str) -> TestSession {
    start_session_opts(
        daemon,
        SessionOpts {
            task_id: Some(task_id),
            ..SessionOpts::default()
        },
    )
}

/// `aciddog-run run fake` carrying an *inherited* identity and nothing of its
/// own: no `--task-agent`, no `--task-agent-id`, the two identity variables
/// planted after the scrub. Byte-identical to what an agent's own shell hands a
/// child (t-4593a4d222d6).
fn start_stray_session<'a>(
    daemon: &MockDaemon,
    inherited: &'a [(&'a str, &'a str)],
) -> TestSession {
    start_session_opts(
        daemon,
        SessionOpts {
            inherited,
            stray: true,
            ..SessionOpts::default()
        },
    )
}

fn start_session_opts(daemon: &MockDaemon, opts: SessionOpts<'_>) -> TestSession {
    let SessionOpts {
        mail_worker,
        chat_id,
        task_id,
        ambient,
        inherited,
        stray,
    } = opts;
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
  task {{
    nudge_interval_ms = 500
    max_nudges = 3
  }}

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
    // `CommandBuilder` seeds its env from this process, so anything planted
    // here is indistinguishable from what a run inside an agent session
    // inherits — the scrub has to clear both alike.
    for (key, value) in ambient {
        cmd.env(key, value);
    }
    // Before the test's own cmd.env calls: the identity this session runs
    // under is the one set below, never the one the test runner inherited.
    scrub_ambient_env(&mut cmd);
    cmd.args(["--config", config_path.to_str().unwrap(), "run", "fake"]);
    match chat_id {
        Some(id) => {
            cmd.env("ACIDDOG_CHAT_AGENT", "tester");
            cmd.env("ACIDDOG_CHAT_ID", id);
        }
        None if !stray => cmd.args(["--task-agent", "tester"]),
        None => {}
    }
    cmd.env("ACIDDOG_RUN_RUNTIME_DIR", base.join("rt"));
    cmd.env("ACIDDOG_RUN_CONFIG_DIR", base.join("cfg"));
    cmd.env("ACIDDOG_RUN_CACHE_DIR", base.join("cache"));
    cmd.env("ACIDDOG_RUN_DATA_DIR", base.join("data"));
    cmd.env("ACIDDOG_RUN_STATE_DIR", base.join("state"));
    cmd.env("ACIDDOG_TASK_SOCKET", &daemon.socket);
    cmd.env("ACIDDOG_TASK_WORKSPACE", "ws1");
    if mail_worker {
        cmd.env("ACIDDOG_MAIL_WORKER", "1");
    }
    if let Some(task) = task_id {
        cmd.env("ACIDDOG_TASK_TASK", task);
        // Chat logging is a workspace launch: the bridge owns the root.
        cmd.env("ACIDDOG_CHAT_LOG_DIR", base.join("chatlogs"));
    }
    // Last, so an inherited identity is exactly what the process environment
    // would have held — the scrub above cannot have cleared it.
    for (key, value) in inherited {
        cmd.env(key, value);
    }
    let child = pty.slave.spawn_command(cmd).expect("spawn aciddog-run");
    drop(pty.slave);

    let mut reader = pty.master.try_clone_reader().unwrap();
    let reader_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = reader.read_to_end(&mut buf);
        buf
    });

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

/// A dedicated chat instance delivers its channel's messages and acks them —
/// without ever registering a task identity, reading mail or listing tasks.
/// That absence is the whole point: ticket and mail work cannot stall chat.
#[test]
fn chat_instance_delivers_without_a_task_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = MockDaemon::start(&tmp.path().join("taskd"));
    daemon.chat.lock().unwrap().push(json!({
        "chat": "ch-mine", "title": "Design review",
        "message": {"id": "cm-1", "chat": "ch-mine", "from": "user",
                    "body": "what do we think?", "sent_at": "2026-01-01T00:00:00Z"}
    }));
    // A message in a chat this instance does not serve must be left alone.
    daemon.chat.lock().unwrap().push(json!({
        "chat": "ch-other", "title": "Standup",
        "message": {"id": "cm-2", "chat": "ch-other", "from": "user",
                    "body": "not mine", "sent_at": "2026-01-01T00:00:01Z"}
    }));

    let _session = start_chat_session(&daemon, "ch-mine");
    assert!(
        daemon.wait_for("chat.ack", Duration::from_secs(30)),
        "chat message was never delivered and acked"
    );

    let acked = daemon.call_params("chat.ack").unwrap();
    assert_eq!(acked["chat"], "ch-mine");
    assert_eq!(acked["message"], "cm-1");
    assert_eq!(
        acked["participant"], "tester",
        "acks are keyed by definition name, not an agent id"
    );

    let pending = daemon.call_params("chat.pending").unwrap();
    assert_eq!(pending["participant"], "tester");
    assert_eq!(pending["workspace"], "ws1");
    assert_eq!(
        pending["chat"], "ch-mine",
        "a dedicated instance polls only its own channel"
    );
    assert!(
        daemon
            .chat
            .lock()
            .unwrap()
            .iter()
            .any(|p| p["chat"] == "ch-other"),
        "another chat's message must not be consumed"
    );

    for method in ["agent.register", "mail.list", "task.list"] {
        assert!(
            !daemon.saw(method),
            "a chat instance must not call {method}: it holds no task identity"
        );
    }
}

#[test]
fn mail_worker_drains_then_exits() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = MockDaemon::start(&tmp.path().join("taskd"));
    daemon.mail.lock().unwrap().push(json!({
        "id": "m-worker", "from": "user", "to": "a-test", "task": null,
        "body": "organize this", "sent_at": "2026-01-01T00:00:00Z", "acked_at": null
    }));
    let mut session = start_session_mode(&daemon, true);
    assert!(daemon.wait_for("mail.ack", Duration::from_secs(30)));
    let deadline = Instant::now() + Duration::from_secs(15);
    while session.child.try_wait().unwrap().is_none() {
        assert!(
            Instant::now() < deadline,
            "mail worker did not exit after draining"
        );
        std::thread::sleep(Duration::from_millis(100));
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
    v["result"].clone()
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

fn wait_screen_contains(socket: &Path, needle: &str, timeout: Duration) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if screen_text(socket).contains(needle) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    false
}

#[test]
fn registers_delivers_mail_and_deregisters() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = MockDaemon::start(&tmp.path().join("taskd"));
    daemon.mail.lock().unwrap().push(json!({
        "id": "m-1", "from": "user", "to": "a-test", "task": null,
        "body": "mailcheck please", "sent_at": "2026-01-01T00:00:00Z", "acked_at": null
    }));

    let mut session = start_session(&daemon);

    // Registration carries the flag name + session facts.
    assert!(
        daemon.wait_for("agent.register", Duration::from_secs(10)),
        "agent.register never arrived"
    );
    let reg = daemon.call_params("agent.register").unwrap();
    assert_eq!(reg["name"], "tester");
    assert_eq!(reg["harness"], "fake");
    assert_eq!(reg["workspace"], "ws1");
    assert!(reg["run_pid"].as_u64().is_some());
    assert!(
        reg["run_socket"].as_str().unwrap_or("").contains(".sock"),
        "{reg}"
    );
    assert!(daemon.wait_for("subscribe", Duration::from_secs(10)));

    // Once the fake harness settles idle, the mail prompt is typed into the
    // PTY and acked. (settle 3s + poll tick 5s → well under 30s.)
    assert!(
        daemon.wait_for("mail.ack", Duration::from_secs(30)),
        "mail was never delivered+acked; calls: {:?}",
        daemon.calls.lock().unwrap()
    );
    assert!(daemon.mail.lock().unwrap().is_empty(), "mail not acked");
    // The injected prompt reached the harness's stdin: the fake harness reacts
    // to each injected line with an "unknown command" display (it clears the
    // screen per command, so the prompt text itself doesn't persist).
    assert!(
        wait_screen_contains(&session.socket, "unknown command", Duration::from_secs(10)),
        "injection never reached the harness:\n{}",
        screen_text(&session.socket)
    );

    // Exit deregisters the persistent (name-based) registration.
    rpc(
        &session.socket,
        "keys.send",
        json!({"input": [{"text": "exit 0"}, {"key": "Enter"}]}),
    );
    assert!(
        daemon.wait_for("agent.deregister", Duration::from_secs(10)),
        "no deregister; calls: {:?}",
        daemon.calls.lock().unwrap()
    );
    let _ = session.child.wait();
}

/// A test run from inside an aciddog-run agent session inherits that session's
/// `ACIDDOG_TASK_*`/`ACIDDOG_CHAT_*` environment. None of it may reach a test
/// session: an inherited `ACIDDOG_TASK_AGENT` alone makes the child register by
/// `id` (a reconnect) instead of by the `--task-agent` name, and an inherited
/// `ACIDDOG_CHAT_ID` makes it chat-only with no task identity at all.
#[test]
fn ambient_agent_environment_never_reaches_the_session() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = MockDaemon::start(&tmp.path().join("taskd"));
    let outer_chat_logs = tmp.path().join("outer-chat-logs");
    std::fs::create_dir_all(&outer_chat_logs).unwrap();

    let mut session = start_session_with_ambient(
        &daemon,
        &[
            ("ACIDDOG_TASK_AGENT", "a-outer"),
            ("ACIDDOG_TASK_TASK", "t-outer"),
            ("ACIDDOG_TASK_RUNTIME_DIR", tmp.path().to_str().unwrap()),
            ("ACIDDOG_MAIL_WORKER", "1"),
            ("ACIDDOG_PINNED_AGENT", "1"),
            ("ACIDDOG_CHAT_AGENT", "outer-agent"),
            ("ACIDDOG_CHAT_ID", "ch-outer"),
            ("ACIDDOG_CHAT_LOG_DIR", outer_chat_logs.to_str().unwrap()),
        ],
    );

    // Registering at all proves `ACIDDOG_CHAT_ID` was dropped — a chat-only
    // session never registers. Registering by name proves the two
    // `ACIDDOG_TASK_*` were too.
    assert!(
        daemon.wait_for("agent.register", Duration::from_secs(10)),
        "no registration: an inherited ACIDDOG_CHAT_ID made this chat-only"
    );
    let reg = daemon.call_params("agent.register").unwrap();
    assert_eq!(reg["name"], "tester");
    assert_eq!(
        reg["id"],
        Value::Null,
        "inherited ACIDDOG_TASK_AGENT reached the session: {reg}"
    );
    assert_eq!(
        reg["task"],
        Value::Null,
        "inherited ACIDDOG_TASK_TASK reached the session: {reg}"
    );

    // The registry entry carries the flags the remaining variables would flip.
    let entry = registry_entry(&session.socket);
    assert_eq!(
        entry["mail_worker"], false,
        "inherited ACIDDOG_MAIL_WORKER made this a drain-then-exit worker: {entry}"
    );
    assert_eq!(
        entry["pinned"], false,
        "inherited ACIDDOG_PINNED_AGENT reached the session: {entry}"
    );
    assert_eq!(entry["chat"], false, "{entry}");
    assert_eq!(entry["chat_id"], Value::Null, "{entry}");

    assert!(
        !daemon.saw("chat.pending"),
        "inherited ACIDDOG_CHAT_AGENT gave this task session a chat identity"
    );
    assert!(
        std::fs::read_dir(&outer_chat_logs)
            .unwrap()
            .next()
            .is_none(),
        "transcripts were written into the outer session's chat-log dir"
    );

    rpc(
        &session.socket,
        "keys.send",
        json!({"input": [{"text": "exit 0"}, {"key": "Enter"}]}),
    );
    let _ = session.child.wait();
}

/// The session's `<pid>.json` registry entry, written next to its socket.
fn registry_entry(socket: &Path) -> Value {
    let path = socket.with_extension("json");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(entry) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        {
            return entry;
        }
        assert!(
            Instant::now() < deadline,
            "registry entry {} never appeared",
            path.display()
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The chat-log attach carries the caller's identity. Anything an agent
/// shells out to inherits `ACIDDOG_TASK_AGENT` + `ACIDDOG_TASK_TASK` and can
/// otherwise pile its own "Agent chat session" entries onto the ticket; the
/// daemon drops the call when the pid isn't the one on the agent's record, so
/// the pid has to be on the wire.
#[test]
fn chat_log_attach_identifies_the_calling_session() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = MockDaemon::start(&tmp.path().join("taskd"));
    let mut session = start_task_session(&daemon, "t-99");

    assert!(
        daemon.wait_for("task.worklog.attach_chat", Duration::from_secs(15)),
        "chat log was never attached; calls: {:?}",
        daemon.calls.lock().unwrap()
    );
    let attach = daemon.call_params("task.worklog.attach_chat").unwrap();
    assert_eq!(attach["id"], "t-99");
    assert_eq!(
        attach["agent"], "a-test",
        "the resolved agent id rides along"
    );
    let reg = daemon.call_params("agent.register").unwrap();
    assert_eq!(
        attach["run_pid"], reg["run_pid"],
        "the attach must claim the pid the registration recorded"
    );

    let _ = session.child.kill();
    let _ = session.child.wait();
}

#[test]
fn nudges_idle_agent_with_assigned_task() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = MockDaemon::start(&tmp.path().join("taskd"));
    daemon.tasks.lock().unwrap().push(json!({
        "id": "t-42", "board": "ws1", "title": "finish the report",
        "column": "c-in-progress", "assignee": "a-test", "parent": null
    }));

    let mut session = start_session(&daemon);
    assert!(daemon.wait_for("agent.register", Duration::from_secs(10)));

    // Idle + assigned task + no mail → nudge typed into the PTY.
    assert!(
        daemon.wait_for("task.list", Duration::from_secs(30)),
        "task.list never queried; calls: {:?}",
        daemon.calls.lock().unwrap()
    );
    assert!(
        wait_screen_contains(&session.socket, "t-42", Duration::from_secs(30)),
        "nudge never hit the screen:\n{}",
        screen_text(&session.socket)
    );

    let _ = session.child.kill();
    let _ = session.child.wait();
}

/// An identity is a flag, never an environment. A session handed an inherited
/// `ACIDDOG_TASK_AGENT`/`ACIDDOG_TASK_TASK` and nothing of its own registers
/// nothing at all: no `agent.register` under the borrowed id, no `mail.list` on
/// that mailbox, no `task.list` for that assignee, and the incumbent's mail is
/// still there afterwards (t-4593a4d222d6).
///
/// This is the inversion of the triage probe. Before the fix every assertion
/// here failed: the session registered as `a-outer`, injected and acked the
/// real worker's mail, and typed a check-in prompt for `t-outer`.
#[test]
fn an_inherited_identity_registers_nothing_and_takes_no_mail() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = MockDaemon::start(&tmp.path().join("taskd"));
    daemon.mail.lock().unwrap().push(json!({
        "id": "m-1", "from": "user", "to": "a-outer", "task": "t-outer",
        "body": "answer for the real worker", "sent_at": "2026-01-01T00:00:00Z",
        "acked_at": null
    }));
    daemon.tasks.lock().unwrap().push(json!({
        "id": "t-outer", "board": "ws1", "title": "the incumbent's card",
        "column": "c-in-progress", "assignee": "a-outer", "parent": null
    }));

    let mut session = start_stray_session(
        &daemon,
        &[
            ("ACIDDOG_TASK_AGENT", "a-outer"),
            ("ACIDDOG_TASK_TASK", "t-outer"),
        ],
    );

    // Generous: the driver settles for 3s and polls every 5s, and the probe saw
    // the register land inside 10s and the mail inside 40s.
    std::thread::sleep(Duration::from_secs(20));
    for method in ["agent.register", "subscribe", "mail.list", "task.list"] {
        assert!(
            !daemon.saw(method),
            "a session with no identity of its own called {method}; calls: {:?}",
            daemon.calls.lock().unwrap()
        );
    }
    assert_eq!(
        daemon.mail.lock().unwrap().len(),
        1,
        "the incumbent's mail was consumed by a session that is not the incumbent"
    );
    assert!(
        !screen_text(&session.socket).contains("t-outer"),
        "the incumbent's card was nudged on a stray session's screen:\n{}",
        screen_text(&session.socket)
    );

    let _ = session.child.kill();
    let _ = session.child.wait();
}

/// The other half of the hazard: `pty::spawn` builds the harness command on the
/// *inherited* environment, so a stray session's harness — and every
/// `aciddog-task` command it runs — used to carry the parent's badge even when
/// `aciddog-run` itself set nothing. The scrub is targeted, not wholesale: a
/// variable that is not an identity still rides through.
#[test]
fn the_harness_child_carries_only_this_sessions_identity() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = MockDaemon::start(&tmp.path().join("taskd"));
    let mut stray = start_stray_session(
        &daemon,
        &[
            ("ACIDDOG_TASK_AGENT", "a-outer"),
            ("ACIDDOG_TASK_TASK", "t-outer"),
            ("HARNESS_ENV_WITNESS", "inherited"),
        ],
    );
    let env = harness_environ(&stray.socket);
    for key in ["ACIDDOG_TASK_AGENT", "ACIDDOG_TASK_TASK"] {
        assert!(
            !env.lines().any(|line| line.starts_with(&format!("{key}="))),
            "{key} reached a stray session's harness:\n{env}"
        );
    }
    assert!(
        env.lines()
            .any(|line| line == "HARNESS_ENV_WITNESS=inherited"),
        "the scrub is meant to drop identity keys, not the whole environment:\n{env}"
    );
    let _ = stray.child.kill();
    let _ = stray.child.wait();

    // A legitimate ticket session still exports both: that pair is what makes
    // `aciddog-task` inside the harness know who it is and which card it holds.
    let mut owned = start_task_session(&daemon, "t-99");
    let env = harness_environ(&owned.socket);
    for expected in [
        "ACIDDOG_TASK_AGENT=a-test",
        "ACIDDOG_TASK_TASK=t-99",
        "ACIDDOG_TASK_WORKSPACE=ws1",
    ] {
        assert!(
            env.lines().any(|line| line == expected),
            "{expected} missing from a legitimate session's harness:\n{env}"
        );
    }
    let _ = owned.child.kill();
    let _ = owned.child.wait();

    // A chat instance holds no task identity, but `aciddog-task chat post`
    // inside its harness posts as ACIDDOG_CHAT_AGENT — which used to arrive by
    // inheritance alone and now has to be pushed back explicitly.
    let mut chat = start_chat_session(&daemon, "ch-mine");
    let env = harness_environ(&chat.socket);
    for expected in ["ACIDDOG_CHAT_AGENT=tester", "ACIDDOG_TASK_WORKSPACE=ws1"] {
        assert!(
            env.lines().any(|line| line == expected),
            "{expected} missing from a chat instance's harness:\n{env}"
        );
    }
    assert!(
        !env.lines()
            .any(|line| line.starts_with("ACIDDOG_TASK_AGENT=")),
        "a chat instance's harness must hold no mailbox identity:\n{env}"
    );
    let _ = chat.child.kill();
    let _ = chat.child.wait();
}

/// The environment of the harness `aciddog-run` spawned, from `/proc`. The
/// session's pid is its socket's file stem.
fn harness_environ(socket: &Path) -> String {
    let run_pid: u32 = socket
        .file_stem()
        .and_then(|s| s.to_str())
        .and_then(|s| s.parse().ok())
        .expect("session pid from the socket name");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let children = std::fs::read_to_string(format!("/proc/{run_pid}/task/{run_pid}/children"))
            .unwrap_or_default();
        let found = children.split_whitespace().find_map(|pid| {
            std::fs::read(format!("/proc/{pid}/environ"))
                .ok()
                .map(|bytes| String::from_utf8_lossy(&bytes).replace('\0', "\n"))
        });
        if let Some(env) = found {
            return env;
        }
        assert!(
            Instant::now() < deadline,
            "no harness child of {run_pid} appeared"
        );
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Same guard as e2e_runner: no spawn may inherit the ambient environment.
#[test]
fn every_aciddog_run_spawn_scrubs_the_ambient_environment() {
    common::assert_spawns_are_scrubbed(include_str!("e2e_taskbridge.rs"));
}
