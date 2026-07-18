//! End-to-end tests: spawn the real model daemon against a temp tree with a
//! fake `docker` and a minimal in-process OCI registry (including the 401 →
//! Bearer-token dance, catalog/tags browsing and ORAS-style pushes), then
//! drive probe → deploy (auto-pull) → logs → destroy, plus Hugging Face
//! search/import against an in-process HF stub, through the socket.

#![cfg(unix)]

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

fn sha256_hex(data: &[u8]) -> String {
    use sha2::digest::Digest;
    let out = sha2::Sha256::digest(data);
    out.iter().map(|b| format!("{b:02x}")).collect()
}

const WEIGHTS: &[u8] = b"GGUF-fake-weights-payload-0123456789";
const PARAMS: &[u8] = b"{\"context\": 4096}\n";

/// Shared registry state: seeded catalog entries plus everything pushed.
#[derive(Default)]
struct RegState {
    /// Extra catalog-only repo names (pagination fodder).
    seeded: Vec<String>,
    /// (repo, digest) → blob bytes.
    blobs: HashMap<(String, String), Vec<u8>>,
    /// (repo, tag) → manifest bytes.
    manifests: HashMap<(String, String), Vec<u8>>,
    /// upload uuid → repo.
    uploads: HashMap<String, String>,
    upload_seq: u64,
}

impl RegState {
    fn catalog(&self) -> Vec<String> {
        let mut repos: Vec<String> = self.seeded.clone();
        repos.extend(self.manifests.keys().map(|(repo, _)| repo.clone()));
        repos.sort();
        repos.dedup();
        repos
    }
}

/// An in-process OCI registry over plain HTTP (one request per connection).
/// Unauthenticated requests get a 401 + WWW-Authenticate challenge; the
/// token endpoint hands out a fixed Bearer token. Supports manifest/blob
/// GET/HEAD, `_catalog` (n/last pagination), tags/list, and push uploads
/// (sha256-verified).
struct StubRegistry {
    port: u16,
    state: Arc<Mutex<RegState>>,
}

impl StubRegistry {
    fn start() -> StubRegistry {
        StubRegistry::start_with_seeded(Vec::new())
    }

    fn start_with_seeded(seeded: Vec<String>) -> StubRegistry {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut state = RegState {
            seeded,
            ..RegState::default()
        };
        state
            .manifests
            .insert(("weights".into(), "q4".into()), manifest_body());
        for payload in [WEIGHTS, PARAMS] {
            state.blobs.insert(
                ("weights".into(), format!("sha256:{}", sha256_hex(payload))),
                payload.to_vec(),
            );
        }
        // The weights artifact's (empty) config blob, so runner_manifest on it
        // resolves to a label-less config instead of a missing blob.
        state.blobs.insert(
            ("weights".into(), format!("sha256:{}", sha256_hex(b"{}"))),
            b"{}".to_vec(),
        );
        // A labeled runner IMAGE at runners/labeled:v1: an OCI index pointing
        // at a child image manifest whose config blob carries the
        // dev.aciddog.runner label.
        let repo = "runners/labeled".to_string();
        let config = runner_image_config();
        let config_digest = format!("sha256:{}", sha256_hex(&config));
        let child = json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.manifest.v1+json",
            "config": {
                "mediaType": "application/vnd.oci.image.config.v1+json",
                "digest": config_digest,
                "size": config.len(),
            },
            "layers": [{
                "mediaType": "application/vnd.oci.image.layer.v1.tar+gzip",
                "digest": format!("sha256:{}", sha256_hex(b"rootfs")),
                "size": 6,
            }],
        })
        .to_string()
        .into_bytes();
        let child_digest = format!("sha256:{}", sha256_hex(&child));
        let index = json!({
            "schemaVersion": 2,
            "mediaType": "application/vnd.oci.image.index.v1+json",
            "manifests": [{
                "mediaType": "application/vnd.oci.image.manifest.v1+json",
                "digest": child_digest,
                "size": child.len(),
                "platform": {"os": "linux", "architecture": "amd64"},
            }],
        })
        .to_string()
        .into_bytes();
        state.blobs.insert((repo.clone(), config_digest), config);
        state.manifests.insert((repo.clone(), child_digest), child);
        state.manifests.insert((repo, "v1".into()), index);
        let state = Arc::new(Mutex::new(state));
        let shared = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let state = shared.clone();
                let _ = std::thread::spawn(move || handle_registry(stream, port, state));
            }
        });
        StubRegistry { port, state }
    }

    fn host(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    fn reference(&self) -> String {
        format!("127.0.0.1:{}/weights:q4", self.port)
    }
}

