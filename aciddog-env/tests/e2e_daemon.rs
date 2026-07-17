//! End-to-end tests: spawn the real env daemon against a temp tree with a
//! fake `docker` on PATH and a stub remote-control server, then drive
//! create → ready → destroy through the socket.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Records every admin call the daemon makes to remote-control.
#[derive(Default)]
struct RcLog {
    calls: Vec<(String, Value)>,
}

struct StubRc {
    socket: PathBuf,
    log: Arc<Mutex<RcLog>>,
}

impl StubRc {
    fn start(dir: &Path) -> StubRc {
        let socket = dir.join("rc.sock");
        let log = Arc::new(Mutex::new(RcLog::default()));
        let listener = UnixListener::bind(&socket).unwrap();
        let log2 = log.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let log = log2.clone();
                std::thread::spawn(move || handle_rc(stream, log));
            }
        });
        StubRc { socket, log }
    }

    fn calls(&self) -> Vec<(String, Value)> {
        self.log.lock().unwrap().calls.clone()
    }
}

fn handle_rc(stream: UnixStream, log: Arc<Mutex<RcLog>>) {
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        let req: Value = serde_json::from_str(&line).unwrap();
        let method = req["method"].as_str().unwrap_or("").to_string();
        let params = req["params"].clone();
        log.lock()
            .unwrap()
            .calls
            .push((method.clone(), params.clone()));
        let result = match method.as_str() {
            "machine.add_command" => json!({"name": params["name"]}),
            "session.grant" => json!({"granted": 1}),
            "machine.delete" => json!({"deleted": true}),
            _ => json!({}),
        };
        writeln!(writer, "{}", json!({"id": req["id"], "result": result})).unwrap();
        line.clear();
    }
}

struct Daemon {
    tmp: tempfile::TempDir,
    child: Child,
    socket: PathBuf,
    admin_token: String,
    _rc: StubRc,
    fake_docker_log: PathBuf,
    docker_state: PathBuf,
}

