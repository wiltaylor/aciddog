//! End-to-end tool-discovery tests: stub harness binaries on a prepended
//! PATH (that is how `binary_path` resolves them), a temp ACIDDOG_PKG_* tree,
//! and the real `aciddog-pkg` binary driven through
//! `harness tools --discover` and the install auto-discovery hook.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use assert_cmd::Command;
use tempfile::TempDir;

struct World {
    _tmp: TempDir,
    root: PathBuf,
}

impl World {
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        let root = tmp.path().to_path_buf();
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        World { _tmp: tmp, root }
    }

    /// Write an executable stub named like a harness binary into <root>/bin.
    fn stub(&self, name: &str, body: &str) {
        let p = self.root.join("bin").join(name);
        std::fs::write(&p, body).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn cmd(&self) -> Command {
        let mut c = Command::cargo_bin("aciddog-pkg").unwrap();
        c.env("ACIDDOG_PKG_HOME_OVERRIDE", self.root.join("home"))
            .env("ACIDDOG_PKG_CONFIG_DIR", self.root.join("config"))
            .env("ACIDDOG_PKG_CACHE_DIR", self.root.join("cache"))
            .env("ACIDDOG_PKG_DATA_DIR", self.root.join("data"))
            .env(
                "PATH",
                format!("{}:/usr/bin:/bin", self.root.join("bin").display()),
            )
            .current_dir(&self.root);
        c
    }

    fn cache_file(&self, harness: &str) -> PathBuf {
        self.root.join("data/tools").join(format!("{harness}.json"))
    }
}

fn json_stdout(assert: assert_cmd::assert::Assert) -> serde_json::Value {
    serde_json::from_slice(&assert.get_output().stdout.clone()).expect("stdout is valid JSON")
}

/// A claude stub: answers --version, and for -p prints the stream-json
/// init event carrying the tool list (the deterministic discovery path).
fn claude_stub(world: &World) {
    world.stub(
        "claude",
        r#"#!/bin/sh
case "$1" in
--version) echo "9.9.9 (Claude Code)";;
-p) printf '%s\n' '{"type":"system","subtype":"hook_started"}' '{"type":"system","subtype":"init","tools":["Bash","Read","mcp__srv__lookup"]}' '{"type":"result"}';;
esac
"#,
    );
}

#[test]
fn discover_claude_via_init_event() {
    let world = World::new();
    claude_stub(&world);

    let v = json_stdout(
        world
            .cmd()
            .args(["--json", "harness", "tools", "--discover", "claude"])
            .assert()
            .success(),
    );
    assert_eq!(v["discovered"]["claude"]["ok"], true);
    assert_eq!(v["discovered"]["claude"]["count"], 3);
    let ids: Vec<&str> = v["tools"]["claude"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["Bash", "Read", "mcp__srv__lookup"]);
    // Known ids keep their static labels/descriptions; unknown = id.
    let bash = &v["tools"]["claude"][0];
    assert_eq!(bash["label"], "Bash");
    assert_eq!(bash["description"], "Run shell commands");
    assert_eq!(v["tools"]["claude"][2]["label"], "mcp__srv__lookup");
    // Other harnesses untouched: codex still the static table.
    assert!(
        v["tools"]["codex"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["id"] == "web_search")
    );

    // Cache persisted with version + method; read path uses it.
    let record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(world.cache_file("claude")).unwrap()).unwrap();
    assert_eq!(record["method"], "init_event");
    assert_eq!(record["harness_version"], "9.9.9 (Claude Code)");
    let v = json_stdout(
        world
            .cmd()
            .args(["--json", "harness", "tools"])
            .assert()
            .success(),
    );
    assert_eq!(v["tools"]["claude"].as_array().unwrap().len(), 3);
}

#[test]
fn discover_codex_via_model_reply() {
    let world = World::new();
    // Reply arrives as item.completed agent_message events, array fenced.
    world.stub(
        "codex",
        r#"#!/bin/sh
if [ "$1" = "--version" ]; then echo "codex 1.0"; exit 0; fi
printf '%s\n' '{"type":"turn.started"}' '{"type":"item.completed","item":{"type":"agent_message","text":"Here you go:\n```json\n[{\"id\":\"shell\",\"description\":\"run commands\"},{\"id\":\"web_search\"}]\n```"}}'
"#,
    );

    let v = json_stdout(
        world
            .cmd()
            .args(["--json", "harness", "tools", "--discover", "codex"])
            .assert()
            .success(),
    );
    assert_eq!(v["discovered"]["codex"]["ok"], true);
    let tools = v["tools"]["codex"].as_array().unwrap();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0]["id"], "shell");
    assert_eq!(tools[0]["description"], "run commands");
    // web_search matches a static entry: label backfilled.
    assert_eq!(tools[1]["label"], "Web search");
}

