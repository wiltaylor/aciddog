//! End-to-end tests: the real `aciddog` binary against a stub bridge — an
//! axum server speaking the forge envelope on auth/health routes and raw
//! bridge JSON everywhere else, recording every request it sees.

use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};

use assert_cmd::Command;
use axum::body::Body;
use axum::extract::State;
use axum::http::{Request, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

#[derive(Debug, Clone)]
struct Seen {
    method: String,
    path: String,
    auth: Option<String>,
    body: Value,
}

#[derive(Clone)]
struct Stub {
    open_mode: bool,
    log: Arc<Mutex<Vec<Seen>>>,
}

fn envelope_ok(data: Value) -> Response {
    axum::Json(json!({"ok": true, "data": data})).into_response()
}

fn envelope_err(status: StatusCode, msg: &str) -> Response {
    (status, axum::Json(json!({"ok": false, "error": msg}))).into_response()
}

async fn handler(State(stub): State<Stub>, req: Request<Body>) -> Response {
    let (parts, body) = req.into_parts();
    let bytes = axum::body::to_bytes(body, 1 << 20)
        .await
        .unwrap_or_default();
    let body_json: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    let auth = parts
        .headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    stub.log.lock().unwrap().push(Seen {
        method: parts.method.to_string(),
        path: parts.uri.path().to_string(),
        auth: auth.clone(),
        body: body_json.clone(),
    });

    let authed = auth.as_deref() == Some("Bearer stub-token");
    match (parts.method.as_str(), parts.uri.path()) {
        ("GET", "/api/health") => envelope_ok(json!({
            "status": "ok",
            "auth_enabled": !stub.open_mode,
        })),
        ("POST", "/api/auth/login") => {
            if stub.open_mode {
                return envelope_err(StatusCode::NOT_FOUND, "auth is disabled");
            }
            if body_json.get("username").and_then(|v| v.as_str()) == Some("wil")
                && body_json.get("password").and_then(|v| v.as_str()) == Some("pw")
            {
                envelope_ok(json!({
                    "token": "stub-token",
                    "expires_at": 99999999999u64,
                    "user": {"name": "wil", "roles": []},
                }))
            } else {
                envelope_err(StatusCode::UNAUTHORIZED, "invalid username or password")
            }
        }
        ("GET", "/api/auth/me") => {
            if authed {
                envelope_ok(json!({"sub": "wil", "roles": []}))
            } else {
                envelope_err(StatusCode::UNAUTHORIZED, "missing or invalid token")
            }
        }
        // Bridge routes answer raw JSON (no envelope).
        ("GET", "/api/state") => axum::Json(json!({
            "workspaces": [
                {"id": "w-1", "name": "main", "root": "/tmp/ws/main"},
                {"id": "w-2", "name": "other", "root": "/tmp/ws/other"},
            ],
            "tabs": [],
            "panes": [],
        }))
        .into_response(),
        ("POST", "/api/workspace/rename") => axum::Json(json!({})).into_response(),
        ("GET", "/api/task/mailboxes") => {
            envelope_err(StatusCode::SERVICE_UNAVAILABLE, "taskd_unavailable")
        }
        ("GET", "/api/gitcred/list") => {
            // Installation-wide: the bridge's policy layer refuses it to a
            // workspace-scoped agent capability.
            if auth.as_deref() == Some("Bearer aciddog_agt_scoped") {
                envelope_err(
                    StatusCode::FORBIDDEN,
                    "/api/gitcred/list is outside this agent's grant (workspace ws1)",
                )
            } else if authed {
                axum::Json(json!({"credentials": []})).into_response()
            } else {
                envelope_err(StatusCode::UNAUTHORIZED, "missing or invalid token")
            }
        }
        ("POST", "/api/broken") => envelope_err(StatusCode::BAD_REQUEST, "broken input"),
        // Everything else echoes — the escape-hatch round-trip check.
        (method, path) => axum::Json(json!({
            "echo": {"method": method, "path": path, "body": body_json},
        }))
        .into_response(),
    }
}

/// Start a stub bridge on an ephemeral port; returns its base URL + log.
fn start_stub(open_mode: bool) -> (String, Arc<Mutex<Vec<Seen>>>) {
    let log: Arc<Mutex<Vec<Seen>>> = Arc::default();
    let stub = Stub {
        open_mode,
        log: log.clone(),
    };
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(async move {
            let app = axum::Router::new().fallback(handler).with_state(stub);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            tx.send(listener.local_addr().unwrap()).unwrap();
            axum::serve(listener, app).await.unwrap();
        });
    });
    let addr = rx.recv().unwrap();
    (format!("http://{addr}"), log)
}

struct Env {
    url: String,
    log: Arc<Mutex<Vec<Seen>>>,
    tmp: tempfile::TempDir,
}

fn setup(open_mode: bool) -> Env {
    let (url, log) = start_stub(open_mode);
    Env {
        url,
        log,
        tmp: tempfile::tempdir().unwrap(),
    }
}