/// The image config blob for runners/labeled:v1, carrying a ROCm-flavoured
/// runner manifest in its dev.aciddog.runner label.
fn runner_image_config() -> Vec<u8> {
    let label = json!({
        "schema": 1,
        "name": "labeled",
        "description": "llama.cpp server (ROCm)",
        "port": 8080,
        "model_input": "file",
        "model_formats": ["gguf"],
        "args": ["--host", "0.0.0.0", "--port", "{port}", "-m", "{model_path}/{model_file}"],
        "env": ["HSA_OVERRIDE_GFX_VERSION=10.3.0"],
        "gpus": false,
        "shm_size": "2g",
        "devices": ["/dev/kfd", "/dev/dri"],
        "ipc": "host",
        "security_opt": ["seccomp:unconfined"],
        "options": [
            {"name": "ctk", "flag": "-ctk", "description": "KV cache K quant type"},
            {"name": "threads", "env": "OMP_NUM_THREADS", "default": "8", "description": "CPU threads"},
        ],
    })
    .to_string();
    json!({
        "architecture": "amd64",
        "os": "linux",
        "config": {"Labels": {"dev.aciddog.runner": label}},
        "rootfs": {"type": "layers", "diff_ids": []},
    })
    .to_string()
    .into_bytes()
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

/// Read an HTTP request body framed by Content-Length or chunked encoding.
fn read_http_body(
    reader: &mut BufReader<TcpStream>,
    content_length: Option<usize>,
    chunked: bool,
) -> Vec<u8> {
    if chunked {
        let mut body = Vec::new();
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let size = usize::from_str_radix(line.trim(), 16).unwrap_or(0);
            if size == 0 {
                let mut trailer = String::new();
                let _ = reader.read_line(&mut trailer);
                break;
            }
            let mut chunk = vec![0u8; size];
            if reader.read_exact(&mut chunk).is_err() {
                break;
            }
            body.extend_from_slice(&chunk);
            let mut crlf = String::new();
            let _ = reader.read_line(&mut crlf);
        }
        body
    } else if let Some(n) = content_length {
        let mut body = vec![0u8; n];
        let _ = reader.read_exact(&mut body);
        body
    } else {
        Vec::new()
    }
}

fn respond(stream: &mut TcpStream, status: &str, headers: &[String], body: &[u8]) {
    let mut response = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
    for header in headers {
        response.push_str(header);
        response.push_str("\r\n");
    }
    response.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.write_all(body);
}

fn query_param(query: &str, key: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == key).then(|| v.to_string())
    })
}

