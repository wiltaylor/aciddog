//! End-to-end tests: spawn the real daemon binary against a temp tree, then
//! drive it over the raw socket and through the CLI.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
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
