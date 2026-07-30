//! End-to-end tests: spawn the real daemon binary against a temp tree, then
//! drive it over the raw socket and through the CLI.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64_STANDARD;
use predicates::prelude::PredicateBooleanExt;
use serde_json::{Value, json};

struct Daemon {
    tmp: tempfile::TempDir,
    child: Child,
    socket: PathBuf,
}

impl Daemon {
    fn start() -> Daemon {
        let tmp = tempfile::TempDir::new().unwrap();
        Self::start_in(tmp)
    }

    fn start_in(tmp: tempfile::TempDir) -> Daemon {
        let socket = tmp.path().join("daemon.sock");
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aciddog-task"));
        cmd.arg("daemon")
            .env("ACIDDOG_TASK_DATA_DIR", tmp.path().join("data"))
            .env("ACIDDOG_TASK_STATE_DIR", tmp.path().join("state"))
            .env("ACIDDOG_TASK_RUNTIME_DIR", tmp.path().join("run"))
            .env("ACIDDOG_TASK_CONFIG_DIR", tmp.path().join("config"))
            .env("ACIDDOG_TASK_SOCKET", &socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        let child = cmd.spawn().expect("daemon spawns");
        let daemon = Daemon { tmp, child, socket };
        daemon.wait_for(|| UnixStream::connect(&daemon.socket).is_ok(), "socket up");
        daemon
    }

    fn wait_for(&self, cond: impl Fn() -> bool, what: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if cond() {
                return;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        panic!("timed out waiting for {what}");
    }

    /// One request over a fresh connection; panics on transport errors,
    /// returns the raw response value (result or error).
    fn rpc_raw(&self, method: &str, params: Value) -> Value {
        let stream = UnixStream::connect(&self.socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        writeln!(
            writer,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
        )
        .unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn rpc(&self, method: &str, params: Value) -> Value {
        let resp = self.rpc_raw(method, params);
        assert!(
            resp.get("error").is_none_or(Value::is_null),
            "rpc {method} failed: {resp}"
        );
        resp["result"].clone()
    }

    /// Stop this daemon and start a fresh one on the same state directory —
    /// what survives a restart is what is really persisted. The tempdir is
    /// moved out before `Drop` so it outlives the old process; the placeholder
    /// left behind is what `Drop` cleans up.
    fn restart(mut self) -> Daemon {
        let tmp = std::mem::replace(&mut self.tmp, tempfile::TempDir::new().unwrap());
        let _ = self.child.kill();
        let _ = self.child.wait();
        drop(self);
        Daemon::start_in(tmp)
    }

    fn cli(&self) -> assert_cmd::Command {
        let mut cmd = assert_cmd::Command::cargo_bin("aciddog-task").unwrap();
        cmd.env("ACIDDOG_TASK_SOCKET", &self.socket);
        cmd.env_remove("ACIDDOG_TASK_AGENT");
        cmd.env_remove("ACIDDOG_TASK_WORKSPACE");
        cmd
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Column id of `name` on `board`, via column.list.
fn col_id(d: &Daemon, board: &str, name: &str) -> String {
    d.rpc("column.list", json!({"board": board}))["columns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_string()
}

#[test]
fn board_crud_and_mail() {
    let d = Daemon::start();

    // board.get lazily seeds the board from the defaults.
    let board = d.rpc("board.get", json!({"board": "ws1"}));
    assert_eq!(board["board"]["id"], "ws1");
    let cols = board["columns"].as_array().unwrap();
    assert_eq!(cols.len(), 5);
    assert_eq!(cols[0]["name"], "Backlog");
    assert_eq!(
        cols[4]["name"], "Done",
        "rightmost column is the done column"
    );
    assert_eq!(cols[4]["board"], "ws1");

    // Agent registration (workspace-scoped) + task CRUD.
    let agent =
        d.rpc("agent.register", json!({"name": "dev", "workspace": "ws1"}))["agent"].clone();
    assert_eq!(agent["workspace"], "ws1");
    let task = d.rpc(
        "task.create",
        json!({"board": "ws1", "title": "build the thing", "description": "details"}),
    )["task"]
        .clone();
    let task_id = task["id"].as_str().unwrap();
    assert_eq!(task["column"], cols[0]["id"]);
    assert_eq!(task["board"], "ws1");

    // Movement follows transitions: Backlog can't jump to Done, but its
    // neighbor Ready (by column *name*) is fine.
    let resp = d.rpc_raw("task.move", json!({"id": task_id, "to": "Done"}));
    assert_eq!(resp["error"]["code"], -32009, "{resp}");
    let moved = d.rpc("task.move", json!({"id": task_id, "to": "Ready"}));
    assert_eq!(moved["task"]["column"], cols[1]["id"]);

    // Assign / worklog / subtask.
    d.rpc("task.assign", json!({"id": task_id, "agent": "dev"}));
    d.rpc(
        "task.worklog.append",
        json!({"id": task_id, "text": "started", "author": agent["id"]}),
    );
    let sub = d.rpc(
        "task.create",
        json!({"board": "ws1", "title": "subtask", "parent": task_id}),
    )["task"]
        .clone();
    let got = d.rpc("task.get", json!({"id": task_id}));
    assert_eq!(got["children"][0]["id"], sub["id"]);
    assert_eq!(got["task"]["worklog"][0]["text"], "started");

    // Mail round-trip with name resolution.
    d.rpc(
        "mail.send",
        json!({"to": "dev", "body": "hello agent", "from": "user"}),
    );
    let inbox = d.rpc(
        "mail.list",
        json!({"mailbox": agent["id"], "unread_only": true}),
    );
    assert_eq!(inbox["messages"][0]["body"], "hello agent");
    let unread = d.rpc("mail.unread", json!({}));
    assert_eq!(unread["counts"][agent["id"].as_str().unwrap()], 1);
    let msg_id = inbox["messages"][0]["id"].clone();
    d.rpc("mail.ack", json!({"ids": [msg_id]}));
    assert!(
        d.rpc(
            "mail.list",
            json!({"mailbox": agent["id"], "unread_only": true})
        )["messages"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Email-style extras: subject + attachment on send, fetch, archive.
    let sent = d.rpc(
        "mail.send",
        json!({
            "to": "user", "from": agent["id"], "body": "see the log",
            "subject": "Build failed",
            "attachments": [{"name": "build.log", "data": BASE64_STANDARD.encode(b"boom")}],
        }),
    )["message"]
        .clone();
    assert_eq!(sent["subject"], "Build failed");
    assert_eq!(sent["attachments"][0]["name"], "build.log");
    let fetched = d.rpc(
        "mail.attachment.get",
        json!({"message": sent["id"], "file": "build.log"}),
    );
    assert_eq!(
        BASE64_STANDARD
            .decode(fetched["data"].as_str().unwrap())
            .unwrap(),
        b"boom"
    );
    // Archiving implies ack: the user's unread count drops without mail.ack.
    d.rpc("mail.archive", json!({"ids": [sent["id"]]}));
    let unread = d.rpc("mail.unread", json!({}));
    assert!(unread["counts"]["user"].is_null(), "{unread}");
    let listed = d.rpc("mail.list", json!({"mailbox": "user"}));
    assert!(listed["messages"][0]["archived_at"].is_string());
    d.rpc("mail.unarchive", json!({"ids": [sent["id"]]}));

    // Deregister flips the agent offline but keeps it.
    d.rpc("agent.deregister", json!({"id": "dev"}));
    let agents = d.rpc("agent.list", json!({}));
    assert_eq!(agents["agents"][0]["status"], "offline");
}

#[test]
fn boards_are_isolated_and_deletable() {
    let d = Daemon::start();
    d.rpc("board.get", json!({"board": "ws1"}));
    d.rpc("board.get", json!({"board": "ws2"}));

    let t1 = d.rpc("task.create", json!({"board": "ws1", "title": "one"}))["task"].clone();
    d.rpc("task.create", json!({"board": "ws2", "title": "two"}));

    // Board snapshots are scoped.
    let b1 = d.rpc("board.get", json!({"board": "ws1"}));
    assert_eq!(b1["tasks"].as_array().unwrap().len(), 1);
    assert_eq!(b1["tasks"][0]["title"], "one");

    // Cross-board move is rejected (ws2's column id is unknown on ws1).
    let ws2_done = col_id(&d, "ws2", "Done");
    let resp = d.rpc_raw(
        "task.move",
        json!({"id": t1["id"].as_str().unwrap(), "to": ws2_done}),
    );
    assert_eq!(resp["error"]["code"], -32004, "{resp}");

    // Delete cascades; the other board is untouched; re-get reseeds.
    d.rpc("board.delete", json!({"board": "ws1"}));
    let resp = d.rpc_raw("task.get", json!({"id": t1["id"].as_str().unwrap()}));
    assert_eq!(resp["error"]["code"], -32004, "{resp}");
    let b2 = d.rpc("board.get", json!({"board": "ws2"}));
    assert_eq!(b2["tasks"].as_array().unwrap().len(), 1);
    let b1 = d.rpc("board.get", json!({"board": "ws1"}));
    assert_eq!(b1["columns"].as_array().unwrap().len(), 5);
    assert!(b1["tasks"].as_array().unwrap().is_empty());
}

#[test]
fn reassign_moves_task_and_clears_assignee() {
    let d = Daemon::start();
    d.rpc("board.get", json!({"board": "ws1"}));
    d.rpc("agent.register", json!({"name": "dev", "workspace": "ws1"}));

    let root = d.rpc("task.create", json!({"board": "ws1", "title": "root"}))["task"].clone();
    let root_id = root["id"].as_str().unwrap();
    let child = d.rpc(
        "task.create",
        json!({"board": "ws1", "title": "child", "parent": root_id}),
    )["task"]
        .clone();
    d.rpc("task.assign", json!({"id": root_id, "agent": "dev"}));

    // Reassign to a board that doesn't exist yet — it auto-creates.
    let moved = d.rpc("task.reassign", json!({"id": root_id, "board": "ws2"}))["task"].clone();
    assert_eq!(moved["board"], "ws2");
    assert!(moved["assignee"].is_null());
    let ws2_first = d.rpc("board.get", json!({"board": "ws2"}))["columns"][0]["id"].clone();
    assert_eq!(moved["column"], ws2_first);
    // Subtask came along.
    let child_now = d.rpc(
        "task.get",
        json!({"id": child["id"].as_str().unwrap(), "with_children": false}),
    )["task"]
        .clone();
    assert_eq!(child_now["board"], "ws2");
    // Worklog records the move.
    assert!(
        moved["worklog"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| w["text"].as_str().unwrap_or("").contains("reassigned"))
    );
}

#[test]
fn defaults_roundtrip_and_seed_new_boards() {
    let d = Daemon::start();
    let defaults = d.rpc("defaults.get", json!({}));
    assert_eq!(defaults["columns"].as_array().unwrap().len(), 5);

    d.rpc(
        "defaults.set",
        json!({"columns": [
            {"name": "Now", "description": "Being worked"},
            {"name": "Done"},
        ]}),
    );
    // Existing boards keep their columns; new boards get the new defaults.
    let b = d.rpc("board.get", json!({"board": "fresh"}));
    let cols = b["columns"].as_array().unwrap();
    assert_eq!(cols.len(), 2);
    assert_eq!(cols[0]["name"], "Now");
    assert_eq!(cols[0]["description"], "Being worked");

    // Validation errors surface as -32602.
    let resp = d.rpc_raw("defaults.set", json!({"columns": []}));
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
    let resp = d.rpc_raw(
        "defaults.set",
        json!({"columns": [{"name": "X"}, {"name": "x"}]}),
    );
    assert_eq!(resp["error"]["code"], -32602, "{resp}");
}

#[test]
fn subscribe_streams_change_events() {
    let d = Daemon::start();

    let stream = UnixStream::connect(&d.socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    writeln!(
        writer,
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": "subscribe", "params": {}})
    )
    .unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let ack: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(ack["result"]["subscribed"], true);

    // Mutate from another connection: first view creates the board, then the
    // task lands on it.
    d.rpc("board.get", json!({"board": "ws1"}));
    let task = d.rpc("task.create", json!({"board": "ws1", "title": "evented"}))["task"].clone();

    line.clear();
    reader.read_line(&mut line).unwrap();
    let event: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(event["method"], "event");
    assert_eq!(event["params"]["kind"], "board.created");
    line.clear();
    reader.read_line(&mut line).unwrap();
    let event: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(event["params"]["kind"], "task.created");
    assert_eq!(event["params"]["payload"]["task"]["id"], task["id"]);
}

#[test]
fn state_survives_daemon_restart_and_backs_up_old_format() {
    // Keep the tree alive across both daemon lifetimes.
    let root = tempfile::TempDir::new().unwrap();
    let socket = root.path().join("daemon.sock");
    // A v1-format state file from before the boards rework: backed up, not read.
    let data_dir = root.path().join("data");
    std::fs::create_dir_all(&data_dir).unwrap();
    std::fs::write(
        data_dir.join("state.json"),
        r#"{"version":1,"seq":42,"columns":[],"agents":[],"templates":[],"tasks":[],"messages":[]}"#,
    )
    .unwrap();

    let daemon_cmd = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aciddog-task"));
        cmd.arg("daemon")
            .env("ACIDDOG_TASK_DATA_DIR", &data_dir)
            .env("ACIDDOG_TASK_STATE_DIR", root.path().join("state"))
            .env("ACIDDOG_TASK_RUNTIME_DIR", root.path().join("run"))
            .env("ACIDDOG_TASK_CONFIG_DIR", root.path().join("config"))
            .env("ACIDDOG_TASK_SOCKET", &socket)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        cmd
    };
    let wait_socket = || {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline && UnixStream::connect(&socket).is_err() {
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    let rpc = |method: &str, params: Value| -> Value {
        let stream = UnixStream::connect(&socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        writeln!(
            writer,
            "{}",
            json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
        )
        .unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str::<Value>(&line).unwrap()["result"].clone()
    };

    let mut first = daemon_cmd().spawn().unwrap();
    wait_socket();
    // The incompatible file was moved aside and we started fresh.
    assert!(data_dir.join("state.json.bak").exists());
    rpc("board.get", json!({"board": "ws1"}));
    rpc("task.create", json!({"board": "ws1", "title": "persisted"}));
    let _ = first.kill();
    let _ = first.wait();

    let mut second = daemon_cmd().spawn().unwrap();
    wait_socket();
    let tasks = rpc("task.list", json!({"board": "ws1"}));
    assert_eq!(tasks["tasks"][0]["title"], "persisted");
    let _ = second.kill();
    let _ = second.wait();
}

#[test]
fn cli_end_to_end() {
    let d = Daemon::start();
    d.rpc("board.get", json!({"board": "ws1"}));

    // Board identity comes from the env…
    d.cli()
        .env("ACIDDOG_TASK_WORKSPACE", "ws1")
        .args(["task", "add", "from the cli", "--desc", "cli made this"])
        .assert()
        .success()
        .stdout(predicates::str::contains("created task t-"));
    // …or the --board flag.
    d.cli()
        .args(["board", "--board", "ws1"])
        .assert()
        .success()
        .stdout(predicates::str::contains("from the cli"));
    // Without either, board-scoped commands fail fast.
    d.cli()
        .arg("board")
        .assert()
        .failure()
        .stderr(predicates::str::contains("ACIDDOG_TASK_WORKSPACE"));

    // --json output is machine-parseable.
    let out = d
        .cli()
        .args(["--json", "task", "list", "--board", "ws1"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let parsed: Value = serde_json::from_slice(&out).unwrap();
    let task_id = parsed["tasks"][0]["id"].as_str().unwrap().to_string();

    // Identity: with ACIDDOG_TASK_AGENT set, worklog author is the agent.
    let agent = d.rpc(
        "agent.register",
        json!({"name": "worker", "workspace": "ws1"}),
    )["agent"]
        .clone();
    let agent_id = agent["id"].as_str().unwrap();
    d.cli()
        .env("ACIDDOG_TASK_AGENT", agent_id)
        .args(["task", "log", &task_id, "did a thing"])
        .assert()
        .success();
    let got = d.rpc("task.get", json!({"id": task_id}));
    assert_eq!(got["task"]["worklog"][0]["author"], agent_id);

    // mail inbox defaults to the caller's identity.
    d.cli()
        .args(["mail", "send", "worker", "ping", "--task", &task_id])
        .assert()
        .success();
    d.cli()
        .env("ACIDDOG_TASK_AGENT", agent_id)
        .args(["mail", "inbox", "--unread"])
        .assert()
        .success()
        .stdout(predicates::str::contains("ping"));

    // Subject + attachment travel through send; `mail get` fetches the file
    // (text prints to stdout); archived mail leaves the default inbox view.
    let attach_path = d.tmp.path().join("report.txt");
    std::fs::write(&attach_path, "all green").unwrap();
    d.cli()
        .env("ACIDDOG_TASK_AGENT", agent_id)
        .args(["mail", "send", "user", "details attached"])
        .args(["--subject", "Nightly report"])
        .arg("--attach")
        .arg(&attach_path)
        .assert()
        .success();
    let user_mail = d.rpc("mail.list", json!({"mailbox": "user"}));
    let mail_id = user_mail["messages"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(user_mail["messages"][0]["subject"], "Nightly report");
    d.cli()
        .args(["mail", "get", &mail_id, "report.txt"])
        .assert()
        .success()
        .stdout(predicates::str::contains("all green"));
    d.cli()
        .args(["mail", "inbox"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Nightly report"));
    d.cli()
        .args(["mail", "archive", &mail_id])
        .assert()
        .success()
        .stdout(predicates::str::contains("archived 1"));
    d.cli()
        .args(["mail", "inbox"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Nightly report").not());
    d.cli()
        .args(["mail", "inbox", "--archived"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Nightly report"));

    // Blocking and questions: asking blocks the card; task show points at
    // the pending questions.
    d.cli()
        .env("ACIDDOG_TASK_AGENT", agent_id)
        .args([
            "task",
            "ask",
            &task_id,
            "Which db?",
            "--kind",
            "single",
            "--option",
            "sqlite",
            "--option",
            "postgres",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("blocked until the user answers"));
    let got = d.rpc("task.get", json!({"id": task_id}));
    assert!(got["task"]["blocked"].is_object(), "{got}");
    d.cli()
        .args(["task", "questions", &task_id])
        .assert()
        .success()
        .stdout(predicates::str::contains("Which db?"))
        .stdout(predicates::str::contains("(pending)"));
    // Manual unblock is refused while a question awaits its answer.
    d.cli()
        .args(["task", "unblock", &task_id])
        .assert()
        .failure();
    let q_id = got["task"]["questions"][0]["id"].as_str().unwrap();
    d.rpc(
        "task.question.answer",
        json!({"id": task_id, "answers": [{"question": q_id, "selected": ["sqlite"]}]}),
    );
    let got = d.rpc("task.get", json!({"id": task_id}));
    assert!(got["task"]["blocked"].is_null(), "{got}");

    // task done completes via the daemon — but only along the transitions,
    // so walk the card from Backlog to Review first.
    for col in ["Ready", "In Progress", "Review"] {
        d.rpc("task.move", json!({"id": task_id, "to": col}));
    }
    d.cli()
        .args(["task", "done", &task_id])
        .assert()
        .success()
        .stdout(predicates::str::contains("completed"));
    let got = d.rpc("task.get", json!({"id": task_id}));
    assert_eq!(got["task"]["column"], col_id(&d, "ws1", "Done"));

    // task reassign moves boards; defaults show lists the blueprint.
    d.cli()
        .args(["task", "reassign", &task_id, "--board", "ws2"])
        .assert()
        .success()
        .stdout(predicates::str::contains("reassigned"));
    let got = d.rpc("task.get", json!({"id": task_id}));
    assert_eq!(got["task"]["board"], "ws2");
    d.cli()
        .args(["defaults", "show"])
        .assert()
        .success()
        .stdout(predicates::str::contains("Done [done]"));
}

#[test]
fn attachments_cli_end_to_end() {
    let d = Daemon::start();
    d.rpc("board.get", json!({"board": "ws1"}));
    let task = d.rpc("task.create", json!({"board": "ws1", "title": "files"}));
    let task_id = task["task"]["id"].as_str().unwrap().to_string();

    let src_dir = tempfile::TempDir::new().unwrap();
    let png = src_dir.path().join("shot.png");
    let png_bytes: Vec<u8> = (0..=255u8).cycle().take(1024).collect();
    std::fs::write(&png, &png_bytes).unwrap();
    let md = src_dir.path().join("notes.md");
    std::fs::write(&md, "# findings\nsee shot.png").unwrap();

    // attach add + list.
    d.cli()
        .args(["task", "attach", "add", &task_id, png.to_str().unwrap()])
        .assert()
        .success()
        .stdout(predicates::str::contains("attached shot.png"));
    d.cli()
        .args(["task", "attach", "list", &task_id])
        .assert()
        .success()
        .stdout(predicates::str::contains("shot.png"))
        .stdout(predicates::str::contains("image/png"));

    // Binary round-trips byte-for-byte through --out.
    let out = src_dir.path().join("back.png");
    d.cli()
        .args([
            "task",
            "attach",
            "get",
            &task_id,
            "shot.png",
            "--out",
            out.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(std::fs::read(&out).unwrap(), png_bytes);

    // Text attachments print straight to stdout.
    d.cli()
        .args(["task", "attach", "add", &task_id, md.to_str().unwrap()])
        .assert()
        .success();
    d.cli()
        .args(["task", "attach", "get", &task_id, "notes.md"])
        .assert()
        .success()
        .stdout(predicates::str::contains("# findings"));

    // log --attach uploads and links in one step; task show mentions both.
    let log_file = src_dir.path().join("build.log");
    std::fs::write(&log_file, "it worked").unwrap();
    d.cli()
        .args([
            "task",
            "log",
            &task_id,
            "done, log attached",
            "--attach",
            log_file.to_str().unwrap(),
        ])
        .assert()
        .success();
    d.cli()
        .args(["task", "show", &task_id])
        .assert()
        .success()
        .stdout(predicates::str::contains("attachments:"))
        .stdout(predicates::str::contains("[file: build.log]"));

    // attach rm removes the file; the blob dir disappears with the task.
    d.cli()
        .args(["task", "attach", "rm", &task_id, "notes.md"])
        .assert()
        .success()
        .stdout(predicates::str::contains("removed notes.md"));
    let blob_dir = d.tmp.path().join("data").join("attachments").join(&task_id);
    assert!(
        blob_dir.exists(),
        "blob dir present while attachments remain"
    );
    d.cli().args(["task", "rm", &task_id]).assert().success();
    assert!(!blob_dir.exists(), "task delete cleans the blob dir");
}

/// A pid that is certainly not alive: a child we spawned and reaped.
fn reaped_pid() -> u32 {
    let mut child = Command::new("true").spawn().expect("spawn true");
    let pid = child.id();
    child.wait().unwrap();
    pid
}

/// A pid that is certainly alive for the rest of the test.
fn live_child() -> Child {
    Command::new("sleep")
        .arg("60")
        .spawn()
        .expect("spawn sleep")
}

/// Accept one connection within `timeout`.
fn accept_within(listener: &UnixListener, timeout: Duration) -> Option<UnixStream> {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + timeout;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                listener.set_nonblocking(false).unwrap();
                return Some(stream);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => return None,
        }
    }
}

/// Only an agent's own session knows its id, so a *second* process presenting
/// one **and nothing else** while that session is provably live (pid alive *and*
/// its socket answering) inherited it from somewhere — it is an impostor, not a
/// reconnect. Refuse the registration outright: retaining the route is not
/// enough, because the caller would still get the record, go Online under it,
/// then drain that agent's mailbox and nudge its card (t-4593a4d222d6).
///
/// A register carrying a `name` keeps today's behaviour either way — with or
/// without the id beside it — because a session that has its own registration
/// name is not claiming someone else's identity.
#[test]
fn an_id_only_register_against_a_live_session_is_refused() {
    let d = Daemon::start();
    let live_socket = d.tmp.path().join("live-run.sock");
    let live_listener = UnixListener::bind(&live_socket).unwrap();
    let live_pid = std::process::id(); // this test process: genuinely alive
    let first = d.rpc(
        "agent.register",
        json!({"name": "dev", "workspace": "ws1", "harness": "claude",
               "cwd": "/home/live", "run_pid": live_pid, "run_socket": live_socket}),
    );
    assert_eq!(first["route_retained"], false);
    let agent_id = first["agent"]["id"].as_str().unwrap().to_string();

    // The stray: another pid, its own tempdir socket, registering by id.
    let stray_dir = tempfile::TempDir::new().unwrap();
    let stray_socket = stray_dir.path().join("stray.sock");
    let _stray_listener = UnixListener::bind(&stray_socket).unwrap();
    let stray = d.rpc_raw(
        "agent.register",
        json!({"id": agent_id, "harness": "codex", "cwd": stray_dir.path(),
               "run_pid": reaped_pid(), "run_socket": stray_socket}),
    );
    assert!(
        stray["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("already has a live session"),
        "an id-based register was not refused: {stray}"
    );
    assert!(stray["result"].is_null(), "{stray}");
    // The record is untouched: still the incumbent's session facts.
    let rec = d.rpc("agent.get", json!({"id": agent_id}))["agent"].clone();
    assert_eq!(rec["run_pid"], live_pid);
    assert_eq!(rec["run_socket"], live_socket.to_str().unwrap());
    assert_eq!(rec["cwd"], "/home/live");
    assert_eq!(rec["harness"], "claude");

    // By *name* the same collision still succeeds with the route retained: the
    // bridge legitimately respawns a definition's instance by name while a
    // wedged predecessor is still alive, and a name is public anyway.
    let named = d.rpc(
        "agent.register",
        json!({"name": "dev", "workspace": "ws1", "harness": "codex",
               "cwd": stray_dir.path(), "run_pid": reaped_pid(),
               "run_socket": stray_socket}),
    );
    assert_eq!(named["route_retained"], true, "{named}");
    assert_eq!(named["agent"]["id"], agent_id.as_str());
    assert_eq!(named["agent"]["status"], "online");
    let rec = d.rpc("agent.get", json!({"id": agent_id}))["agent"].clone();
    assert_eq!(
        rec["run_pid"], live_pid,
        "a name-based register moved a live route"
    );
    assert_eq!(rec["run_socket"], live_socket.to_str().unwrap());
    assert_eq!(rec["cwd"], "/home/live");
    assert_eq!(rec["harness"], "claude");

    // And by name *with* the learned id beside it — the shape every session
    // sends once it has registered a first time, so a rename cannot fork a
    // duplicate record. Refusing this would strand a session that took over
    // from a wedged predecessor the moment it reconnected.
    let reconnect = d.rpc(
        "agent.register",
        json!({"id": agent_id, "name": "dev", "workspace": "ws1",
               "harness": "codex", "cwd": stray_dir.path(),
               "run_pid": reaped_pid(), "run_socket": stray_socket}),
    );
    assert_eq!(reconnect["route_retained"], true, "{reconnect}");
    assert_eq!(reconnect["agent"]["id"], agent_id.as_str());
    assert_eq!(reconnect["agent"]["status"], "online");
    let rec = d.rpc("agent.get", json!({"id": agent_id}))["agent"].clone();
    assert_eq!(
        rec["run_pid"], live_pid,
        "a named reconnect moved a live route"
    );
    drop(live_listener);
}

/// The liveness probe is the discriminator, not a refusal: once the recorded
/// session is really gone, a reconnect takes the route on the first try —
/// including the exact shape a crashed session leaves behind (a pid that has
/// exited and a socket path in a deleted tempdir).
#[test]
fn a_dead_route_is_taken_over_on_the_first_register() {
    let d = Daemon::start();
    let gone_dir = tempfile::TempDir::new().unwrap();
    let gone_socket = gone_dir.path().join("gone.sock");
    let first = d.rpc(
        "agent.register",
        json!({"name": "dev", "workspace": "ws1", "harness": "claude",
               "cwd": "/home/crashed", "run_pid": reaped_pid(),
               "run_socket": gone_socket}),
    );
    let agent_id = first["agent"]["id"].as_str().unwrap().to_string();
    drop(gone_dir);

    let next_socket = d.tmp.path().join("next-run.sock");
    let next_listener = UnixListener::bind(&next_socket).unwrap();
    let reconnect = d.rpc(
        "agent.register",
        json!({"id": agent_id, "harness": "claude", "cwd": "/home/next",
               "run_pid": std::process::id(), "run_socket": next_socket}),
    );
    assert_eq!(reconnect["route_retained"], false, "{reconnect}");
    let rec = d.rpc("agent.get", json!({"id": agent_id}))["agent"].clone();
    assert_eq!(rec["run_pid"], std::process::id());
    assert_eq!(rec["run_socket"], next_socket.to_str().unwrap());
    assert_eq!(rec["cwd"], "/home/next");

    // A half-live route is still not live: the pid is alive (it is this test)
    // but nothing answers on the recorded socket, so pid reuse can never pin
    // a stale record.
    std::fs::remove_file(&next_socket).unwrap();
    drop(next_listener);
    let third_socket = d.tmp.path().join("third-run.sock");
    let _third = UnixListener::bind(&third_socket).unwrap();
    let third = d.rpc(
        "agent.register",
        json!({"id": agent_id, "run_pid": reaped_pid(), "run_socket": third_socket}),
    );
    assert_eq!(third["route_retained"], false, "{third}");
    assert_eq!(
        d.rpc("agent.get", json!({"id": agent_id}))["agent"]["run_socket"],
        third_socket.to_str().unwrap()
    );
}

/// The bridge's own reconnect handshake re-registers from the same pid on
/// every daemon reconnect — that always applies, live socket or not.
#[test]
fn the_same_session_re_registering_always_applies() {
    let d = Daemon::start();
    let first_socket = d.tmp.path().join("run-1.sock");
    let first_listener = UnixListener::bind(&first_socket).unwrap();
    let pid = std::process::id();
    let agent_id = d.rpc(
        "agent.register",
        json!({"name": "dev", "workspace": "ws1", "harness": "claude",
               "cwd": "/home/live", "run_pid": pid, "run_socket": first_socket}),
    )["agent"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let second_socket = d.tmp.path().join("run-2.sock");
    let _second_listener = UnixListener::bind(&second_socket).unwrap();
    let again = d.rpc(
        "agent.register",
        json!({"id": agent_id, "harness": "claude", "cwd": "/home/moved",
               "run_pid": pid, "run_socket": second_socket}),
    );
    assert_eq!(again["route_retained"], false, "{again}");
    let rec = d.rpc("agent.get", json!({"id": agent_id}))["agent"].clone();
    assert_eq!(rec["run_socket"], second_socket.to_str().unwrap());
    assert_eq!(rec["cwd"], "/home/moved");
    drop(first_listener);
}

/// Every chat log has its own id, so the store's dedupe can't tell a stray
/// apart, and a stray inherits the task *and* agent env, so no identity check
/// on the record can either. The caller's pid is the discriminator.
#[test]
fn attach_chat_only_lands_from_the_agents_own_session() {
    let d = Daemon::start();
    d.rpc("board.get", json!({"board": "ws1"}));
    let task_id = d.rpc("task.create", json!({"board": "ws1", "title": "demo"}))["task"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let live_socket = d.tmp.path().join("live-run.sock");
    let _live_listener = UnixListener::bind(&live_socket).unwrap();
    let agent_id = d.rpc(
        "agent.register",
        json!({"name": "dev", "workspace": "ws1", "run_pid": std::process::id(),
               "run_socket": live_socket}),
    )["agent"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let attach = |log_id: &str, pid: Option<u32>| {
        let mut params = json!({"id": task_id, "author": "system",
                                "text": "Agent chat session", "log_id": log_id});
        if let Some(pid) = pid {
            params["agent"] = json!(agent_id);
            params["run_pid"] = json!(pid);
        }
        d.rpc("task.worklog.attach_chat", params);
        d.rpc("task.get", json!({"id": task_id}))["task"]["worklog"]
            .as_array()
            .map(Vec::len)
            .unwrap_or_default()
    };
    // A caller that is not the agent's session is ignored…
    assert_eq!(attach("chatlog-stray", Some(reaped_pid())), 0);
    // …the session on the record lands…
    assert_eq!(attach("chatlog-live", Some(std::process::id())), 1);
    // …and a caller that carries no identity still lands (compat).
    assert_eq!(attach("chatlog-anonymous", None), 2);
}

/// One monitor per agent, so a register that legitimately lands a new route
/// while the old monitor is still in its reconnect backoff spawns none. The
/// old monitor must therefore follow the new route rather than flip a live
/// agent Offline on its way out.
#[test]
fn a_re_pointed_agent_is_followed_not_offlined() {
    let d = Daemon::start();
    let first_socket = d.tmp.path().join("run-1.sock");
    let first_listener = UnixListener::bind(&first_socket).unwrap();
    let mut live = live_child();
    let agent_id = d.rpc(
        "agent.register",
        json!({"name": "dev", "workspace": "ws1", "harness": "claude",
               "run_pid": live.id(), "run_socket": first_socket}),
    )["agent"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    // The monitor follows the socket it was handed…
    let followed = accept_within(&first_listener, Duration::from_secs(10));
    assert!(
        followed.is_some(),
        "no monitor connected to the first socket"
    );

    // …then that session dies and a replacement registers a new route. The
    // recorded socket is gone, so the register applies (no retained route).
    drop(followed);
    drop(first_listener);
    std::fs::remove_file(&first_socket).unwrap();
    let second_socket = d.tmp.path().join("run-2.sock");
    let second_listener = UnixListener::bind(&second_socket).unwrap();
    let repointed = d.rpc(
        "agent.register",
        json!({"id": agent_id, "harness": "claude",
               "run_pid": live.id(), "run_socket": second_socket}),
    );
    assert_eq!(repointed["route_retained"], false, "{repointed}");

    // The monitor that was following the old socket picks up the new one
    // (its reconnect budget is 5s) instead of offlining the live agent.
    assert!(
        accept_within(&second_listener, Duration::from_secs(30)).is_some(),
        "the state monitor never followed the re-pointed route"
    );
    let rec = d.rpc("agent.get", json!({"id": agent_id}))["agent"].clone();
    assert_eq!(rec["status"], "online", "a re-pointed agent was offlined");
    assert_eq!(rec["run_socket"], second_socket.to_str().unwrap());
    let _ = live.kill();
    let _ = live.wait();
}

#[test]
fn cli_fails_fast_without_daemon() {
    let tmp = tempfile::TempDir::new().unwrap();
    let mut cmd = assert_cmd::Command::cargo_bin("aciddog-task").unwrap();
    cmd.env("ACIDDOG_TASK_SOCKET", tmp.path().join("nope.sock"))
        .arg("info")
        .assert()
        .failure()
        .stderr(predicates::str::contains("daemon not running"));
}

#[test]
fn second_daemon_is_refused() {
    let d = Daemon::start();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_aciddog-task"));
    let out = cmd
        .arg("daemon")
        .env("ACIDDOG_TASK_DATA_DIR", d.tmp.path().join("data"))
        .env("ACIDDOG_TASK_STATE_DIR", d.tmp.path().join("state"))
        .env("ACIDDOG_TASK_RUNTIME_DIR", d.tmp.path().join("run"))
        .env("ACIDDOG_TASK_CONFIG_DIR", d.tmp.path().join("config"))
        .env("ACIDDOG_TASK_SOCKET", d.tmp.path().join("other.sock"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("already running"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// The whole archive round trip against the real daemon: the Done column is
/// filed away, the cards leave the board snapshot but stay listable and
/// readable, the state survives a daemon restart, and unarchiving puts the
/// card back where it was.
#[test]
fn archive_and_unarchive_survive_a_restart() {
    let d = Daemon::start();
    d.rpc("board.get", json!({"board": "ws1"}));
    let done = col_id(&d, "ws1", "Done");

    let filed = d.rpc(
        "task.create",
        json!({"board": "ws1", "title": "finished work", "column": "Done"}),
    )["task"]
        .clone();
    let filed_id = filed["id"].as_str().unwrap().to_string();
    d.rpc(
        "task.worklog.append",
        json!({"id": filed_id, "text": "shipped it"}),
    );
    // A card still in flight must be untouched by a Done archive.
    let live = d.rpc(
        "task.create",
        json!({"board": "ws1", "title": "still going", "column": "In Progress"}),
    )["task"]
        .clone();
    // …and a Done card with an assignee stays put and is reported.
    d.rpc(
        "agent.register",
        json!({"name": "worker", "workspace": "ws1"}),
    );
    let busy = d.rpc(
        "task.create",
        json!({"board": "ws1", "title": "done but assigned", "column": "Done"}),
    )["task"]
        .clone();
    let busy_id = busy["id"].as_str().unwrap().to_string();
    d.rpc("task.assign", json!({"id": busy_id, "agent": "worker"}));

    // The default CLI listing shows all three, with no archive column.
    let listing = d
        .cli()
        .args(["task", "list", "--board", "ws1"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listing = String::from_utf8(listing).unwrap();
    assert!(
        listing.contains("ASSIGNEE") && !listing.contains("ARCHIVED"),
        "{listing}"
    );
    assert_eq!(listing.matches("t-").count(), 3, "{listing}");

    // Archive the column: one card files away, the assigned one is reported.
    d.cli()
        .args(["task", "archive-column", "Done", "--board", "ws1"])
        .assert()
        .success()
        .stdout(predicates::str::contains("archived 1 task(s), skipped 1"))
        .stdout(predicates::str::contains("assigned"));

    // Gone from the board snapshot (and therefore the column counts).
    let board = d.rpc("board.get", json!({"board": "ws1"}));
    let ids: Vec<&str> = board["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert!(!ids.contains(&filed_id.as_str()), "{ids:?}");
    assert!(ids.contains(&live["id"].as_str().unwrap()), "{ids:?}");
    assert!(ids.contains(&busy_id.as_str()), "{ids:?}");

    // Absent from the default listing, present with --archived.
    d.cli()
        .args(["task", "list", "--board", "ws1"])
        .assert()
        .success()
        .stdout(predicates::str::contains("finished work").not());
    d.cli()
        .args(["task", "list", "--board", "ws1", "--archived"])
        .assert()
        .success()
        .stdout(predicates::str::contains("ARCHIVED"))
        .stdout(predicates::str::contains("finished work"));
    // Still readable by id, worklog intact.
    d.cli()
        .args(["task", "show", &filed_id])
        .assert()
        .success()
        .stdout(predicates::str::contains("shipped it"));
    // Board-state changes are refused while archived.
    let review = col_id(&d, "ws1", "Review");
    let resp = d.rpc_raw("task.move", json!({"id": filed_id, "to": review}));
    assert_eq!(resp["error"]["code"], -32009, "{resp}");

    // Restart: archived is persisted state, not a runtime flag.
    let d = d.restart();
    let archived = d.rpc("task.list", json!({"board": "ws1", "archived": true}));
    assert_eq!(archived["tasks"].as_array().unwrap().len(), 1, "{archived}");
    assert_eq!(archived["tasks"][0]["id"], filed_id);
    assert!(archived["tasks"][0]["archived_at"].is_string());
    assert!(
        !d.rpc("board.get", json!({"board": "ws1"}))["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == filed_id.as_str())
    );

    // Unarchive puts it back in the column it was archived from.
    d.cli()
        .args(["task", "unarchive", &filed_id])
        .assert()
        .success()
        .stdout(predicates::str::contains("unarchived 1 task(s)"));
    let board = d.rpc("board.get", json!({"board": "ws1"}));
    let back = board["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["id"] == filed_id.as_str())
        .expect("back on the board");
    assert_eq!(back["column"], done);
    assert!(back.get("archived_at").is_none(), "{back}");
    assert!(
        d.rpc("task.list", json!({"board": "ws1", "archived": true}))["tasks"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}
