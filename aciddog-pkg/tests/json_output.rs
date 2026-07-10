//! `--json` contract tests — the aciddog-web bridge parses these shapes.

use assert_cmd::Command;
use tempfile::TempDir;

/// A command whose entire directory tree is confined to a temp dir.
fn cmd(tmp: &TempDir) -> Command {
    let mut c = Command::cargo_bin("aciddog-pkg").unwrap();
    c.env("ACIDDOG_PKG_HOME_OVERRIDE", tmp.path())
        .env("ACIDDOG_PKG_CONFIG_DIR", tmp.path().join("config"))
        .env("ACIDDOG_PKG_CACHE_DIR", tmp.path().join("cache"))
        .env("ACIDDOG_PKG_DATA_DIR", tmp.path().join("data"))
        // Keep harness detection away from the real PATH/HOME.
        .env("PATH", tmp.path().join("bin"))
        .current_dir(tmp.path());
    c
}

fn json_stdout(assert: assert_cmd::assert::Assert) -> serde_json::Value {
    let out = assert.get_output().stdout.clone();
    serde_json::from_slice(&out).expect("stdout is valid JSON")
}

#[test]
fn harness_list_json_covers_all_harnesses() {
    let tmp = TempDir::new().unwrap();
    let v = json_stdout(
        cmd(&tmp)
            .args(["harness", "list", "--json"])
            .assert()
            .success(),
    );
    let rows = v["harnesses"].as_array().expect("harnesses array");
    assert_eq!(rows.len(), 6);
    let names: Vec<&str> = rows
        .iter()
        .map(|r| r["harness"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["claude", "codex", "copilot", "opencode", "pi", "omp"]
    );
    for r in rows {
        assert!(r["detected"].is_boolean());
        assert!(r["system_managed"].is_boolean());
        assert!(r["binary"].is_null() || r["binary"].is_string());
        assert!(r["version"].is_null() || r["version"].is_string());
    }
}

#[test]
fn repo_list_json_empty() {
    let tmp = TempDir::new().unwrap();
    let v = json_stdout(
        cmd(&tmp)
            .args(["repo", "list", "--json"])
            .assert()
            .success(),
    );
    assert_eq!(v["repos"], serde_json::json!([]));
}

#[test]
fn list_json_empty_lock() {
    let tmp = TempDir::new().unwrap();
    let v = json_stdout(cmd(&tmp).args(["list", "--json"]).assert().success());
    assert_eq!(v["scope"], "user");
    assert_eq!(v["packages"], serde_json::json!([]));
}

#[test]
fn list_json_project_scope() {
    let tmp = TempDir::new().unwrap();
    let v = json_stdout(
        cmd(&tmp)
            .args(["list", "--json", "--scope", "project"])
            .assert()
            .success(),
    );
    assert_eq!(v["scope"], "project");
    assert_eq!(v["packages"], serde_json::json!([]));
}

#[test]
fn list_available_json_empty() {
    let tmp = TempDir::new().unwrap();
    let v = json_stdout(
        cmd(&tmp)
            .args(["list", "--available", "--json"])
            .assert()
            .success(),
    );
    assert_eq!(v["packages"], serde_json::json!([]));
}

#[test]
fn search_json_empty() {
    let tmp = TempDir::new().unwrap();
    let v = json_stdout(
        cmd(&tmp)
            .args(["search", "nope", "--json"])
            .assert()
            .success(),
    );
    assert_eq!(v["results"], serde_json::json!([]));
}

#[test]
fn json_rejected_on_mutating_commands() {
    let tmp = TempDir::new().unwrap();
    for args in [
        vec!["install", "foo", "--json"],
        vec!["harness", "install", "claude", "--json", "--dry-run"],
        vec!["repo", "refresh", "--json"],
        vec!["deploy", "--json"],
    ] {
        cmd(&tmp)
            .args(&args)
            .assert()
            .failure()
            .stderr(predicates::str::contains("--json is not supported"));
    }
}