fn handle_registry(mut stream: TcpStream, port: u16, state: Arc<Mutex<RegState>>) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let (path, query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    let (path, query) = (path.to_string(), query.to_string());
    let mut authorized = false;
    let mut content_length: Option<usize> = None;
    let mut chunked = false;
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
        if let Some(v) = lower.strip_prefix("content-length:") {
            content_length = v.trim().parse().ok();
        }
        if lower.starts_with("transfer-encoding:") && lower.contains("chunked") {
            chunked = true;
        }
    }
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
    let body = if method == "PUT" || method == "POST" {
        read_http_body(&mut reader, content_length, chunked)
    } else {
        Vec::new()
    };

    // --- catalog + tags ----------------------------------------------------
    if method == "GET" && path == "/v2/_catalog" {
        let n: usize = query_param(&query, "n")
            .and_then(|v| v.parse().ok())
            .unwrap_or(100);
        let last = query_param(&query, "last");
        let all = state.lock().unwrap().catalog();
        let start = match &last {
            Some(last) => all.iter().position(|r| r == last).map_or(0, |i| i + 1),
            None => 0,
        };
        let page: Vec<&String> = all.iter().skip(start).take(n).collect();
        let body = json!({ "repositories": page }).to_string();
        respond(
            &mut stream,
            "200 OK",
            &["Content-Type: application/json".into()],
            body.as_bytes(),
        );
        return;
    }
    if method == "GET"
        && let Some(repo) = path
            .strip_prefix("/v2/")
            .and_then(|rest| rest.strip_suffix("/tags/list"))
    {
        let mut tags: Vec<String> = state
            .lock()
            .unwrap()
            .manifests
            .keys()
            .filter(|(r, _)| r == repo)
            .map(|(_, tag)| tag.clone())
            .collect();
        tags.sort();
        let body = json!({ "name": repo, "tags": tags }).to_string();
        respond(
            &mut stream,
            "200 OK",
            &["Content-Type: application/json".into()],
            body.as_bytes(),
        );
        return;
    }

    // --- manifests ----------------------------------------------------------
    if let Some((repo, selector)) = path
        .strip_prefix("/v2/")
        .and_then(|rest| rest.rsplit_once("/manifests/"))
    {
        match method.as_str() {
            "GET" => {
                let manifest = state
                    .lock()
                    .unwrap()
                    .manifests
                    .get(&(repo.to_string(), selector.to_string()))
                    .cloned();
                match manifest {
                    Some(manifest) => respond(
                        &mut stream,
                        "200 OK",
                        &[
                            "Content-Type: application/vnd.oci.image.manifest.v1+json".into(),
                            format!("Docker-Content-Digest: sha256:{}", sha256_hex(&manifest)),
                        ],
                        &manifest,
                    ),
                    None => respond(&mut stream, "404 Not Found", &[], b"no manifest"),
                }
            }
            "PUT" => {
                state
                    .lock()
                    .unwrap()
                    .manifests
                    .insert((repo.to_string(), selector.to_string()), body);
                respond(&mut stream, "201 Created", &[], b"");
            }
            _ => respond(&mut stream, "405 Method Not Allowed", &[], b""),
        }
        return;
    }

    // --- blob uploads --------------------------------------------------------
    if method == "POST"
        && let Some(repo) = path
            .strip_prefix("/v2/")
            .and_then(|rest| rest.strip_suffix("/blobs/uploads/"))
    {
        let uuid = {
            let mut s = state.lock().unwrap();
            s.upload_seq += 1;
            let uuid = format!("upload-{}", s.upload_seq);
            s.uploads.insert(uuid.clone(), repo.to_string());
            uuid
        };
        respond(
            &mut stream,
            "202 Accepted",
            &[format!("Location: /v2/{repo}/blobs/uploads/{uuid}")],
            b"",
        );
        return;
    }
    if method == "PUT"
        && let Some((_, uuid)) = path
            .strip_prefix("/v2/")
            .and_then(|rest| rest.rsplit_once("/blobs/uploads/"))
    {
        let Some(digest) = query_param(&query, "digest") else {
            respond(&mut stream, "400 Bad Request", &[], b"missing digest");
            return;
        };
        let mut s = state.lock().unwrap();
        let Some(repo) = s.uploads.remove(uuid) else {
            respond(&mut stream, "404 Not Found", &[], b"unknown upload");
            return;
        };
        if digest != format!("sha256:{}", sha256_hex(&body)) {
            respond(&mut stream, "400 Bad Request", &[], b"digest mismatch");
            return;
        }
        s.blobs.insert((repo, digest), body);
        respond(&mut stream, "201 Created", &[], b"");
        return;
    }

    // --- blobs ---------------------------------------------------------------
    if let Some((repo, digest)) = path
        .strip_prefix("/v2/")
        .and_then(|rest| rest.rsplit_once("/blobs/"))
    {
        let blob = state
            .lock()
            .unwrap()
            .blobs
            .get(&(repo.to_string(), digest.to_string()))
            .cloned();
        match (method.as_str(), blob) {
            ("HEAD", Some(_)) => respond(&mut stream, "200 OK", &[], b""),
            ("HEAD", None) => respond(&mut stream, "404 Not Found", &[], b""),
            ("GET", Some(blob)) => respond(
                &mut stream,
                "200 OK",
                &["Content-Type: application/octet-stream".into()],
                &blob,
            ),
            _ => respond(&mut stream, "404 Not Found", &[], b"no blob"),
        }
        return;
    }
    if path == "/v2/" {
        respond(&mut stream, "200 OK", &[], b"{}");
        return;
    }
    respond(&mut stream, "404 Not Found", &[], b"not found");
}

