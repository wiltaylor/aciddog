//! End-to-end tests: spawn the real model daemon against a temp tree with a
//! fake `docker` and a minimal in-process OCI registry (including the 401 →
//! Bearer-token dance), then drive probe → deploy (auto-pull) → logs →
//! destroy through the socket.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

fn sha256_hex(data: &[u8]) -> String {
    use sha2::digest::Digest;
    let out = sha2::Sha256::digest(data);
    out.iter().map(|b| format!("{b:02x}")).collect()
}

const WEIGHTS: &[u8] = b"GGUF-fake-weights-payload-0123456789";
const PARAMS: &[u8] = b"{\"context\": 4096}\n";

/// A single-reference OCI registry over plain HTTP. Unauthenticated requests
/// get a 401 + WWW-Authenticate challenge; the token endpoint hands out a
/// fixed Bearer token.
struct StubRegistry {
    port: u16,
}

impl StubRegistry {
    fn start() -> StubRegistry {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = std::thread::spawn(move || handle_registry(stream, port));
            }
        });
        StubRegistry { port }
    }

    fn reference(&self) -> String {
        format!("127.0.0.1:{}/weights:q4", self.port)
    }
}

fn manifest_body() -> Vec<u8> {
    json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.oci.empty.v1+json",
            "digest": "sha256:44136fa355b3678a1146ad16f7e8649e94fb4fc21fe77e8310c060f61caaff8a",
            "size": 2
        },
        "layers": [
            {
                "mediaType": "application/octet-stream",
                "digest": format!("sha256:{}", sha256_hex(WEIGHTS)),
                "size": WEIGHTS.len(),
                "annotations": {"org.opencontainers.image.title": "model.gguf"}
            },
            {
                "mediaType": "application/octet-stream",
                "digest": format!("sha256:{}", sha256_hex(PARAMS)),
                "size": PARAMS.len(),
                "annotations": {"org.opencontainers.image.title": "params.json"}
            }
        ]
    })
    .to_string()
    .into_bytes()
}

fn handle_registry(mut stream: TcpStream, port: u16) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_string();
    let mut authorized = false;
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            break;
        }
        let lower = line.to_lowercase();
        if lower.starts_with("authorization:") && lower.contains("bearer sesame") {
            authorized = true;
        }
    }
    let respond = |stream: &mut TcpStream, status: &str, headers: &[String], body: &[u8]| {
        let mut response = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
        for header in headers {
            response.push_str(header);
            response.push_str("\r\n");
        }
        response.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        let _ = stream.write_all(response.as_bytes());
        let _ = stream.write_all(body);
    };
    if path.starts_with("/token") {
        respond(
            &mut stream,
            "200 OK",
            &["Content-Type: application/json".into()],
            b"{\"token\": \"sesame\"}",
        );
        return;
    }
    if !authorized {
        respond(
            &mut stream,
            "401 Unauthorized",
            &[format!(
                "WWW-Authenticate: Bearer realm=\"http://127.0.0.1:{port}/token\",service=\"stub\""
            )],
            b"{}",
        );
        return;
    }
    let manifest = manifest_body();
    if path == "/v2/weights/manifests/q4" {
        respond(
            &mut stream,
            "200 OK",
            &[
                "Content-Type: application/vnd.oci.image.manifest.v1+json".into(),
                format!("Docker-Content-Digest: sha256:{}", sha256_hex(&manifest)),
            ],
            &manifest,
        );
        return;
    }
    for payload in [WEIGHTS, PARAMS] {
        if path == format!("/v2/weights/blobs/sha256:{}", sha256_hex(payload)) {
            respond(
                &mut stream,
                "200 OK",
                &["Content-Type: application/octet-stream".into()],
                payload,
            );
            return;
        }
    }
    respond(&mut stream, "404 Not Found", &[], b"not found");
}

struct Daemon {
    tmp: tempfile::TempDir,
    child: Child,
    socket: PathBuf,
    admin_token: String,
    fake_docker_log: PathBuf,
    docker_state: PathBuf,
    model_dir: PathBuf,
    deploy_dir: PathBuf,
}

