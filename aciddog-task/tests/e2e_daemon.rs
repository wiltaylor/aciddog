//! End-to-end tests: spawn the real daemon binary against a temp tree, then
//! drive it over the raw socket, through the CLI, and via a stub `aciddog-run`
//! binary for the ephemeral agent lifecycle.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Daemon {
    tmp: tempfile::TempDir,
    child: Child,
    socket: PathBuf,
}

impl Daemon {
    fn start() -> Daemon {
        Self::start_with(|_| {})
    }

    fn start_with(f: impl FnOnce(&mut Command)) -> Daemon {
        let tmp = tempfile::TempDir::new().unwrap();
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
        f(&mut cmd);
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
        cmd
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn pid_alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

#[test]
fn board_crud_transitions_and_mail() {
    let d = Daemon::start();

    // Default board seeded.
    let board = d.rpc("board.get", json!({}));
    assert_eq!(board["columns"].as_array().unwrap().len(), 5);

    // Agent registration + task CRUD.
    let agent = d.rpc("agent.register", json!({"name": "dev"}))["agent"].clone();
    let task = d.rpc(
        "task.create",
        json!({"title": "build the thing", "description": "details"}),
    )["task"]
        .clone();
    let task_id = task["id"].as_str().unwrap();
    assert_eq!(task["column"], "c-backlog");

    // Transition rules: backlog → done is rejected with -32020.
    let resp = d.rpc_raw("task.move", json!({"id": task_id, "to": "c-done"}));
    assert_eq!(resp["error"]["code"], -32020, "{resp}");
    // Allowed move by column *name*.
    let moved = d.rpc("task.move", json!({"id": task_id, "to": "Ready"}));
    assert_eq!(moved["task"]["column"], "c-ready");

    // Assign / worklog / subtask.
    d.rpc("task.assign", json!({"id": task_id, "agent": "dev"}));
    d.rpc(
        "task.worklog.append",
        json!({"id": task_id, "text": "started", "author": agent["id"]}),
    );
    let sub = d.rpc(
        "task.create",
        json!({"title": "subtask", "parent": task_id}),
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

    // Deregister flips the persistent agent offline but keeps it.
    d.rpc("agent.deregister", json!({"id": "dev"}));
    let agents = d.rpc("agent.list", json!({}));
    assert_eq!(agents["agents"][0]["status"], "offline");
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

    // Mutate from another connection.
    let task = d.rpc("task.create", json!({"title": "evented"}))["task"].clone();

    line.clear();
    reader.read_line(&mut line).unwrap();
    let event: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(event["method"], "event");
    assert_eq!(event["params"]["kind"], "task.created");
    assert_eq!(event["params"]["payload"]["task"]["id"], task["id"]);
}

#[test]
fn state_survives_daemon_restart() {
    // Keep the tree alive across both daemon lifetimes.
    let root = tempfile::TempDir::new().unwrap();
    let socket = root.path().join("daemon.sock");
    let daemon_cmd = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aciddog-task"));
        cmd.arg("daemon")
            .env("ACIDDOG_TASK_DATA_DIR", root.path().join("data"))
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
    rpc("task.create", json!({"title": "persisted"}));
    let _ = first.kill();
    let _ = first.wait();

    let mut second = daemon_cmd().spawn().unwrap();
    wait_socket();
    let tasks = rpc("task.list", json!({}));
    assert_eq!(tasks["tasks"][0]["title"], "persisted");
    let _ = second.kill();
    let _ = second.wait();
}

#[test]
fn cli_end_to_end() {
    let d = Daemon::start();

    d.cli()
        .args(["task", "add", "from the cli", "--desc", "cli made this"])
        .assert()
        .success()
        .stdout(predicates::str::contains("created task t-"));
    d.cli()
        .arg("board")
        .assert()
        .success()
        .stdout(predicates::str::contains("from the cli"));
    // --json output is machine-parseable.
    let out = d
        .cli()
        .args(["--json", "task", "list"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let parsed: Value = serde_json::from_slice(&out).unwrap();
    let task_id = parsed["tasks"][0]["id"].as_str().unwrap().to_string();

    // Identity: with ACIDDOG_TASK_AGENT set, worklog author is the agent.
    let agent = d.rpc("agent.register", json!({"name": "worker"}))["agent"].clone();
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

    // task done resolves the terminal column (walk there legally first).
    for col in ["Ready", "In Progress", "Review"] {
        d.rpc("task.move", json!({"id": task_id, "to": col}));
    }
    d.cli()
        .args(["task", "done", &task_id])
        .assert()
        .success()
        .stdout(predicates::str::contains("completed"));
    let got = d.rpc("task.get", json!({"id": task_id}));
    assert_eq!(got["task"]["column"], "c-done");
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

// ----- ephemeral lifecycle ----------------------------------------------------

/// Write a stub `aciddog-run` that records its env/cwd and then sleeps.
fn write_stub(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("stub-run");
    std::fs::write(
        &path,
        "#!/bin/sh\n\
         echo \"$1 $2 agent=$ACIDDOG_TASK_AGENT task=$ACIDDOG_TASK_TASK cwd=$PWD sock=$ACIDDOG_TASK_SOCKET\" > \"$STUB_OUT\"\n\
         exec sleep 300\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

fn setup_ephemeral(d: &Daemon, restart_on_crash: bool) -> (String, PathBuf) {
    let workdir = d.tmp.path().join("workdir");
    std::fs::create_dir_all(&workdir).unwrap();
    let stub_out = d.tmp.path().join("stub-out.txt");
    d.rpc(
        "template.create",
        json!({
            "name": "worker-tpl",
            "harness": "claude",
            "cwd": workdir.to_str().unwrap(),
            "args": ["--extra"],
            "env": {"STUB_OUT": stub_out.to_str().unwrap()},
            "boot_message": "you are working on this task",
            "restart_on_crash": restart_on_crash,
        }),
    );
    let task = d.rpc("task.create", json!({"title": "ephemeral work"}))["task"].clone();
    let task_id = task["id"].as_str().unwrap().to_string();
    d.rpc(
        "task.assign",
        json!({"id": task_id, "template": "worker-tpl"}),
    );
    (task_id, stub_out)
}

fn spawned_pid(d: &Daemon) -> Option<u32> {
    d.rpc("agent.list", json!({}))["agents"]
        .as_array()?
        .iter()
        .find(|a| a["kind"] == "ephemeral")
        .and_then(|a| a["spawned_pid"].as_u64())
        .map(|p| p as u32)
}

#[test]
fn ephemeral_spawn_and_teardown_on_unassign() {
    let stub_dir = tempfile::TempDir::new().unwrap();
    let stub = write_stub(stub_dir.path());
    let d = Daemon::start_with(|cmd| {
        cmd.env("ACIDDOG_TASK_RUN_BIN", &stub);
    });
    let (task_id, stub_out) = setup_ephemeral(&d, false);

    // The stub runs with the right argv/env/cwd.
    d.wait_for(|| stub_out.exists(), "stub to start");
    std::thread::sleep(Duration::from_millis(100)); // let the write land
    let recorded = std::fs::read_to_string(&stub_out).unwrap();
    assert!(recorded.starts_with("run claude"), "{recorded}");
    assert!(recorded.contains("agent=a-"), "{recorded}");
    assert!(recorded.contains(&format!("task={task_id}")), "{recorded}");
    assert!(recorded.contains("cwd="), "{recorded}");

    // Agent record: ephemeral, assigned, spawned pid recorded; boot message queued.
    d.wait_for(|| spawned_pid(&d).is_some(), "spawned pid recorded");
    let pid = spawned_pid(&d).unwrap();
    assert!(pid_alive(pid));
    let agents = d.rpc("agent.list", json!({}));
    let agent_id = agents["agents"][0]["id"].as_str().unwrap().to_string();
    let boot = d.rpc(
        "mail.list",
        json!({"mailbox": agent_id, "unread_only": true}),
    );
    assert_eq!(boot["messages"][0]["body"], "you are working on this task");

    // Unassign destroys the agent and kills the process.
    d.rpc("task.unassign", json!({"id": task_id}));
    d.wait_for(
        || {
            d.rpc("agent.list", json!({}))["agents"]
                .as_array()
                .unwrap()
                .is_empty()
        },
        "agent removed",
    );
    d.wait_for(|| !pid_alive(pid), "stub process killed");
    // Teardown is worklogged (lands after the graceful kill completes).
    d.wait_for(
        || {
            d.rpc("task.get", json!({"id": task_id}))["task"]["worklog"]
                .as_array()
                .unwrap()
                .iter()
                .any(|e| e["text"].as_str().unwrap_or("").contains("destroyed"))
        },
        "teardown worklog entry",
    );
}

#[test]
fn ephemeral_crash_unassigns_and_mails_user() {
    let stub_dir = tempfile::TempDir::new().unwrap();
    let stub = write_stub(stub_dir.path());
    let d = Daemon::start_with(|cmd| {
        cmd.env("ACIDDOG_TASK_RUN_BIN", &stub);
    });
    let (task_id, _stub_out) = setup_ephemeral(&d, false);

    d.wait_for(|| spawned_pid(&d).is_some(), "spawned pid recorded");
    let pid = spawned_pid(&d).unwrap();
    unsafe { libc::kill(pid as i32, libc::SIGKILL) };

    // Crash path: task unassigned, agent removed, user mailed.
    d.wait_for(
        || d.rpc("task.get", json!({"id": task_id}))["task"]["assignee"].is_null(),
        "task unassigned after crash",
    );
    let user_mail = d.rpc("mail.list", json!({"mailbox": "user", "unread_only": true}));
    let bodies: Vec<String> = user_mail["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["body"].as_str().unwrap_or("").to_string())
        .collect();
    assert!(bodies.iter().any(|b| b.contains("died")), "{bodies:?}");
}

#[test]
fn ephemeral_crash_respawns_once_when_configured() {
    let stub_dir = tempfile::TempDir::new().unwrap();
    let stub = write_stub(stub_dir.path());
    let d = Daemon::start_with(|cmd| {
        cmd.env("ACIDDOG_TASK_RUN_BIN", &stub);
    });
    let (task_id, _stub_out) = setup_ephemeral(&d, true);

    d.wait_for(|| spawned_pid(&d).is_some(), "first spawn");
    let first_pid = spawned_pid(&d).unwrap();
    unsafe { libc::kill(first_pid as i32, libc::SIGKILL) };

    // Respawned once: still assigned, new pid.
    d.wait_for(
        || spawned_pid(&d).is_some_and(|p| p != first_pid),
        "respawn with a new pid",
    );
    let got = d.rpc("task.get", json!({"id": task_id}));
    assert!(!got["task"]["assignee"].is_null());

    // A second crash gives up.
    let second_pid = spawned_pid(&d).unwrap();
    unsafe { libc::kill(second_pid as i32, libc::SIGKILL) };
    d.wait_for(
        || d.rpc("task.get", json!({"id": task_id}))["task"]["assignee"].is_null(),
        "unassigned after second crash",
    );
}
