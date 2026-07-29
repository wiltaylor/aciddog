//! End-to-end cover for the first-frame folder-trust gate: spawn a session
//! into a never-before-seen worktree and assert via `screen.get` that the
//! trust prompt is not showing.
//!
//! The harness binary is the scriptable fake, configured under the name
//! `claude` so the real `claude` handler and the real launch path run. Its
//! `trustgate` command re-enacts the gate: it reads the same state file the
//! real harness does and shows the same selector unless the cwd (or an
//! ancestor) carries `hasTrustDialogAccepted`. That keeps the test hermetic —
//! no `claude` install, no network, no tokens — while still exercising the
//! seeding end to end.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::{Value, json};

mod common;
use common::scrub_ambient_env;

const TRUST_PROMPT: &str = "Quick safety check";
const READY: &str = "TRUST OK";

struct TrustSession {
    _child: Box<dyn portable_pty::Child + Send + Sync>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
    _reader_thread: std::thread::JoinHandle<Vec<u8>>,
    socket: PathBuf,
}

/// A temp tree shaped like the real thing: an aciddog workspace root
/// (`workspace.wcl`) with a repo and per-ticket worktrees under `.tree/`, plus
/// a private `$HOME` so the developer's own `~/.claude.json` is never in play.
struct Workspace {
    tmp: tempfile::TempDir,
}

impl Workspace {
    fn new() -> Workspace {
        let tmp = tempfile::tempdir().expect("tempdir");
        for sub in ["rt", "cfg", "cache", "data", "state", "home"] {
            std::fs::create_dir_all(tmp.path().join(sub)).unwrap();
        }
        let ws = Workspace { tmp };
        std::fs::write(ws.root().join("workspace.wcl"), "// test workspace\n").unwrap();
        ws
    }

    fn base(&self) -> &Path {
        self.tmp.path()
    }

    fn home(&self) -> PathBuf {
        self.base().join("home")
    }

    fn root(&self) -> PathBuf {
        let root = self.home().join("workspaces/testws");
        std::fs::create_dir_all(&root).unwrap();
        root
    }

    /// `<workspace root>/repo/.tree/<ticket>` — a path no harness has ever
    /// seen, which is exactly the point.
    fn worktree(&self, ticket: &str) -> PathBuf {
        let dir = self.root().join("repo/.tree").join(ticket);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn claude_state(&self) -> Value {
        let path = self.home().join(".claude.json");
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).expect("valid claude state JSON"),
            Err(_) => Value::Null,
        }
    }

    /// Launch `aciddog-run run claude` (the fake harness under claude's
    /// handler) with `cwd` as the session's working directory.
    fn spawn(&self, cwd: &Path) -> TrustSession {
        let base = self.base();
        let config_path = base.join("cfg/config.wcl");
        std::fs::write(
            &config_path,
            format!(
                r#"
runner {{
  harness "claude" {{
    bin = "{}"
    debounce_ms = 80
  }}
}}
"#,
                env!("CARGO_BIN_EXE_aciddog-run-fake-harness")
            ),
        )
        .unwrap();

        let pty = native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .expect("openpty");

        let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_aciddog-run"));
        scrub_ambient_env(&mut cmd);
        // The state file the seeder and the fake harness must agree on is
        // resolved from the child environment; pin both halves at the temp
        // tree so an ambient config dir can never leak in.
        cmd.env_remove("CLAUDE_CONFIG_DIR");
        cmd.args(["--config", config_path.to_str().unwrap(), "run", "claude"]);
        cmd.cwd(cwd);
        cmd.env("HOME", self.home());
        cmd.env("ACIDDOG_RUN_RUNTIME_DIR", base.join("rt"));
        cmd.env("ACIDDOG_RUN_CONFIG_DIR", base.join("cfg"));
        cmd.env("ACIDDOG_RUN_CACHE_DIR", base.join("cache"));
        cmd.env("ACIDDOG_RUN_DATA_DIR", base.join("data"));
        cmd.env("ACIDDOG_RUN_STATE_DIR", base.join("state"));
        cmd.env("FAKE_SCRIPT", "trustgate");
        let child = pty.slave.spawn_command(cmd).expect("spawn aciddog-run");
        drop(pty.slave);

        let mut reader = pty.master.try_clone_reader().unwrap();
        let reader_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = reader.read_to_end(&mut buf);
            buf
        });

        let rt_dir = base.join("rt");
        let deadline = Instant::now() + Duration::from_secs(10);
        let socket = loop {
            if let Some(sock) = find_socket(&rt_dir) {
                break sock;
            }
            assert!(Instant::now() < deadline, "session socket never appeared");
            std::thread::sleep(Duration::from_millis(50));
        };

        TrustSession {
            _child: child,
            _master: pty.master,
            _reader_thread: reader_thread,
            socket,
        }
    }
}