const HF_WEIGHTS: &[u8] = b"fake-hf-gguf-weights-payload-abcdef";
const HF_README: &[u8] = b"# tiny model\n";

/// An in-process Hugging Face hub stub: model search, file listing with
/// blob sizes, and raw file downloads at the main revision.
struct HfStub {
    port: u16,
}

impl HfStub {
    fn start() -> HfStub {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let _ = std::thread::spawn(move || handle_hf(stream));
            }
        });
        HfStub { port }
    }

    fn base(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

fn handle_hf(mut stream: TcpStream) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
        return;
    }
    let target = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_string();
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line.trim().is_empty() {
            break;
        }
    }
    let (path, _query) = target.split_once('?').unwrap_or((target.as_str(), ""));
    if target.starts_with("/api/models?") {
        let body = json!([
            {"id": "acme/tiny-model", "downloads": 1234, "likes": 7,
             "lastModified": "2026-01-01T00:00:00.000Z"},
            {"id": "acme/other-model", "downloads": 5, "likes": 0},
        ])
        .to_string();
        respond(
            &mut stream,
            "200 OK",
            &["Content-Type: application/json".into()],
            body.as_bytes(),
        );
        return;
    }
    if path == "/api/models/acme/tiny-model" {
        let body = json!({
            "id": "acme/tiny-model",
            "siblings": [
                {"rfilename": "model.q4.gguf", "size": HF_WEIGHTS.len()},
                {"rfilename": "README.md", "size": HF_README.len()},
                {"rfilename": "nosize.txt"},
            ],
        })
        .to_string();
        respond(
            &mut stream,
            "200 OK",
            &["Content-Type: application/json".into()],
            body.as_bytes(),
        );
        return;
    }
    if path == "/acme/tiny-model/resolve/main/model.q4.gguf" {
        respond(
            &mut stream,
            "200 OK",
            &["Content-Type: application/octet-stream".into()],
            HF_WEIGHTS,
        );
        return;
    }
    if path == "/acme/tiny-model/resolve/main/README.md" {
        respond(
            &mut stream,
            "200 OK",
            &["Content-Type: text/markdown".into()],
            HF_README,
        );
        return;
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
        Daemon::start_env(registry_reference, &[])
    }

    fn start_env(registry_reference: &str, extra_env: &[(&str, String)]) -> Daemon {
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
            .env_remove("HF_TOKEN")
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
                "timed out waiting for {key} to reach {want}, at {status}: {v}"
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

    // --- deployment definitions: save → activate → deactivate → delete ------
    // Distinct name from earlier deployments: status lookups are by id OR
    // name, so reusing "tiny-llama" would match the destroyed row.
    let saved = d.admin(
        "deploydef.save",
        json!({"name": "tiny-def", "target": "localbox", "model": "tiny",
               "runner": "llama", "options": {"ctx": "2048"}, "port": 9101}),
    );
    assert_eq!(saved["def"]["options"]["ctx"], "2048");
    let err = d.admin_err(
        "deploydef.save",
        json!({"name": "bad", "target": "localbox", "model": "tiny",
               "runner": "llama", "options": {"bogus": "1"}}),
    );
    assert!(
        err.contains("bogus") || err.contains("unknown option"),
        "{err}"
    );
    let defs = d.admin("deploydef.list", json!({}))["defs"].clone();
    assert_eq!(defs.as_array().unwrap().len(), 1);
    assert!(
        defs[0]["active"].is_null(),
        "inactive def has no active info"
    );
    let activated = d.admin("deploydef.activate", json!({"name": "tiny-def"}));
    let def_deploy_id = activated["deployment"]["id"].as_str().unwrap().to_string();
    let err = d.admin_err("deploydef.activate", json!({"name": "tiny-def"}));
    assert!(err.contains("already active"), "{err}");
    d.wait_deploy(&def_deploy_id, "running");
    let defs = d.admin("deploydef.list", json!({}))["defs"].clone();
    assert_eq!(defs[0]["active"]["status"], "running");
    assert_eq!(defs[0]["active"]["api_port"], 9101);
    let err = d.admin_err("deploydef.delete", json!({"name": "tiny-def"}));
    assert!(err.contains("active"), "{err}");
    d.admin("deploydef.deactivate", json!({"name": "tiny-def"}));
    d.wait_deploy(&def_deploy_id, "stopped");
    let err = d.admin_err("deploydef.deactivate", json!({"name": "tiny-def"}));
    assert!(err.contains("not active"), "{err}");
    d.admin("deploydef.delete", json!({"name": "tiny-def"}));
    assert_eq!(
        d.admin("deploydef.list", json!({}))["defs"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // --- API-managed model/runner presets feed deployments too ---------------
    d.admin(
        "model.save",
        json!({"name": "tiny-api", "reference": registry.reference(), "file": "model.gguf",
               "quant": "Q4_K_M"}),
    );
    d.admin(
        "runner.save",
        json!({"name": "api-runner", "image": "ghcr.io/test/api:1", "port": 8080,
               "args": ["--port", "{port}", "-m", "{model_path}/{model_file}"],
               "env": [], "gpus": false,
               "options": [{"name": "ctx", "flag": "--ctx-size", "default": "4096"}]}),
    );
    let models = d.admin("model.list", json!({}))["models"].clone();
    let api_model = models
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["name"] == "tiny-api")
        .unwrap()
        .clone();
    assert_eq!(api_model["source"], "api");
    let err = d.admin_err(
        "model.save",
        json!({"name": "tiny", "reference": "x.example/y:1", "file": "f"}),
    );
    assert!(err.contains("defined in the daemon config"), "{err}");
    d.admin(
        "deploydef.save",
        json!({"name": "api-def", "target": "localbox", "model": "tiny-api",
               "runner": "api-runner", "port": 9102}),
    );
    let activated = d.admin("deploydef.activate", json!({"name": "api-def"}));
    let api_deploy_id = activated["deployment"]["id"].as_str().unwrap().to_string();
    d.wait_deploy(&api_deploy_id, "running");
    // Presets in use by a definition cannot be deleted.
    let err = d.admin_err("model.delete", json!({"name": "tiny-api"}));
    assert!(err.contains("used by deployment"), "{err}");
    let err = d.admin_err("runner.delete", json!({"name": "api-runner"}));
    assert!(err.contains("used by deployment"), "{err}");
    d.admin("deploydef.deactivate", json!({"name": "api-def"}));
    d.wait_deploy(&api_deploy_id, "stopped");
    d.admin("deploydef.delete", json!({"name": "api-def"}));
    d.admin("model.delete", json!({"name": "tiny-api"}));
    d.admin("runner.delete", json!({"name": "api-runner"}));

    // --- runner manifest → runner.save → deploy renders devices/ipc ----------
    d.admin(
        "registry.save",
        json!({"name": "stub", "host": registry.host(), "insecure": true}),
    );
    let manifest = d.admin(
        "registry.runner_manifest",
        json!({"registry": "stub", "repository": "runners/labeled", "tag": "v1"}),
    )["manifest"]
        .clone();
    assert_eq!(manifest["devices"], json!(["/dev/kfd", "/dev/dri"]));
    let mut save = manifest.clone();
    save["image"] = json!(format!("{}/runners/labeled:v1", registry.host()));
    d.admin("runner.save", save);
    d.admin(
        "deploydef.save",
        json!({"name": "labeled-def", "target": "localbox", "model": "tiny",
               "runner": "labeled", "port": 9103}),
    );
    let activated = d.admin("deploydef.activate", json!({"name": "labeled-def"}));
    let labeled_deploy_id = activated["deployment"]["id"].as_str().unwrap().to_string();
    d.wait_deploy(&labeled_deploy_id, "running");
    let compose =
        std::fs::read_to_string(d.deploy_dir.join(&labeled_deploy_id).join("compose.yaml"))
            .unwrap();
    assert!(compose.contains("devices:"), "{compose}");
    assert!(compose.contains("- \"/dev/kfd\""), "{compose}");
    assert!(compose.contains("- \"/dev/dri\""), "{compose}");
    assert!(compose.contains("ipc: \"host\""), "{compose}");
    assert!(compose.contains("security_opt:"), "{compose}");
    assert!(compose.contains("- \"seccomp:unconfined\""), "{compose}");
    assert!(compose.contains("shm_size: \"2g\""), "{compose}");
    // Option defaults from the manifest land too (threads env default 8).
    assert!(compose.contains("- \"OMP_NUM_THREADS=8\""), "{compose}");
    d.admin("deploydef.deactivate", json!({"name": "labeled-def"}));
    d.wait_deploy(&labeled_deploy_id, "stopped");
    d.admin("deploydef.delete", json!({"name": "labeled-def"}));
    d.admin("runner.delete", json!({"name": "labeled"}));
    let _ = d.tmp.path();
}

#[test]
fn registry_browse_and_hf_import() {
    // 1200 seeded catalog repos force the daemon's n=1000 pagination loop
    // across two pages; a few namespaced entries exercise the prefix filter.
    let mut seeded: Vec<String> = (0..1200).map(|i| format!("bulk-{i:04}")).collect();
    seeded.extend([
        "models/qwen3".to_string(),
        "models/llama".to_string(),
        "runners/vllm".to_string(),
    ]);
    let registry = StubRegistry::start_with_seeded(seeded);
    let hf = HfStub::start();
    let d = Daemon::start_env(
        "example.com/none:1",
        &[("ACIDDOG_MODEL_HF_BASE", hf.base())],
    );
    d.admin(
        "registry.save",
        json!({"name": "stub", "host": registry.host(), "insecure": true}),
    );

    // --- catalog (paginated) + q filter -------------------------------------
    let repos = d.admin("registry.catalog", json!({"registry": "stub"}))["repositories"].clone();
    let repos: Vec<&str> = repos
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(repos.len(), 1205, "pagination lost repos");
    assert!(repos.contains(&"weights"));
    assert!(repos.contains(&"bulk-1199"));
    let filtered = d.admin(
        "registry.catalog",
        json!({"registry": "stub", "q": "WEIGH"}),
    )["repositories"]
        .clone();
    assert_eq!(filtered, json!(["weights"]));
    let none = d.admin(
        "registry.catalog",
        json!({"registry": "stub", "q": "no-such-repo"}),
    )["repositories"]
        .clone();
    assert_eq!(none.as_array().unwrap().len(), 0);
    let err = d.admin_err("registry.catalog", json!({"registry": "nope"}));
    assert!(err.contains("unknown registry"), "{err}");
    // registry.files resolves an artifact's manifest to its file list.
    let files = d.admin(
        "registry.files",
        json!({"registry": "stub", "repository": "weights", "tag": "q4"}),
    );
    let names: Vec<&str> = files["files"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["filename"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["model.gguf", "params.json"]);
    assert_eq!(
        files["total_bytes"].as_u64().unwrap(),
        (WEIGHTS.len() + PARAMS.len()) as u64
    );
    let err = d.admin_err(
        "registry.files",
        json!({"registry": "stub", "repository": "weights", "tag": "no such tag"}),
    );
    assert!(err.contains("invalid tag"), "{err}");
    let err = d.admin_err(
        "registry.files",
        json!({"registry": "stub", "repository": "missing", "tag": "q4"}),
    );
    assert!(err.contains("manifest fetch failed"), "{err}");
    // Namespace prefix filter: models/ vs runners/ browsing.
    let models = d.admin(
        "registry.catalog",
        json!({"registry": "stub", "prefix": "models/"}),
    )["repositories"]
        .clone();
    assert_eq!(models, json!(["models/llama", "models/qwen3"]));
    let runners = d.admin(
        "registry.catalog",
        json!({"registry": "stub", "prefix": "runners/"}),
    )["repositories"]
        .clone();
    assert_eq!(runners, json!(["runners/labeled", "runners/vllm"]));
    // Prefix and q compose.
    let combo = d.admin(
        "registry.catalog",
        json!({"registry": "stub", "prefix": "models/", "q": "qwen"}),
    )["repositories"]
        .clone();
    assert_eq!(combo, json!(["models/qwen3"]));

    // --- runner manifests (dev.aciddog.runner image label) -------------------
    let m = d.admin(
        "registry.runner_manifest",
        json!({"registry": "stub", "repository": "runners/labeled", "tag": "v1"}),
    )["manifest"]
        .clone();
    assert_eq!(m["schema"], 1);
    assert_eq!(m["name"], "labeled");
    assert_eq!(m["description"], "llama.cpp server (ROCm)");
    assert_eq!(m["port"], 8080);
    assert_eq!(m["model_input"], "file");
    assert_eq!(m["model_formats"], json!(["gguf"]));
    assert_eq!(m["args"][0], "--host");
    assert_eq!(m["env"], json!(["HSA_OVERRIDE_GFX_VERSION=10.3.0"]));
    assert_eq!(m["gpus"], false);
    assert_eq!(m["shm_size"], "2g");
    assert_eq!(m["devices"], json!(["/dev/kfd", "/dev/dri"]));
    assert_eq!(m["ipc"], "host");
    assert_eq!(m["security_opt"], json!(["seccomp:unconfined"]));
    assert_eq!(m["options"][0]["name"], "ctk");
    assert_eq!(m["options"][0]["flag"], "-ctk");
    assert_eq!(m["options"][0]["description"], "KV cache K quant type");
    assert_eq!(m["options"][1]["env"], "OMP_NUM_THREADS");
    assert_eq!(m["options"][1]["default"], "8");
    // An image without the label errors clearly; validation mirrors files.
    let err = d.admin_err(
        "registry.runner_manifest",
        json!({"registry": "stub", "repository": "weights", "tag": "q4"}),
    );
    assert!(err.contains("no dev.aciddog.runner label"), "{err}");
    let err = d.admin_err(
        "registry.runner_manifest",
        json!({"registry": "stub", "repository": "runners/labeled", "tag": "no such tag"}),
    );
    assert!(err.contains("invalid tag"), "{err}");
    let err = d.admin_err(
        "registry.runner_manifest",
        json!({"registry": "nope", "repository": "runners/labeled", "tag": "v1"}),
    );
    assert!(err.contains("unknown registry"), "{err}");

    // --- tags ----------------------------------------------------------------
    let tags = d.admin(
        "registry.tags",
        json!({"registry": "stub", "repository": "weights"}),
    )["tags"]
        .clone();
    assert_eq!(tags, json!(["q4"]));
    for bad in ["", "has space", "/leading", "a/../b"] {
        let err = d.admin_err(
            "registry.tags",
            json!({"registry": "stub", "repository": bad}),
        );
        assert!(err.contains("invalid repository"), "{bad:?}: {err}");
    }

    // --- Hugging Face search + file listing ----------------------------------
    let models = d.admin("import.hf_search", json!({"q": "tiny"}))["models"].clone();
    assert_eq!(models[0]["id"], "acme/tiny-model");
    assert_eq!(models[0]["downloads"], 1234);
    assert_eq!(models[0]["likes"], 7);
    assert_eq!(models[1]["id"], "acme/other-model");
    let files = d.admin("import.hf_files", json!({"repo": "acme/tiny-model"}))["files"].clone();
    let files = files.as_array().unwrap();
    assert_eq!(files.len(), 3);
    assert_eq!(files[0]["path"], "model.q4.gguf");
    assert_eq!(files[0]["size"].as_u64().unwrap(), HF_WEIGHTS.len() as u64);
    assert_eq!(files[2]["size"], 0, "missing size defaults to 0");
    let err = d.admin_err("import.hf_files", json!({"repo": "../evil"}));
    assert!(err.contains("invalid"), "{err}");

    // --- import validation ----------------------------------------------------
    let base = json!({
        "registry": "stub", "hf_repo": "acme/tiny-model",
        "files": ["model.q4.gguf"], "repository": "acme-tiny", "tag": "v1",
    });
    let mut bad = base.clone();
    bad["registry"] = json!("nope");
    assert!(
        d.admin_err("import.start", bad)
            .contains("unknown registry")
    );
    let mut bad = base.clone();
    bad["files"] = json!([]);
    assert!(
        d.admin_err("import.start", bad)
            .contains("at least one file")
    );
    let mut bad = base.clone();
    bad["repository"] = json!("Bad Repo");
    assert!(d.admin_err("import.start", bad).contains("repository"));
    let mut bad = base.clone();
    bad["tag"] = json!("-bad");
    assert!(d.admin_err("import.start", bad).contains("invalid tag"));

    // --- the import itself ----------------------------------------------------
    let started = d.admin(
        "import.start",
        json!({
            "registry": "stub", "hf_repo": "acme/tiny-model",
            "files": ["model.q4.gguf", "README.md"],
            "repository": "acme-tiny", "tag": "v1",
        }),
    );
    let id = started["import"]["id"].as_str().unwrap().to_string();
    assert!(id.starts_with('i'), "import id {id:?}");
    let deadline = Instant::now() + Duration::from_secs(30);
    let done = loop {
        let imports = d.admin("import.list", json!({}))["imports"].clone();
        let job = imports
            .as_array()
            .unwrap()
            .iter()
            .find(|j| j["id"] == json!(id))
            .cloned()
            .expect("import listed");
        match job["status"].as_str().unwrap() {
            "ready" => break job,
            "error" | "canceled" => panic!("import failed: {}", job["error"]),
            _ => {}
        }
        assert!(Instant::now() < deadline, "import never finished: {job}");
        std::thread::sleep(Duration::from_millis(100));
    };
    let total = (HF_WEIGHTS.len() + HF_README.len()) as u64;
    assert_eq!(done["total_bytes"].as_u64().unwrap(), total);
    assert_eq!(done["done_bytes"].as_u64().unwrap(), total);
    assert!(done["finished_at"].is_string());

    // The registry received sha256-verified blobs + the manifest.
    {
        let state = registry.state.lock().unwrap();
        for payload in [HF_WEIGHTS, HF_README, b"{}".as_slice()] {
            let digest = format!("sha256:{}", sha256_hex(payload));
            assert_eq!(
                state.blobs.get(&("acme-tiny".to_string(), digest.clone())),
                Some(&payload.to_vec()),
                "blob {digest} missing or corrupt"
            );
        }
        let manifest: Value = serde_json::from_slice(
            state
                .manifests
                .get(&("acme-tiny".to_string(), "v1".to_string()))
                .expect("manifest pushed"),
        )
        .unwrap();
        assert_eq!(manifest["schemaVersion"], 2);
        assert_eq!(
            manifest["config"]["mediaType"],
            "application/vnd.oci.empty.v1+json"
        );
        let layers = manifest["layers"].as_array().unwrap();
        assert_eq!(layers.len(), 2);
        assert_eq!(
            layers[0]["annotations"]["org.opencontainers.image.title"],
            "model.q4.gguf"
        );
        assert_eq!(
            layers[0]["digest"],
            json!(format!("sha256:{}", sha256_hex(HF_WEIGHTS)))
        );
        assert_eq!(layers[0]["size"].as_u64().unwrap(), HF_WEIGHTS.len() as u64);
        assert_eq!(
            layers[1]["annotations"]["org.opencontainers.image.title"],
            "README.md"
        );
    }

    // The pushed artifact is now browsable: tags + catalog list it.
    let tags = d.admin(
        "registry.tags",
        json!({"registry": "stub", "repository": "acme-tiny"}),
    )["tags"]
        .clone();
    assert_eq!(tags, json!(["v1"]));
    let filtered =
        d.admin("registry.catalog", json!({"registry": "stub", "q": "acme"}))["repositories"]
            .clone();
    assert_eq!(filtered, json!(["acme-tiny"]));

    // Canceling a finished import is a no-op (false).
    let canceled = d.admin("import.cancel", json!({"import": id}))["canceled"].clone();
    assert_eq!(canceled, json!(false));
    let err = d.admin_err("import.cancel", json!({"import": "i-nope"}));
    assert!(err.contains("unknown import"), "{err}");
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