impl Daemon {
    fn start(registry_reference: &str) -> Daemon {
        let tmp = tempfile::TempDir::new().unwrap();
        let socket = tmp.path().join("daemon.sock");
        let admin_path = tmp.path().join(".config/aciddog-model/admin.token");
        let config_file = tmp.path().join("config.wcl");
        let fake_docker = env!("CARGO_BIN_EXE_aciddog-model-fake-docker");
        let fake_docker_log = tmp.path().join("docker.log");
        let docker_state = tmp.path().join("docker.state");
        let model_dir = tmp.path().join("models");
        let deploy_dir = tmp.path().join("deploys");
        std::fs::write(&docker_state, "").unwrap();

        std::fs::write(
            &config_file,
            format!(
                r#"models {{
  docker_bin = {fake_docker:?}
  compose_timeout_secs = 60
  health_interval_secs = 3600
  target "localbox" {{
    machine = "local"
    model_dir = {model_dir:?}
    deploy_dir = {deploy_dir:?}
  }}
  runner "llama" {{
    image = "ghcr.io/test/llama:latest"
    port = 8080
    args = ["--port", "{{port}}", "-m", "{{model_path}}/{{model_file}}"]
    gpus = false
    option "ctx" {{ flag = "--ctx-size" default = "8192" }}
  }}
  model "tiny" {{
    reference = {registry_reference:?}
    file = "model.gguf"
    context = 4096
    quant = "Q4_K_M"
  }}
}}
"#,
                model_dir = model_dir.display().to_string(),
                deploy_dir = deploy_dir.display().to_string(),
            ),
        )
        .unwrap();

        let mut cmd = Command::new(env!("CARGO_BIN_EXE_aciddog-model"));
        cmd.arg("daemon")
            .env("ACIDDOG_MODEL_HOME_OVERRIDE", tmp.path())
            .env("ACIDDOG_MODEL_RUNTIME_DIR", tmp.path().join("run"))
            .env("ACIDDOG_MODEL_SOCKET", &socket)
            .env("ACIDDOG_MODEL_CONFIG_FILE", &config_file)
            .env("FAKE_DOCKER_LOG", &fake_docker_log)
            .env("FAKE_DOCKER_STATE", &docker_state)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("XDG_DATA_HOME")
            .env_remove("XDG_STATE_HOME")
            .env_remove("XDG_RUNTIME_DIR")
            .stdout(Stdio::null())
            .stderr(Stdio::null());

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
            fake_docker_log,
            docker_state,
            model_dir,
            deploy_dir,
        }
    }

    fn rpc_raw(&self, method: &str, params: Value) -> Value {
        let stream = UnixStream::connect(&self.socket).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(30)))
            .unwrap();
        let mut writer = stream.try_clone().unwrap();
        let mut reader = BufReader::new(stream);
        writeln!(
            writer,
            "{}",
            json!({"id": 1, "method": method, "params": params, "auth": self.admin_token})
        )
        .unwrap();
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn admin(&self, method: &str, params: Value) -> Value {
        let resp = self.rpc_raw(method, params);
        assert!(
            resp.get("error").is_none_or(Value::is_null),
            "admin {method} failed: {resp}"
        );
        resp["result"].clone()
    }

    /// Call expecting an error; returns its message.
    fn admin_err(&self, method: &str, params: Value) -> String {
        let resp = self.rpc_raw(method, params);
        resp["error"]["message"]
            .as_str()
            .unwrap_or_else(|| panic!("admin {method} unexpectedly succeeded: {resp}"))
            .to_string()
    }

    fn wait_deploy(&self, key: &str, want: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let v = self.admin("deploy.status", json!({"deploy": key}));
            let status = v["deployment"]["status"].as_str().unwrap_or("");
            if status == want {
                return v;
            }
            assert_ne!(
                status, "error",
                "deployment errored: {}",
                v["deployment"]["error"]
            );
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {want}, at {status}"
            );
            std::thread::sleep(Duration::from_millis(100));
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
fn probe_deploy_pull_logs_destroy_lifecycle() {
    let registry = StubRegistry::start();
    let d = Daemon::start(&registry.reference());

    // --- probe the local target -------------------------------------------
    d.admin("target.probe", json!({"target": "localbox"}));
    let deadline = Instant::now() + Duration::from_secs(30);
    let hardware = loop {
        let targets = d.admin("target.list", json!({}))["targets"].clone();
        let target = &targets.as_array().unwrap()[0];
        assert!(
            target["probe_error"].is_null(),
            "probe failed: {}",
            target["probe_error"]
        );
        if !target["probing"].as_bool().unwrap_or(false) && !target["hardware"].is_null() {
            break target["hardware"].clone();
        }
        assert!(Instant::now() < deadline, "probe never finished");
        std::thread::sleep(Duration::from_millis(100));
    };
    let arch = hardware["arch"].as_str().unwrap();
    assert!(arch == "x86_64" || arch == "aarch64", "arch={arch}");
    assert!(hardware["ram_mb"].as_u64().unwrap() > 0);
    assert!(hardware["cpus"].as_u64().unwrap() > 0);

    // --- API-managed targets: save, merged listing, guarded delete ----------
    let saved = d.admin(
        "target.save",
        json!({"name": "spark", "machine": "dgx", "model_dir": "/models", "deploy_dir": "/deploys", "unified_memory": true}),
    );
    assert_eq!(saved["target"]["source"], "api");
    let targets = d.admin("target.list", json!({}))["targets"].clone();
    let names: Vec<&str> = targets
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["localbox", "spark"]);
    let spark = &targets.as_array().unwrap()[1];
    assert_eq!(spark["source"], "api");
    let localbox = &targets.as_array().unwrap()[0];
    assert_eq!(localbox["source"], "config");
    // Config-defined targets cannot be deleted or shadowed through the API.
    let err = d.admin_err("target.delete", json!({"name": "localbox"}));
    assert!(err.contains("defined in the daemon config"), "{err}");
    let err = d.admin_err(
        "target.save",
        json!({"name": "localbox", "machine": "x", "model_dir": "/a", "deploy_dir": "/b"}),
    );
    assert!(err.contains("defined in the daemon config"), "{err}");
    d.admin("target.delete", json!({"name": "spark"}));
    assert_eq!(
        d.admin("target.list", json!({}))["targets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // --- presets are listed --------------------------------------------------
    let runners = d.admin("runner.list", json!({}))["runners"].clone();
    assert_eq!(runners[0]["name"], "llama");
    assert_eq!(runners[0]["options"][0]["name"], "ctx");
    let models = d.admin("model.list", json!({}))["models"].clone();
    assert_eq!(models[0]["name"], "tiny");
    assert_eq!(models[0]["quant"], "Q4_K_M");

    // --- deploy (auto-pulls weights through the stub registry) ---------------
    let created = d.admin(
        "deploy.create",
        json!({
            "target": "localbox", "model": "tiny", "runner": "llama",
            "name": "tiny-llama", "options": {"ctx": "2048"}, "port": 9070,
        }),
    );
    let id = created["deployment"]["id"].as_str().unwrap().to_string();
    assert_eq!(created["deployment"]["status"], "pulling");
    d.wait_deploy(&id, "running");

    // Weights landed in the target model dir, digest-addressed, with marker.
    let dirs: Vec<_> = std::fs::read_dir(&d.model_dir)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("tiny@sha256-"))
        .collect();
    assert_eq!(dirs.len(), 1, "model dirs: {dirs:?}");
    let model_dir = d.model_dir.join(&dirs[0]);
    assert_eq!(
        std::fs::read(model_dir.join("model.gguf")).unwrap(),
        WEIGHTS
    );
    assert_eq!(
        std::fs::read(model_dir.join("params.json")).unwrap(),
        PARAMS
    );
    let marker: Value =
        serde_json::from_slice(&std::fs::read(model_dir.join(".aciddog-model.json")).unwrap())
            .unwrap();
    assert_eq!(marker["files"].as_array().unwrap().len(), 2);

    // The compose file the fake docker was pointed at is real and correct.
    let compose_path = d.deploy_dir.join(&id).join("compose.yaml");
    let compose = std::fs::read_to_string(&compose_path).unwrap();
    assert!(compose.contains("ghcr.io/test/llama:latest"), "{compose}");
    assert!(compose.contains("\"9070:8080\""), "{compose}");
    assert!(
        compose.contains(&format!("\"{}:/model:ro\"", model_dir.display())),
        "{compose}"
    );
    assert!(compose.contains("--ctx-size"), "{compose}");
    assert!(compose.contains("\"2048\""), "{compose}");
    let docker_log = std::fs::read_to_string(&d.fake_docker_log).unwrap();
    assert!(docker_log.contains("up -d"), "{docker_log}");

    // The pull job is recorded as ready with full byte accounting.
    let pulls = d.admin("pull.list", json!({}))["pulls"].clone();
    assert_eq!(pulls.as_array().unwrap().len(), 1);
    assert_eq!(pulls[0]["status"], "ready");
    assert_eq!(
        pulls[0]["total_bytes"].as_u64().unwrap(),
        (WEIGHTS.len() + PARAMS.len()) as u64
    );
    let installed = d.admin("model.installed", json!({}))["installed"].clone();
    assert_eq!(installed[0]["target"], "localbox");

    // --- logs -----------------------------------------------------------------
    let logs = d.admin("deploy.logs", json!({"deploy": "tiny-llama"}))["logs"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(logs.contains("fake model server"), "{logs}");

    // Port conflicts with a live deployment are refused.
    let conflict = d.rpc_raw(
        "deploy.create",
        json!({"target": "localbox", "model": "tiny", "runner": "llama", "port": 9070}),
    );
    assert!(
        conflict["error"]["message"]
            .as_str()
            .unwrap_or("")
            .contains("already used"),
        "{conflict}"
    );

    // A second deploy of the same model skips the pull (already installed).
    let second = d.admin(
        "deploy.create",
        json!({"target": "localbox", "model": "tiny", "runner": "llama", "port": 9071}),
    );
    assert_eq!(second["deployment"]["status"], "pending");
    let second_id = second["deployment"]["id"].as_str().unwrap().to_string();
    d.wait_deploy(&second_id, "running");
    assert_eq!(
        d.admin("pull.list", json!({}))["pulls"]
            .as_array()
            .unwrap()
            .len(),
        1,
        "no second pull job expected"
    );

    // --- destroy ---------------------------------------------------------------
    d.admin("deploy.destroy", json!({"deploy": id.clone()}));
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let v = d.admin("deploy.status", json!({"deploy": id.clone()}));
        if v["deployment"]["status"] == "stopped" {
            break;
        }
        assert!(Instant::now() < deadline, "never stopped: {v}");
        std::thread::sleep(Duration::from_millis(100));
    }
    let state = std::fs::read_to_string(&d.docker_state).unwrap_or_default();
    assert!(
        !state.contains(&format!("aciddog-model-{id}")),
        "compose project not torn down: {state}"
    );
    assert!(!compose_path.exists(), "deploy dir not cleaned up");
    let _ = d.tmp.path();
}