fn cmd(env: &Env) -> Command {
    let mut c = Command::cargo_bin("aciddog").unwrap();
    c.env("ACIDDOG_URL", &env.url)
        .env("ACIDDOG_CLI_CONFIG_DIR", env.tmp.path().join("config"))
        .env("ACIDDOG_CLI_STATE_DIR", env.tmp.path().join("state"))
        .env_remove("ACIDDOG_TOKEN")
        .env_remove("ACIDDOG_WORKSPACE")
        .env_remove("HERDR_WORKSPACE_ID");
    c
}

fn token_file(env: &Env) -> std::path::PathBuf {
    env.tmp.path().join("state/token.json")
}

#[test]
fn login_stores_token_0600_and_later_commands_send_bearer() {
    let env = setup(false);
    cmd(&env)
        .args(["login", "wil", "--password", "pw"])
        .assert()
        .success()
        .stdout(predicates::str::contains("logged in as wil"));
    let meta = std::fs::metadata(token_file(&env)).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let stored: Value =
        serde_json::from_str(&std::fs::read_to_string(token_file(&env)).unwrap()).unwrap();
    assert_eq!(stored["token"], "stub-token");
    assert_eq!(stored["url"], env.url);

    cmd(&env).arg("whoami").assert().success();
    let log = env.log.lock().unwrap();
    let me = log.iter().find(|s| s.path == "/api/auth/me").unwrap();
    assert_eq!(me.auth.as_deref(), Some("Bearer stub-token"));
}

#[test]
fn expired_stored_token_is_not_sent() {
    let env = setup(false);
    std::fs::create_dir_all(env.tmp.path().join("state")).unwrap();
    std::fs::write(
        token_file(&env),
        json!({"url": env.url, "user": "wil", "token": "stub-token", "expires_at": 1}).to_string(),
    )
    .unwrap();
    cmd(&env).arg("state").assert().success();
    let log = env.log.lock().unwrap();
    let state = log.iter().find(|s| s.path == "/api/state").unwrap();
    assert_eq!(state.auth, None);
}

#[test]
fn url_mismatched_stored_token_is_not_sent() {
    let env = setup(false);
    std::fs::create_dir_all(env.tmp.path().join("state")).unwrap();
    std::fs::write(
        token_file(&env),
        json!({
            "url": "http://somewhere-else:1",
            "user": "wil",
            "token": "stub-token",
            "expires_at": 99999999999u64,
        })
        .to_string(),
    )
    .unwrap();
    cmd(&env).arg("state").assert().success();
    let log = env.log.lock().unwrap();
    let state = log.iter().find(|s| s.path == "/api/state").unwrap();
    assert_eq!(state.auth, None);
}

#[test]
fn json_output_is_the_unwrapped_payload() {
    let env = setup(false);
    let out = cmd(&env).args(["health", "--json"]).assert().success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let v: Value = serde_json::from_str(&stdout).unwrap();
    // forge envelope unwrapped: auth_enabled at the top level, no "ok" key.
    assert_eq!(v["auth_enabled"], true);
    assert!(v.get("ok").is_none());
}

#[test]
fn api_error_maps_to_exit_1_with_message() {
    let env = setup(false);
    cmd(&env)
        .args(["api", "POST", "/api/broken", "{}"])
        .assert()
        .code(1);
    // Wrapped commands surface the envelope's error string on stderr.
    let assert = cmd(&env)
        .args(["mail", "unread"]) // stub answers 503 taskd_unavailable
        .assert()
        .code(1);
    let stderr = String::from_utf8(assert.get_output().stderr.clone()).unwrap();
    assert!(
        stderr.contains("task daemon is offline"),
        "stderr: {stderr}"
    );
}

#[test]
fn unauthorized_maps_to_exit_3_with_login_hint() {
    let env = setup(false);
    let assert = cmd(&env).args(["gitcred", "list"]).assert().code(3);
    let stderr = String::from_utf8(assert.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("aciddog login"), "stderr: {stderr}");
}

#[test]
fn connection_refused_maps_to_exit_4() {
    let env = setup(false);
    let mut c = cmd(&env);
    c.env("ACIDDOG_URL", "http://127.0.0.1:9"); // discard port — nothing listens
    let assert = c.arg("status").assert().code(4);
    let stderr = String::from_utf8(assert.get_output().stderr.clone()).unwrap();
    assert!(stderr.contains("not reachable"), "stderr: {stderr}");
}

/// Write `config.wcl` into the env's config dir and hand back a command that
/// actually reads it: `ACIDDOG_URL` would otherwise win the precedence race.
fn cmd_with_config(env: &Env, src: &str) -> Command {
    let dir = env.tmp.path().join("config");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("config.wcl"), src).unwrap();
    let mut c = cmd(env);
    c.env_remove("ACIDDOG_URL");
    c
}

