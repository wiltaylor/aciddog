//! End-to-end over the real control socket.
//!
//! The unit tests exercise the updater's decisions; this exercises the wire
//! contract the bridge actually depends on — that the daemon binds a socket
//! only its configured uid can use, mints an admin token, refuses an
//! unauthenticated caller, refuses a verb outside the five, and refuses a
//! repository outside the allowlist. Those refusals are the whole security
//! story of a component holding the host docker socket, so they are worth
//! proving against the built binary rather than against an in-process `impl`.
//!
//! No docker: every case here is rejected (or answered from the `.env`) before
//! the daemon would shell out.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

struct Daemon {
    child: Child,
    socket: PathBuf,
    token: String,
    _temp: tempfile::TempDir,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn start(env_body: &str) -> Daemon {
    // A short path on purpose: a unix socket path has to fit in `sun_path`
    // (108 bytes), and `tempdir` gives `/tmp/.tmpXXXXXX`.
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let deploy = root.join("d");
    std::fs::create_dir_all(&deploy).unwrap();
    std::fs::write(deploy.join(".env"), env_body).unwrap();

    let socket = root.join("u.sock");
    let token_file = root.join("t");
    let child = Command::new(env!("CARGO_BIN_EXE_aciddog-updater"))
        .arg("daemon")
        .args(["--deploy-dir".as_ref(), deploy.as_os_str()])
        .args(["--socket".as_ref(), socket.as_os_str()])
        .args(["--admin-token-file".as_ref(), token_file.as_os_str()])
        .args(["--state-dir".as_ref(), root.join("s").as_os_str()])
        .args(["--socket-uid", &unsafe { libc::getuid() }.to_string()])
        .args(["--socket-gid", &unsafe { libc::getgid() }.to_string()])
        .spawn()
        .expect("spawn the updater");

    wait_for(&socket);
    let token = std::fs::read_to_string(&token_file)
        .unwrap()
        .trim()
        .to_string();
    Daemon {
        child,
        socket,
        token,
        _temp: temp,
    }
}

fn wait_for(socket: &Path) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if socket.exists() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("the updater never bound {}", socket.display());
}

impl Daemon {
    fn send(&self, request: Value) -> Value {
        let stream = UnixStream::connect(&self.socket).expect("connect the control socket");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut write = stream.try_clone().unwrap();
        write
            .write_all(format!("{request}\n").as_bytes())
            .expect("write the request");
        let mut line = String::new();
        BufReader::new(stream)
            .read_line(&mut line)
            .expect("a reply");
        serde_json::from_str(&line).expect("a JSON-RPC reply")
    }

    fn call(&self, method: &str, params: Value) -> Value {
        self.send(json!({
            "jsonrpc": "2.0", "id": 1, "method": method,
            "params": params, "auth": self.token,
        }))
    }

    fn error(&self, method: &str, params: Value) -> String {
        let reply = self.call(method, params);
        reply["error"]["message"]
            .as_str()
            .unwrap_or_else(|| panic!("expected an error, got {reply}"))
            .to_string()
    }
}

const ENV: &str = "ACIDDOG_IMAGE=ghcr.io/wiltaylor/aciddog-web\n\
                   ACIDDOG_IMAGE_TAG=abc1234\n\
                   FORGE_JWT_SECRET=a-secret-that-must-not-move\n";

#[test]
fn status_answers_from_the_deploy_env() {
    let daemon = start(ENV);
    let result = &daemon.call("status", json!({}))["result"];
    assert_eq!(result["pin"], "abc1234");
    assert_eq!(result["repository"], "ghcr.io/wiltaylor/aciddog-web");
    assert_eq!(result["running"]["tag"], "abc1234");
    assert_eq!(result["service"], "aciddog-web");
    assert_eq!(result["pending"], Value::Null);
    assert_eq!(result["staged"], Value::Null);
    assert_eq!(result["allowlist"][0], "ghcr.io/wiltaylor/aciddog-web");
}

/// The admin token is the "who may ask" half of the boundary. A wrong token
/// must be refused without leaking anything about the real one.
#[test]
fn an_unauthenticated_caller_is_refused() {
    let daemon = start(ENV);
    for auth in [json!("wrong"), json!(""), Value::Null] {
        let reply = daemon.send(json!({
            "jsonrpc": "2.0", "id": 1, "method": "status", "params": {}, "auth": auth,
        }));
        assert_eq!(reply["error"]["message"], "unauthorized", "{reply}");
        assert!(reply["result"].is_null());
    }
    // The token file itself is readable only by the account that will use it.
    let mode = {
        use std::os::unix::fs::PermissionsExt;
        let dir = daemon.socket.parent().unwrap();
        std::fs::metadata(dir.join("t"))
            .unwrap()
            .permissions()
            .mode()
    };
    assert_eq!(mode & 0o777, 0o600);
}

/// The verb set is closed. Anything that would let a caller run its own
/// command on the host — the whole reason the socket is narrow — is not there.
#[test]
fn the_verb_set_is_closed_over_the_wire() {
    let daemon = start(ENV);
    for method in ["exec", "run", "shell", "compose", "down", "up", "pull", ""] {
        let message = daemon.error(method, json!({}));
        assert!(message.contains("unknown method"), "{method}: {message}");
    }
}

/// The allowlist is the "what may run" half, and it is refused *before* any
/// docker command is built — so this passes on a machine with no docker.
#[test]
fn staging_outside_the_allowlist_is_refused_before_any_docker_call() {
    let daemon = start(ENV);
    for reference in [
        "docker.io/evil/pwn:latest",
        "ghcr.io/wiltaylor/aciddog-web-evil:latest",
        "-v/:/host",
        "ghcr.io/wiltaylor/aciddog-web:latest --privileged",
    ] {
        let message = daemon.error("stage", json!({ "ref": reference }));
        assert!(
            message.contains("allowlist")
                || message.contains("must not")
                || message.contains("whitespace"),
            "{reference}: {message}"
        );
    }
    // …and nothing was staged as a side effect.
    assert_eq!(
        daemon.call("status", json!({}))["result"]["staged"],
        Value::Null
    );
}

#[test]
fn swapping_and_confirming_with_nothing_in_flight_are_refused() {
    let daemon = start(ENV);
    assert!(
        daemon
            .error("swap", json!({}))
            .contains("nothing is staged")
    );
    assert!(
        daemon
            .error("confirm", json!({}))
            .contains("no swap is awaiting confirmation")
    );
    assert!(
        daemon
            .error("rollback", json!({}))
            .contains("no previous image pin")
    );
    // The deploy .env is untouched by any of that — it holds every secret the
    // deploy has, and a refused call must not rewrite it.
    let env = std::fs::read_to_string(daemon.socket.parent().unwrap().join("d/.env")).unwrap();
    assert_eq!(env, ENV);
}

#[test]
fn a_malformed_request_gets_an_error_rather_than_a_dropped_connection() {
    let daemon = start(ENV);
    let stream = UnixStream::connect(&daemon.socket).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut write = stream.try_clone().unwrap();
    write.write_all(b"{not json\n").unwrap();
    let mut line = String::new();
    BufReader::new(stream).read_line(&mut line).unwrap();
    assert!(line.contains("bad request"), "{line}");
}