#[test]
fn regcreds_round_trip_and_validation() {
    let d = Daemon::start("example.com/none:1");
    d.admin(
        "regcred.save",
        json!({"name": "ghcr", "kind": "token", "secret": "tok123"}),
    );
    d.admin(
        "regcred.assign",
        json!({"host": "ghcr.io", "credential": "ghcr"}),
    );
    let listed = d.admin("regcred.list", json!({}));
    assert_eq!(listed["credentials"][0]["name"], "ghcr");
    assert_eq!(listed["assignments"][0]["host"], "ghcr.io");
    // Secrets never appear in list output.
    assert!(!listed.to_string().contains("tok123"), "{listed}");
    let bad = d.rpc_raw(
        "regcred.assign",
        json!({"host": "ghcr.io", "credential": "missing"}),
    );
    assert!(bad.get("error").is_some());
    d.admin("regcred.delete", json!({"name": "ghcr"}));
    assert!(
        d.admin("regcred.list", json!({}))["credentials"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Unknown methods and bad auth are refused.
    let unknown = d.rpc_raw("bogus.method", json!({}));
    assert!(unknown.get("error").is_some());
    let stream = UnixStream::connect(&d.socket).unwrap();
    let mut writer = stream.try_clone().unwrap();
    let mut reader = BufReader::new(stream);
    writeln!(
        writer,
        "{}",
        json!({"id": 1, "method": "deploy.list", "params": {}, "auth": "wrong"})
    )
    .unwrap();
    let mut line = String::new();
    reader.read_line(&mut line).unwrap();
    let resp: Value = serde_json::from_str(&line).unwrap();
    assert!(resp.get("error").is_some(), "{resp}");
    let _ = d.tmp.path();
}