#[test]
fn garbage_reply_fails_loud_and_leaves_static() {
    let world = World::new();
    world.stub(
        "copilot",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 1.0; exit 0; fi\necho 'I cannot list my tools, sorry.'\n",
    );

    world
        .cmd()
        .args(["harness", "tools", "--discover", "copilot"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("no JSON array"));
    assert!(!world.cache_file("copilot").exists(), "no cache on failure");

    // Static fallback intact.
    let v = json_stdout(
        world
            .cmd()
            .args(["--json", "harness", "tools"])
            .assert()
            .success(),
    );
    assert!(v["tools"]["copilot"].as_array().unwrap().len() >= 5);
}

#[test]
fn not_logged_in_error_surfaces_stderr() {
    let world = World::new();
    world.stub(
        "codex",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 1.0; exit 0; fi\necho 'Not logged in. Run codex login first.' >&2\nexit 1\n",
    );
    world
        .cmd()
        .args(["harness", "tools", "--discover", "codex"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("Run codex login first"));
}

#[test]
fn install_auto_discovers_best_effort() {
    let world = World::new();
    claude_stub(&world);
    std::fs::create_dir_all(world.root.join("config")).unwrap();
    std::fs::write(
        world.root.join("config/config.wcl"),
        "harness \"claude\" {\n  install_cmd = \":\"\n}\n",
    )
    .unwrap();

    world
        .cmd()
        .args(["harness", "install", "claude"])
        .assert()
        .success()
        .stdout(predicates::str::contains("discovered 3 tools"));
    assert!(world.cache_file("claude").exists());

    // A failing discovery (harness prints garbage) must not fail the install.
    let world = World::new();
    world.stub(
        "claude",
        "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 1.0; exit 0; fi\necho nope\n",
    );
    std::fs::create_dir_all(world.root.join("config")).unwrap();
    std::fs::write(
        world.root.join("config/config.wcl"),
        "harness \"claude\" {\n  install_cmd = \":\"\n}\n",
    )
    .unwrap();
    world
        .cmd()
        .args(["harness", "install", "claude"])
        .assert()
        .success()
        .stderr(predicates::str::contains("tool discovery skipped"));
    assert!(!world.cache_file("claude").exists());

    // --no-discover skips entirely (no warning either).
    let world = World::new();
    claude_stub(&world);
    std::fs::create_dir_all(world.root.join("config")).unwrap();
    std::fs::write(
        world.root.join("config/config.wcl"),
        "harness \"claude\" {\n  install_cmd = \":\"\n}\n",
    )
    .unwrap();
    world
        .cmd()
        .args(["harness", "install", "claude", "--no-discover"])
        .assert()
        .success();
    assert!(!world.cache_file("claude").exists());
}

#[test]
fn discover_model_override_reaches_argv() {
    let world = World::new();
    // The stub records its argv; discovery must pass the configured model.
    let argv_log = world.root.join("argv.log");
    world.stub(
        "claude",
        &format!(
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 1.0; exit 0; fi\necho \"$@\" > {}\nprintf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"tools\":[\"Bash\"]}}'\n",
            argv_log.display()
        ),
    );
    std::fs::create_dir_all(world.root.join("config")).unwrap();
    std::fs::write(
        world.root.join("config/config.wcl"),
        "harness \"claude\" {\n  discover_model = \"my-cheap-model\"\n}\n",
    )
    .unwrap();

    world
        .cmd()
        .args(["harness", "tools", "--discover", "claude"])
        .assert()
        .success();
    let argv = std::fs::read_to_string(&argv_log).unwrap();
    assert!(argv.contains("--model my-cheap-model"), "{argv}");
}

/// The stub tree must not leak into `harness tools` without --discover.
#[test]
fn plain_tools_never_probes_binaries() {
    let world = World::new();
    // A booby-trapped stub: running it would create a marker file.
    let marker = world.root.join("probed");
    world.stub(
        "claude",
        &format!("#!/bin/sh\ntouch {}\n", marker.display()),
    );
    world
        .cmd()
        .args(["--json", "harness", "tools"])
        .assert()
        .success();
    assert!(!marker.exists(), "read path must not spawn harnesses");
}

/// `harness tools <name>` without --discover is a usage error.
#[test]
fn harness_arg_requires_discover() {
    let world = World::new();
    world
        .cmd()
        .args(["harness", "tools", "claude"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--discover"));
}
