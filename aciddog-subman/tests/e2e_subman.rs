//! End-to-end CLI tests, env-confined to a temp tree. The `--json` shapes
//! are a contract — the aciddog-web bridge parses them.

use std::os::unix::fs::PermissionsExt;

use assert_cmd::Command;
use tempfile::TempDir;

/// A command whose entire directory tree is confined to a temp dir.
fn cmd(tmp: &TempDir) -> Command {
    let mut c = Command::cargo_bin("aciddog-subman").unwrap();
    c.env("ACIDDOG_SUBMAN_HOME_OVERRIDE", tmp.path().join("home"))
        .env("ACIDDOG_SUBMAN_CONFIG_DIR", tmp.path().join("config"))
        .env("ACIDDOG_SUBMAN_DATA_DIR", tmp.path().join("data"))
        // Keep the live-session check away from the real runtime dir.
        .env("ACIDDOG_RUN_RUNTIME_DIR", tmp.path().join("runtime"))
        // Keep the package-overlay lookup away from the real aciddog-pkg data.
        .env("ACIDDOG_PKG_DATA_DIR", tmp.path().join("pkgdata"))
        .current_dir(tmp.path());
    c
}

fn json_stdout(assert: assert_cmd::assert::Assert) -> serde_json::Value {
    let out = assert.get_output().stdout.clone();
    serde_json::from_slice(&out).expect("stdout is valid JSON")
}

fn write_live_claude(tmp: &TempDir, content: &str) {
    let p = tmp.path().join("home/.claude/.credentials.json");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, content).unwrap();
}

fn live_claude(tmp: &TempDir) -> std::path::PathBuf {
    tmp.path().join("home/.claude/.credentials.json")
}

#[test]
fn list_and_active_json_empty() {
    let tmp = TempDir::new().unwrap();
    let v = json_stdout(cmd(&tmp).args(["list", "--json"]).assert().success());
    assert_eq!(v["accounts"], serde_json::json!([]));

    let v = json_stdout(cmd(&tmp).args(["active", "--json"]).assert().success());
    for p in ["claude", "copilot", "openai", "zai"] {
        assert!(v["active"][p].is_null(), "{p}");
    }
}