impl Daemon {
    fn start() -> Daemon {
        let tmp = tempfile::TempDir::new().unwrap();
        let rc = StubRc::start(tmp.path());
        let socket = tmp.path().join("daemon.sock");
        let admin_path = tmp.path().join(".config/aciddog-env/admin.token");
        let config_file = tmp.path().join("config.wcl");
        let fake_docker = env!("CARGO_BIN_EXE_aciddog-env-fake-docker");
        let fake_docker_log = tmp.path().join("docker.log");
        let docker_state = tmp.path().join("docker.state");

        std::fs::write(
            &config_file,
            format!(
                r#"env {{
  docker_bin = {fake_docker:?}
  max_environments = 4
  default_ttl_minutes = 60
  template "dev" {{
    backend = "docker"  image = "fedora:41"  shell = "/bin/bash"
    env = ["FOO=bar"]  ttl_minutes = 60
  }}
}}
"#
            ),
        )
        .unwrap();

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aciddog-env"));
        cmd.arg("daemon")
            .env("ACIDDOG_ENV_HOME_OVERRIDE", tmp.path())
            .env("ACIDDOG_ENV_RUNTIME_DIR", tmp.path().join("run"))
            .env("ACIDDOG_ENV_SOCKET", &socket)
            .env("ACIDDOG_ENV_CONFIG_FILE", &config_file)
            .env("ACIDDOG_ENV_RC_SOCKET", &rc.socket)
            .env(
                "ACIDDOG_ENV_RC_ADMIN_TOKEN_FILE",
                tmp.path().join("rc-admin.token"),
            )
            .env("FAKE_DOCKER_LOG", &fake_docker_log)
            .env("FAKE_DOCKER_STATE", &docker_state)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_STATE_HOME")
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        std::fs::write(tmp.path().join("rc-admin.token"), "stub-admin\n").unwrap();

        let child = cmd.spawn().expect("daemon spawns");
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if UnixStream::connect(&socket).is_ok() && admin_path.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let admin_token = std::fs::read_to_string(&admin_path)
            .expect("admin token")
            .trim()
            .to_string();
        Daemon {
            tmp,
            child,
            socket,
            admin_token,
            _rc: rc,
            fake_docker_log,
            docker_state,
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

    fn issue(&self, grant: Value) -> String {
        self.admin(
            "session.issue",
            json!({"workspace": "ws", "agent": "coder", "instance": "pid-1", "grant": grant}),
        )["token"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn wait_status(&self, token: &str, id: &str, want: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let v = self.agent(token, "env.status", json!({"env": id}));
            let status = v["environment"]["status"].as_str().unwrap_or("");
            if status == want {
                return v;
            }
            assert_ne!(
                status, "error",
                "environment errored: {}",
                v["environment"]["error"]
            );
            assert!(Instant::now() < deadline, "timed out waiting for {want}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn docker_environment_create_register_destroy() {
    let d = Daemon::start();
    let token = d.issue(json!({"templates": ["dev"], "max_environments": 2}));

    // Templates are filtered to the grant.
    let templates = d.agent(&token, "env.templates", json!({}))["templates"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(templates.len(), 1);
    assert_eq!(templates[0]["name"], "dev");

    let created = d.agent(&token, "env.create", json!({"template": "dev"}));
    let id = created["environment"]["id"].as_str().unwrap().to_string();
    let machine = created["environment"]["name"].as_str().unwrap().to_string();
    let ready = d.wait_status(&token, &id, "ready");
    assert_eq!(ready["environment"]["machine"], machine);

    // The daemon ran `docker run` for the right image and registered +
    // granted the machine in remote-control.
    let docker_log = std::fs::read_to_string(&d.fake_docker_log).unwrap();
    assert!(
        docker_log.contains("run -d --name aciddog-env-"),
        "{docker_log}"
    );
    assert!(docker_log.contains("fedora:41"), "{docker_log}");
    let calls = d._rc.calls();
    let add = calls
        .iter()
        .find(|(m, p)| m == "machine.add_command" && p["name"] == machine.as_str())
        .expect("expected machine.add_command");
    // The connect argv is `docker exec -it <ctr> /bin/bash`.
    assert_eq!(add.1["command"]["argv"][1], "exec");
    assert!(
        calls
            .iter()
            .any(|(m, p)| m == "session.grant" && p["grant"]["machine"] == machine.as_str()),
        "expected session.grant"
    );

    // A different agent cannot see this environment.
    let other = d.admin(
        "session.issue",
        json!({"workspace": "ws", "agent": "other", "grant": {"templates": ["dev"]}}),
    )["token"]
        .as_str()
        .unwrap()
        .to_string();
    let other_list = d.agent(&other, "env.list", json!({}))["environments"]
        .as_array()
        .unwrap()
        .clone();
    assert!(other_list.is_empty(), "ownership leak: {other_list:?}");

    // Destroy: the container is removed and the machine deleted.
    d.agent(&token, "env.destroy", json!({"env": id}));
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let live = d.admin("env.list", json!({}))["environments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["id"] == id.as_str() && e["status"] != "destroyed");
        if !live {
            break;
        }
        assert!(Instant::now() < deadline, "environment never destroyed");
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(
        d._rc.calls().iter().any(|(m, _)| m == "machine.delete"),
        "expected machine.delete"
    );
    // The container is gone from the fake docker's state.
    let state = std::fs::read_to_string(&d.docker_state).unwrap_or_default();
    assert!(
        !state.contains(&format!("aciddog-env-{id}")),
        "container not removed: {state}"
    );
}

#[test]
fn grants_bound_concurrency_and_arbitrary_specs() {
    let d = Daemon::start();
    // max 1 environment, no arbitrary specs.
    let token = d.issue(json!({"templates": ["dev"], "max_environments": 1}));
    let first = d.agent(&token, "env.create", json!({"template": "dev"}));
    let id = first["environment"]["id"].as_str().unwrap().to_string();
    d.wait_status(&token, &id, "ready");

    // Second create exceeds the per-grant cap.
    let denied = d.rpc_raw(&token, "env.create", json!({"template": "dev"}));
    assert!(
        denied["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("limit"),
        "expected limit error: {denied}"
    );

    // Ungranted template is refused.
    let ungranted = d.rpc_raw(&token, "env.create", json!({"template": "nope"}));
    assert!(ungranted.get("error").is_some());

    // Arbitrary spec is refused without the grant flag.
    let arb = d.rpc_raw(
        &token,
        "env.create",
        json!({"spec": {"backend": "docker", "host": "local", "image": "x"}}),
    );
    assert!(
        arb["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("arbitrary"),
        "expected arbitrary error: {arb}"
    );
    let _ = d.tmp.path();
}