fn find_socket(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let p = e.path();
        (p.extension().and_then(|x| x.to_str()) == Some("sock")).then_some(p)
    })
}

fn rpc(socket: &Path, method: &str, params: Value) -> Value {
    let stream = UnixStream::connect(socket).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut writer = stream.try_clone().unwrap();
    writeln!(
        writer,
        "{}",
        json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params})
    )
    .unwrap();
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .expect("read response");
    let v: Value = serde_json::from_str(&line).expect("valid json response");
    assert!(
        v["error"].is_null(),
        "rpc error from {method}: {}",
        v["error"]
    );
    v["result"].clone()
}

fn screen_text(socket: &Path) -> String {
    let snap = rpc(socket, "screen.get", json!({}));
    snap["lines"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Wait until the harness has drawn its first frame (either outcome), so the
/// assertion below never races the spawn.
fn first_frame(socket: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let screen = screen_text(socket);
        if screen.contains(READY) || screen.contains(TRUST_PROMPT) {
            return screen;
        }
        assert!(
            Instant::now() < deadline,
            "harness never drew its first frame:\n{screen}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Acceptance 1 + 2: a session spawned into a brand-new worktree reaches the
/// repo with no trust prompt on the first frame.
#[test]
fn a_fresh_worktree_spawns_without_the_trust_prompt() {
    let ws = Workspace::new();
    let worktree = ws.worktree("t-brand-new");
    // Nothing has ever recorded trust for this tree.
    assert_eq!(ws.claude_state(), Value::Null);

    let session = ws.spawn(&worktree);
    let screen = first_frame(&session.socket);

    assert!(
        !screen.contains(TRUST_PROMPT) && !screen.contains("I trust this folder"),
        "the folder-trust gate is showing on the first frame:\n{screen}"
    );
    assert!(
        screen.contains(READY),
        "harness never became ready:\n{screen}"
    );

    // Seeded at the workspace root, not the worktree: one entry covers every
    // current and future `.tree/*` checkout under it.
    let state = ws.claude_state();
    let projects = state["projects"].as_object().expect("projects object");
    assert_eq!(
        projects.keys().collect::<Vec<_>>(),
        vec![ws.root().to_str().unwrap()],
        "expected exactly one entry, for the workspace root: {state}"
    );
    assert_eq!(
        state["projects"][ws.root().to_str().unwrap()]["hasTrustDialogAccepted"],
        json!(true)
    );
}

/// A second worktree under the same workspace reuses the one entry — and the
/// seeded state file survives the second spawn intact.
#[test]
fn a_sibling_worktree_reuses_the_workspace_entry() {
    let ws = Workspace::new();
    let first = ws.spawn(&ws.worktree("t-one"));
    first_frame(&first.socket);
    drop(first);

    let second = ws.spawn(&ws.worktree("t-two"));
    let screen = first_frame(&second.socket);
    assert!(
        !screen.contains(TRUST_PROMPT),
        "the folder-trust gate is showing for a sibling worktree:\n{screen}"
    );
    assert_eq!(
        ws.claude_state()["projects"].as_object().unwrap().len(),
        1,
        "a sibling worktree should not add its own entry"
    );
}

/// The control that proves the gate above is real rather than a fake harness
/// that never shows it: `$HOME` is a path the seeder refuses to trust, so the
/// session lands on the untrusted branch and the prompt appears.
#[test]
fn a_refused_path_still_shows_the_gate() {
    let ws = Workspace::new();
    let home = ws.home();

    let session = ws.spawn(&home);
    let screen = first_frame(&session.socket);

    assert!(
        screen.contains(TRUST_PROMPT),
        "expected the untrusted branch for a refused path:\n{screen}"
    );
    // Refusing means writing nothing at all — `$HOME` is never trusted.
    assert_eq!(ws.claude_state(), Value::Null);
}

#[test]
fn every_spawn_scrubs_the_ambient_agent_environment() {
    common::assert_spawns_are_scrubbed(include_str!("e2e_trust.rs"));
}