#[test]
fn import_switch_roundtrip_swaps_bytes() {
    let tmp = TempDir::new().unwrap();
    write_live_claude(&tmp, "ACCOUNT-A");

    cmd(&tmp)
        .args(["import", "claude", "acct-a"])
        .assert()
        .success();

    // Second live login (simulate re-login by hand), imported as acct-b —
    // must be refused while acct-a is active and unsynced? No: import
    // snapshots live files without touching them, so it just becomes b.
    // Real flows use `login`, but for the swap test overwrite live bytes and
    // sync them into a second account via import-after-remove-active.
    let v = json_stdout(cmd(&tmp).args(["list", "--json"]).assert().success());
    assert_eq!(v["accounts"][0]["provider"], "claude");
    assert_eq!(v["accounts"][0]["name"], "acct-a");
    assert_eq!(v["accounts"][0]["active"], true);

    // Build a second account snapshot directly through the CLI: switch back
    // and forth requires two accounts, so seed acct-b via import from
    // changed live creds after removing the pointer... simplest legitimate
    // path: rename acct-a -> acct-b, then import the live files as acct-a.
    cmd(&tmp)
        .args(["rename", "claude", "acct-a", "acct-b"])
        .assert()
        .success();
    // Renaming the active account keeps it active under the new name.
    let v = json_stdout(cmd(&tmp).args(["active", "--json"]).assert().success());
    assert_eq!(v["active"]["claude"], "acct-b");

    // Change live creds (as a harness token refresh would).
    write_live_claude(&tmp, "ACCOUNT-A-REFRESHED");

    // Switch to acct-b (already active): pure sync-back.
    cmd(&tmp)
        .args(["switch", "claude", "acct-b"])
        .assert()
        .success();

    // Now make a genuinely different second account.
    std::fs::write(live_claude(&tmp), "ACCOUNT-C").unwrap();
    // Live differs from acct-b's snapshot now; switching to a new import
    // first requires adopting? No — acct-b is the active pointer, so switch
    // sync-backs into acct-b. Instead: import is refused for existing names.
    cmd(&tmp)
        .args(["import", "claude", "acct-b"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("already exists"));

    // Adopt as a fresh account and round-trip.
    cmd(&tmp)
        .args(["import", "claude", "acct-c"])
        .assert()
        .success();
    cmd(&tmp)
        .args(["switch", "claude", "acct-b"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(live_claude(&tmp)).unwrap(),
        "ACCOUNT-A-REFRESHED"
    );
    let mode = std::fs::metadata(live_claude(&tmp))
        .unwrap()
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(mode, 0o600);

    cmd(&tmp)
        .args(["switch", "claude", "acct-c"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(live_claude(&tmp)).unwrap(),
        "ACCOUNT-C"
    );
}

#[test]
fn switch_refuses_unmanaged_live_credentials() {
    let tmp = TempDir::new().unwrap();
    write_live_claude(&tmp, "UNMANAGED");

    // Seed a stored account with no active pointer (a store restored from
    // backup, or state.json lost) — switching must refuse to clobber the
    // unmanaged live login.
    let files = tmp.path().join("data/store/claude/work/files/.claude");
    std::fs::create_dir_all(&files).unwrap();
    std::fs::write(files.join(".credentials.json"), "STORED").unwrap();
    std::fs::write(
        tmp.path().join("data/store/claude/work/meta.json"),
        serde_json::json!({
            "name": "work", "provider": "claude",
            "created_at": "2026-01-01T00:00:00Z",
            "last_used_at": "2026-01-01T00:00:00Z"
        })
        .to_string(),
    )
    .unwrap();

    cmd(&tmp)
        .args(["switch", "claude", "work"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("import"));
    // Live file untouched by the refused switch.
    assert_eq!(
        std::fs::read_to_string(live_claude(&tmp)).unwrap(),
        "UNMANAGED"
    );

    // Missing account is its own clear error.
    cmd(&tmp)
        .args(["switch", "claude", "nope"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no account"));
}

#[test]
fn zai_login_via_api_key_and_json_shapes() {
    let tmp = TempDir::new().unwrap();
    cmd(&tmp)
        .args(["login", "zai", "--name", "glm", "--api-key", "-"])
        .write_stdin("zk-test-123\n")
        .assert()
        .success();

    let v = json_stdout(cmd(&tmp).args(["list", "--json"]).assert().success());
    let a = &v["accounts"][0];
    assert_eq!(a["provider"], "zai");
    assert_eq!(a["name"], "glm");
    assert_eq!(a["active"], true);
    assert!(a["created_at"].is_string());
    assert!(a["last_used_at"].is_string());

    // Key stored 0600, never in the home dir.
    let key_path = tmp.path().join("data/store/zai/glm/files/apikey");
    assert_eq!(std::fs::read_to_string(&key_path).unwrap(), "zk-test-123");
    let mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o600);

    let v = json_stdout(cmd(&tmp).args(["active", "--json"]).assert().success());
    assert_eq!(v["active"]["zai"], "glm");

    // zai switch is a pure pointer move (no live files involved).
    cmd(&tmp)
        .args(["login", "zai", "--name", "glm2", "--api-key", "k2"])
        .assert()
        .success();
    cmd(&tmp).args(["switch", "zai", "glm"]).assert().success();
    let v = json_stdout(cmd(&tmp).args(["active", "--json"]).assert().success());
    assert_eq!(v["active"]["zai"], "glm");
}

#[test]
fn usage_json_reports_errors_without_failing() {
    let tmp = TempDir::new().unwrap();
    write_live_claude(&tmp, "{}");
    cmd(&tmp)
        .args(["import", "claude", "main"])
        .assert()
        .success();

    // Bad credentials shape -> ok:false report, exit 0.
    let v = json_stdout(
        cmd(&tmp)
            .args(["usage", "claude", "--json"])
            .assert()
            .success(),
    );
    let r = &v["reports"][0];
    assert_eq!(r["provider"], "claude");
    assert_eq!(r["name"], "main");
    assert_eq!(r["ok"], false);
    assert!(r["error"].is_string());
    assert!(r["fetched_at"].is_string());

    // Provider with no active account -> explicit error row.
    let v = json_stdout(
        cmd(&tmp)
            .args(["usage", "openai", "--json"])
            .assert()
            .success(),
    );
    assert_eq!(v["reports"][0]["ok"], false);
    assert_eq!(v["reports"][0]["error"], "no active account");
}

#[test]
fn json_rejected_on_mutating_commands() {
    let tmp = TempDir::new().unwrap();
    for args in [
        vec!["switch", "claude", "x", "--json"],
        vec!["import", "claude", "x", "--json"],
        vec!["remove", "claude", "x", "--json"],
        vec!["rename", "claude", "x", "y", "--json"],
        vec!["login", "zai", "--api-key", "k", "--json"],
    ] {
        cmd(&tmp)
            .args(&args)
            .assert()
            .failure()
            .stderr(predicates::str::contains("--json is not supported"));
    }
}

#[test]
fn invalid_names_and_providers_rejected() {
    let tmp = TempDir::new().unwrap();
    cmd(&tmp)
        .args(["import", "gemini", "x"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("unknown provider"));
    cmd(&tmp)
        .args(["import", "claude", "Bad_Name"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("invalid account name"));
}

#[test]
fn models_seed_edit_and_json_roundtrip() {
    let tmp = TempDir::new().unwrap();
    write_live_claude(&tmp, "ACCOUNT-A");
    cmd(&tmp)
        .args(["import", "claude", "work"])
        .assert()
        .success();

    // Import seeds the provider defaults; list --json carries them.
    let v = json_stdout(cmd(&tmp).args(["list", "--json"]).assert().success());
    let models = v["accounts"][0]["models"].as_array().unwrap();
    assert!(models.iter().any(|m| m == "opus"), "{models:?}");

    // Show (json) matches list.
    let v = json_stdout(
        cmd(&tmp)
            .args(["models", "claude", "work", "--json"])
            .assert()
            .success(),
    );
    assert_eq!(v["provider"], "claude");
    assert!(
        v["models"]
            .as_array()
            .unwrap()
            .iter()
            .any(|m| m == "sonnet")
    );

    // Add + remove operate on the effective list.
    cmd(&tmp)
        .args([
            "models", "claude", "work", "--add", "opus-4.8", "--remove", "haiku",
        ])
        .assert()
        .success();
    let v = json_stdout(
        cmd(&tmp)
            .args(["models", "claude", "work", "--json"])
            .assert()
            .success(),
    );
    let models: Vec<&str> = v["models"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|m| m.as_str())
        .collect();
    assert!(models.contains(&"opus-4.8"));
    assert!(!models.contains(&"haiku"));

    // Set replaces; clear resets to defaults.
    cmd(&tmp)
        .args(["models", "claude", "work", "--set", "only-this"])
        .assert()
        .success();
    let v = json_stdout(
        cmd(&tmp)
            .args(["models", "claude", "work", "--json"])
            .assert()
            .success(),
    );
    assert_eq!(v["models"], serde_json::json!(["only-this"]));
    cmd(&tmp)
        .args(["models", "claude", "work", "--clear"])
        .assert()
        .success();
    let v = json_stdout(
        cmd(&tmp)
            .args(["models", "claude", "work", "--json"])
            .assert()
            .success(),
    );
    assert!(v["models"].as_array().unwrap().iter().any(|m| m == "haiku"));

    // Mutations reject --json; bad model ids rejected.
    cmd(&tmp)
        .args(["models", "claude", "work", "--add", "x", "--json"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--json is not supported"));
    cmd(&tmp)
        .args(["models", "claude", "work", "--add", "bad model"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("invalid model"));
}

#[test]
fn materialize_and_collect_isolate_credentials() {
    let tmp = TempDir::new().unwrap();
    // Live login with settings alongside the credentials.
    write_live_claude(&tmp, "ACCOUNT-A");
    let settings = tmp.path().join("home/.claude/settings.json");
    std::fs::write(&settings, "{\"user\":\"cfg\"}").unwrap();
    let state_file = tmp.path().join("home/.claude.json");
    std::fs::write(&state_file, "{\"trusted\":true}").unwrap();
    cmd(&tmp)
        .args(["import", "claude", "work"])
        .assert()
        .success();

    // Materialize into a session dir.
    let session = tmp.path().join("session1");
    let v = json_stdout(
        cmd(&tmp)
            .args([
                "materialize",
                "claude",
                "work",
                "--dir",
                session.to_str().unwrap(),
                "--json",
            ])
            .assert()
            .success(),
    );
    let cfg_dir = session.join(".claude");
    assert_eq!(
        v["env"]["CLAUDE_CONFIG_DIR"],
        serde_json::json!(cfg_dir.display().to_string())
    );

    // Credentials are a real 0600 copy; settings are a symlink into the
    // real config dir; the .claude.json state is a private copy.
    let cred = cfg_dir.join(".credentials.json");
    assert_eq!(std::fs::read_to_string(&cred).unwrap(), "ACCOUNT-A");
    assert!(
        !std::fs::symlink_metadata(&cred)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::metadata(&cred).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let linked = cfg_dir.join("settings.json");
    assert!(
        std::fs::symlink_metadata(&linked)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_to_string(&linked).unwrap(),
        "{\"user\":\"cfg\"}"
    );
    let state_copy = cfg_dir.join(".claude.json");
    assert!(
        !std::fs::symlink_metadata(&state_copy)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_to_string(&state_copy).unwrap(),
        "{\"trusted\":true}"
    );

    // A second materialize into the same dir refuses (non-empty).
    cmd(&tmp)
        .args([
            "materialize",
            "claude",
            "work",
            "--dir",
            session.to_str().unwrap(),
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not empty"));

    // Harness refreshes the token inside the session; collect updates the
    // snapshot AND the live home copy (work is the active account).
    std::fs::write(&cred, "ACCOUNT-A-REFRESHED").unwrap();
    cmd(&tmp)
        .args([
            "collect",
            "claude",
            "work",
            "--dir",
            session.to_str().unwrap(),
        ])
        .assert()
        .success();
    let snapshot = tmp
        .path()
        .join("data/store/claude/work/files/.claude/.credentials.json");
    assert_eq!(
        std::fs::read_to_string(&snapshot).unwrap(),
        "ACCOUNT-A-REFRESHED"
    );
    assert_eq!(
        std::fs::read_to_string(live_claude(&tmp)).unwrap(),
        "ACCOUNT-A-REFRESHED"
    );

    // A non-active account's collect touches only the snapshot.
    write_live_claude(&tmp, "OTHER-LIVE");
    cmd(&tmp)
        .args(["import", "claude", "other"])
        .assert()
        .success(); // other is now active
    let session2 = tmp.path().join("session2");
    cmd(&tmp)
        .args([
            "materialize",
            "claude",
            "work",
            "--dir",
            session2.to_str().unwrap(),
        ])
        .assert()
        .success();
    std::fs::write(session2.join(".claude/.credentials.json"), "WORK-NEWER").unwrap();
    cmd(&tmp)
        .args([
            "collect",
            "claude",
            "work",
            "--dir",
            session2.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(std::fs::read_to_string(&snapshot).unwrap(), "WORK-NEWER");
    assert_eq!(
        std::fs::read_to_string(live_claude(&tmp)).unwrap(),
        "OTHER-LIVE"
    );

    // Copilot has no isolation path.
    cmd(&tmp)
        .args(["materialize", "copilot", "x", "--dir", "/tmp/nope"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("not supported"));
}

/// Write an executable stub script into the temp tree.
fn write_stub(tmp: &TempDir, name: &str, body: &str) -> std::path::PathBuf {
    let p = tmp.path().join(name);
    std::fs::write(&p, body).unwrap();
    let mut perm = std::fs::metadata(&p).unwrap().permissions();
    perm.set_mode(0o755);
    std::fs::set_permissions(&p, perm).unwrap();
    p
}

/// A stub aciddog-run that records its argv and prints a discovery result.
fn discovery_stub(tmp: &TempDir, harness: &str, models: &str) -> std::path::PathBuf {
    let calls = tmp.path().join("run-calls.log");
    write_stub(
        tmp,
        "aciddog-run-stub.sh",
        &format!(
            "#!/bin/sh\necho \"$@\" >> {}\nprintf '{{\"harness\":\"{harness}\",\"models\":{models}}}'\n",
            calls.display()
        ),
    )
}

fn run_calls(tmp: &TempDir) -> String {
    std::fs::read_to_string(tmp.path().join("run-calls.log")).unwrap_or_default()
}

/// `models --discover` replaces the stored list with the scraped one
/// (deduped), passes `--subscription` for isolation-capable providers, and
/// prints the read-path JSON shape.
#[test]
fn discover_replaces_models_via_stubbed_run() {
    let tmp = TempDir::new().unwrap();
    write_live_claude(&tmp, "ACCOUNT-A");
    cmd(&tmp)
        .args(["import", "claude", "work"])
        .assert()
        .success();
    let stub = discovery_stub(&tmp, "claude", r#"["fable","opus","fable"]"#);

    let v = json_stdout(
        cmd(&tmp)
            .env("ACIDDOG_SUBMAN_RUN_BIN", &stub)
            .args(["models", "claude", "work", "--discover", "--json"])
            .assert()
            .success(),
    );
    assert_eq!(v["provider"], "claude");
    assert_eq!(v["name"], "work");
    assert_eq!(v["models"], serde_json::json!(["fable", "opus"]));

    // Isolation-capable provider: the throwaway session is pinned to the
    // account, not the live login.
    let calls = run_calls(&tmp);
    assert!(
        calls.contains("discover models claude --json --subscription work"),
        "unexpected stub argv: {calls}"
    );

    // The replacement is persisted.
    let v = json_stdout(
        cmd(&tmp)
            .args(["models", "claude", "work", "--json"])
            .assert()
            .success(),
    );
    assert_eq!(v["models"], serde_json::json!(["fable", "opus"]));
}

/// Copilot has no per-session isolation: discovery reads the live login, so
/// it is refused for inactive accounts and never passes `--subscription`.
#[test]
fn copilot_discover_requires_the_active_account() {
    let tmp = TempDir::new().unwrap();
    let config = tmp.path().join("home/.copilot/config.json");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(
        &config,
        "// This file is managed automatically.\n{\"copilotTokens\": {\"https://github.com:user\": \"gho_test\"}}",
    )
    .unwrap();
    cmd(&tmp)
        .args(["import", "copilot", "one"])
        .assert()
        .success();
    cmd(&tmp)
        .args(["import", "copilot", "two"])
        .assert()
        .success();
    cmd(&tmp)
        .args(["switch", "copilot", "one"])
        .assert()
        .success();
    let stub = discovery_stub(&tmp, "copilot", r#"["gpt-5.4","claude-haiku-4.5"]"#);

    // Inactive account: refused with a switch hint, stub never invoked.
    cmd(&tmp)
        .env("ACIDDOG_SUBMAN_RUN_BIN", &stub)
        .args(["models", "copilot", "two", "--discover"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("switch copilot two"));
    assert_eq!(run_calls(&tmp), "");

    // Active account: runs on the live login, no --subscription.
    cmd(&tmp)
        .env("ACIDDOG_SUBMAN_RUN_BIN", &stub)
        .args(["models", "copilot", "one", "--discover"])
        .assert()
        .success();
    let calls = run_calls(&tmp);
    assert!(
        calls.contains("discover models copilot --json"),
        "unexpected stub argv: {calls}"
    );
    assert!(
        !calls.contains("--subscription"),
        "copilot must not get --subscription: {calls}"
    );
}

/// A failing discovery leaves the stored models untouched.
#[test]
fn failed_discovery_leaves_models_untouched() {
    let tmp = TempDir::new().unwrap();
    write_live_claude(&tmp, "ACCOUNT-A");
    cmd(&tmp)
        .args(["import", "claude", "work"])
        .assert()
        .success();
    let stub = write_stub(
        &tmp,
        "aciddog-run-stub.sh",
        "#!/bin/sh\necho 'discovery exploded' >&2\nexit 1\n",
    );

    cmd(&tmp)
        .env("ACIDDOG_SUBMAN_RUN_BIN", &stub)
        .args(["models", "claude", "work", "--discover"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("discovery exploded"));

    // Still the provider default seeds.
    let v = json_stdout(
        cmd(&tmp)
            .args(["models", "claude", "work", "--json"])
            .assert()
            .success(),
    );
    assert!(v["models"].as_array().unwrap().iter().any(|m| m == "haiku"));
}

/// Point the claude login at a stub that fabricates fresh credentials, so
/// the whole `login` flow runs headless.
fn stub_login_config(tmp: &TempDir) {
    let login = write_stub(
        tmp,
        "claude-login-stub.sh",
        "#!/bin/sh\nmkdir -p \"$ACIDDOG_SUBMAN_HOME_OVERRIDE/.claude\"\necho FRESH-LOGIN > \"$ACIDDOG_SUBMAN_HOME_OVERRIDE/.claude/.credentials.json\"\n",
    );
    let config_dir = tmp.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.wcl"),
        format!(
            "provider \"claude\" {{\n  login_cmd = \"{}\"\n}}\n",
            login.display()
        ),
    )
    .unwrap();
}

/// `login` auto-discovers models on success; `--no-discover` skips it; a
/// failing discovery only warns.
#[test]
fn login_auto_discovers_models() {
    let tmp = TempDir::new().unwrap();
    stub_login_config(&tmp);
    let stub = discovery_stub(&tmp, "claude", r#"["fable","opus"]"#);

    cmd(&tmp)
        .env("ACIDDOG_SUBMAN_RUN_BIN", &stub)
        .args(["login", "claude", "--name", "fresh"])
        .assert()
        .success()
        .stdout(predicates::str::contains("fresh models: fable, opus"));
    let v = json_stdout(
        cmd(&tmp)
            .args(["models", "claude", "fresh", "--json"])
            .assert()
            .success(),
    );
    assert_eq!(v["models"], serde_json::json!(["fable", "opus"]));
}

#[test]
fn login_no_discover_keeps_the_seeds() {
    let tmp = TempDir::new().unwrap();
    stub_login_config(&tmp);
    let stub = discovery_stub(&tmp, "claude", r#"["fable","opus"]"#);

    cmd(&tmp)
        .env("ACIDDOG_SUBMAN_RUN_BIN", &stub)
        .args(["login", "claude", "--name", "fresh", "--no-discover"])
        .assert()
        .success();
    assert_eq!(run_calls(&tmp), "", "discovery stub must not run");
    let v = json_stdout(
        cmd(&tmp)
            .args(["models", "claude", "fresh", "--json"])
            .assert()
            .success(),
    );
    assert!(v["models"].as_array().unwrap().iter().any(|m| m == "haiku"));
}

#[test]
fn login_survives_a_failed_discovery() {
    let tmp = TempDir::new().unwrap();
    stub_login_config(&tmp);
    let stub = write_stub(
        &tmp,
        "aciddog-run-stub.sh",
        "#!/bin/sh\necho 'no session for you' >&2\nexit 1\n",
    );

    cmd(&tmp)
        .env("ACIDDOG_SUBMAN_RUN_BIN", &stub)
        .args(["login", "claude", "--name", "fresh"])
        .assert()
        .success()
        .stderr(predicates::str::contains("model discovery failed"));
    // Logged in fine, seeds intact.
    let v = json_stdout(cmd(&tmp).args(["active", "--json"]).assert().success());
    assert_eq!(v["active"]["claude"], "fresh");
}

/// Point `login copilot` at a stub standing in for `copilot login`.
fn stub_copilot_login_config(tmp: &TempDir, config_body: &str) {
    let login = write_stub(
        tmp,
        "copilot-login-stub.sh",
        &format!(
            "#!/bin/sh\nmkdir -p \"$ACIDDOG_SUBMAN_HOME_OVERRIDE/.copilot\"\n{{\necho '// This file is managed automatically.'\necho '{config_body}'\n}} > \"$ACIDDOG_SUBMAN_HOME_OVERRIDE/.copilot/config.json\"\n"
        ),
    );
    let config_dir = tmp.path().join("config");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.wcl"),
        format!(
            "provider \"copilot\" {{\n  login_cmd = \"{}\"\n}}\n",
            login.display()
        ),
    )
    .unwrap();
}

/// The keyring-less flow (aciddog-web container): `copilot login` writes the
/// token into ~/.copilot/config.json, which subman archives as the account.
#[test]
fn copilot_login_adopts_the_config_file_token() {
    let tmp = TempDir::new().unwrap();
    stub_copilot_login_config(
        &tmp,
        r#"{"copilotTokens": {"https://github.com:user": "gho_fresh"}, "lastLoggedInUser": {"host": "https://github.com", "login": "testuser"}}"#,
    );

    cmd(&tmp)
        .args(["login", "copilot", "--name", "work", "--no-discover"])
        .assert()
        .success();
    let v = json_stdout(cmd(&tmp).args(["list", "--json"]).assert().success());
    assert_eq!(v["accounts"][0]["provider"], "copilot");
    assert_eq!(v["accounts"][0]["name"], "work");
    assert_eq!(v["accounts"][0]["active"], true);
    assert_eq!(v["accounts"][0]["label"], "testuser");
}

/// The keyring flow (desktops): `copilot login` succeeds but the token goes
/// to the OS keyring — config.json stays token-less, and subman must refuse
/// with the keyring explanation rather than archive an empty login.
#[test]
fn copilot_login_refuses_a_keyring_only_token() {
    let tmp = TempDir::new().unwrap();
    stub_copilot_login_config(&tmp, r#"{"firstLaunchAt": "2026-07-15T00:00:00.000Z"}"#);

    cmd(&tmp)
        .args(["login", "copilot", "--name", "work", "--no-discover"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("keyring"));
    let v = json_stdout(cmd(&tmp).args(["list", "--json"]).assert().success());
    assert_eq!(v["accounts"], serde_json::json!([]));
}

#[test]
fn materialize_unions_package_overlay() {
    let tmp = TempDir::new().unwrap();
    write_live_claude(&tmp, "ACCOUNT-A");
    let home_cfg = tmp.path().join("home/.claude");
    std::fs::create_dir_all(home_cfg.join("skills/global-skill")).unwrap();
    std::fs::write(home_cfg.join("skills/global-skill/SKILL.md"), "global").unwrap();
    std::fs::write(
        home_cfg.join("settings.json"),
        r#"{"model":"opus","hooks":{"Stop":[{"hooks":[{"command":"user-hook"}]}]}}"#,
    )
    .unwrap();
    std::fs::write(
        tmp.path().join("home/.claude.json"),
        r#"{"trusted":true,"mcpServers":{"global":{"command":"g"}}}"#,
    )
    .unwrap();
    cmd(&tmp)
        .args(["import", "claude", "work"])
        .assert()
        .success();

    // The pair's package overlay, as `aciddog-pkg --scope sub` deploys it.
    let overlay = tmp.path().join("pkgdata/subs/claude/work");
    std::fs::create_dir_all(overlay.join(".claude/skills/sub-skill")).unwrap();
    std::fs::write(overlay.join(".claude/skills/sub-skill/SKILL.md"), "sub").unwrap();
    std::fs::write(
        overlay.join(".claude/settings.json"),
        r#"{"model":"sonnet","hooks":{"Stop":[{"_aicore":"pkg/fmt","hooks":[{"command":"pkg-hook"}]}]}}"#,
    )
    .unwrap();
    std::fs::write(
        overlay.join(".claude.json"),
        r#"{"mcpServers":{"sub":{"command":"s"}}}"#,
    )
    .unwrap();

    let session = tmp.path().join("session-ov");
    cmd(&tmp)
        .args([
            "materialize",
            "claude",
            "work",
            "--dir",
            session.to_str().unwrap(),
        ])
        .assert()
        .success();
    let cfg = session.join(".claude");

    // Shared dir exploded into a real dir holding links from BOTH trees.
    assert!(
        !std::fs::symlink_metadata(cfg.join("skills"))
            .unwrap()
            .file_type()
            .is_symlink()
    );
    assert_eq!(
        std::fs::read_to_string(cfg.join("skills/global-skill/SKILL.md")).unwrap(),
        "global"
    );
    assert_eq!(
        std::fs::read_to_string(cfg.join("skills/sub-skill/SKILL.md")).unwrap(),
        "sub"
    );

    // settings.json is a real merged copy: sub leaf wins, user hook kept,
    // marked package hook appended.
    let meta = std::fs::symlink_metadata(cfg.join("settings.json")).unwrap();
    assert!(!meta.file_type().is_symlink());
    let settings: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cfg.join("settings.json")).unwrap()).unwrap();
    assert_eq!(settings["model"], "sonnet");
    let stops = settings["hooks"]["Stop"].as_array().unwrap();
    assert_eq!(stops.len(), 2, "{stops:?}");
    assert!(
        stops
            .iter()
            .any(|h| h["hooks"][0]["command"] == "user-hook")
    );
    assert!(stops.iter().any(|h| h["_aicore"] == "pkg/fmt"));

    // .claude.json: global copy + overlay MCP fragment, both servers present.
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(cfg.join(".claude.json")).unwrap()).unwrap();
    assert_eq!(state["trusted"], true);
    assert_eq!(state["mcpServers"]["global"]["command"], "g");
    assert_eq!(state["mcpServers"]["sub"]["command"], "s");

    // Credentials still a private real copy.
    let cred = cfg.join(".credentials.json");
    assert_eq!(std::fs::read_to_string(&cred).unwrap(), "ACCOUNT-A");
    assert!(
        !std::fs::symlink_metadata(&cred)
            .unwrap()
            .file_type()
            .is_symlink()
    );

    // Removing the account reports the leftover overlay (aciddog-pkg is not
    // on PATH in this test env, so the purge shell-out falls back to a note).
    cmd(&tmp)
        .args(["remove", "claude", "work"])
        .assert()
        .success()
        .stderr(predicates::str::contains(
            "aciddog-pkg sub purge claude work",
        ));
}
