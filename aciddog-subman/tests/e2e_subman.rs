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