#[test]
fn root_level_url_warns_and_is_not_used() {
    // The compiled-in default is where an ignored config lands us; if a real
    // bridge is listening there the assertion below is meaningless.
    if std::net::TcpStream::connect("127.0.0.1:8787").is_ok() {
        eprintln!("skipping: something is listening on 127.0.0.1:8787");
        return;
    }
    let env = setup(false);
    let assert = cmd_with_config(&env, &format!("url = \"{}\"\n", env.url))
        .arg("status")
        .assert()
        .code(4);
    let stderr = String::from_utf8(assert.get_output().stderr.clone()).unwrap();
    // The warning names the file and the shape the key should have had.
    assert!(stderr.contains("config.wcl"), "stderr: {stderr}");
    assert!(
        stderr.contains("ignoring top-level key(s) `url`"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("cli { }"), "stderr: {stderr}");
    // …and the failure no longer blames the bridge without qualification.
    assert!(
        stderr.contains("exists but sets no cli.url"),
        "stderr: {stderr}"
    );
    // The stub never heard from us — the configured URL really was dropped.
    assert!(env.log.lock().unwrap().is_empty());
}

#[test]
fn cli_block_url_is_honoured_and_stays_quiet() {
    let env = setup(false);
    let assert = cmd_with_config(&env, &format!("cli {{\n  url = \"{}\"\n}}\n", env.url))
        .arg("status")
        .assert()
        .success();
    let stderr = String::from_utf8(assert.get_output().stderr.clone()).unwrap();
    assert!(stderr.is_empty(), "stderr: {stderr}");
    assert!(
        env.log
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.path == "/api/health")
    );
}

#[test]
fn api_escape_hatch_round_trips_method_path_and_body() {
    let env = setup(false);
    let out = cmd(&env)
        .args(["api", "POST", "/api/anything/nested", r#"{"a": 1}"#])
        .assert()
        .success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["echo"]["method"], "POST");
    assert_eq!(v["echo"]["path"], "/api/anything/nested");
    assert_eq!(v["echo"]["body"]["a"], 1);
}

#[test]
fn open_mode_login_is_friendly_and_exits_0() {
    let env = setup(true);
    cmd(&env)
        .args(["login", "wil", "--password", "pw"])
        .assert()
        .success()
        .stdout(predicates::str::contains("auth is disabled"));
    assert!(!token_file(&env).exists());
}

#[test]
fn bad_credentials_map_to_exit_3() {
    let env = setup(false);
    cmd(&env)
        .args(["login", "wil", "--password", "wrong"])
        .assert()
        .code(3);
}

#[test]
fn an_out_of_scope_403_is_a_clean_message_not_a_panic_or_a_relogin() {
    let env = setup(false);
    cmd(&env)
        .env("ACIDDOG_TOKEN", "aciddog_agt_scoped")
        .args(["gitcred", "list"])
        .assert()
        // API error, not exit 3 — re-logging in would not help, and an agent
        // must not be nudged towards credentials it does not have.
        .code(1)
        .stderr(predicates::str::contains("403"))
        .stderr(predicates::str::contains("outside this agent's grant"))
        .stderr(predicates::str::contains("don't route around it"));
    // The capability travelled as a bearer token, unchanged.
    let log = env.log.lock().unwrap();
    let call = log.iter().find(|s| s.path == "/api/gitcred/list").unwrap();
    assert_eq!(call.auth.as_deref(), Some("Bearer aciddog_agt_scoped"));
}

#[test]
fn workspace_names_resolve_to_ids_client_side() {
    let env = setup(false);
    cmd(&env)
        .args(["workspace", "rename", "other", "renamed"])
        .assert()
        .success();
    let log = env.log.lock().unwrap();
    let rename = log
        .iter()
        .find(|s| s.path == "/api/workspace/rename")
        .unwrap();
    assert_eq!(rename.method, "POST");
    assert_eq!(rename.body["workspace_id"], "w-2");
    assert_eq!(rename.body["name"], "renamed");
}

#[test]
fn workspace_env_fallback_is_used() {
    let env = setup(false);
    let mut c = cmd(&env);
    c.env("ACIDDOG_WORKSPACE", "main");
    c.args(["tab", "create"]).assert().success();
    let log = env.log.lock().unwrap();
    let create = log.iter().find(|s| s.path == "/api/tab/create").unwrap();
    assert_eq!(create.body["workspace_id"], "w-1");
}

#[test]
fn status_reports_auth_and_token_state() {
    let env = setup(false);
    let out = cmd(&env).args(["status", "--json"]).assert().success();
    let stdout = String::from_utf8(out.get_output().stdout.clone()).unwrap();
    let v: Value = serde_json::from_str(&stdout).unwrap();
    assert_eq!(v["auth_enabled"], true);
    assert_eq!(v["token"], "none");
    // status never sends auth
    let log = env.log.lock().unwrap();
    let health = log.iter().find(|s| s.path == "/api/health").unwrap();
    assert_eq!(health.auth, None);
}
