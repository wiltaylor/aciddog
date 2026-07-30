//! End-to-end cover for the first-frame folder-trust gate: spawn a session
//! into a never-before-seen worktree and assert via `screen.get` that the
//! trust prompt is not showing.
//!
//! The harness binary is the scriptable fake, configured under the name of the
//! harness under test (`claude` / `codex`) so the real handler and the real
//! launch path run. Its `trustgate` / `codextrustgate` commands re-enact each
//! gate: they read the same state file the real harness does and show the same
//! selector unless that harness would consider the cwd trusted. That keeps the
//! test hermetic — no harness install, no network, no tokens — while still
//! exercising the seeding end to end.
//!
//! The two harnesses differ in a way the assertions must respect: claude
//! inherits trust downwards, so one workspace-root entry covers every
//! worktree, while codex honours only the cwd or its git root and therefore
//! needs its own entry per worktree.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use serde_json::{Value, json};

mod common;
use common::scrub_ambient_env;

const TRUST_PROMPT: &str = "Quick safety check";
const CODEX_TRUST_PROMPT: &str = "Do you trust the contents of this directory";
const READY: &str = "TRUST OK";

struct TrustSession {
    child: Box<dyn portable_pty::Child + Send + Sync>,
    _master: Box<dyn portable_pty::MasterPty + Send>,
    _reader_thread: std::thread::JoinHandle<Vec<u8>>,
    socket: PathBuf,
}

impl Drop for TrustSession {
    /// `drop(session)` is how these tests end a session, so make it actually
    /// end one: an orphaned session would keep answering `screen.get` on a
    /// socket a later spawn might latch onto.
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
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
    /// seen, which is exactly the point. The `.git` *file* mirrors what `git
    /// worktree add` leaves there, and is what makes the worktree its own git
    /// top-level (the only ancestor besides the cwd that codex honours).
    fn worktree(&self, ticket: &str) -> PathBuf {
        let dir = self.root().join("repo/.tree").join(ticket);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(".git"), "gitdir: /elsewhere\n").unwrap();
        dir
    }

    fn claude_state(&self) -> Value {
        let path = self.home().join(".claude.json");
        match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).expect("valid claude state JSON"),
            Err(_) => Value::Null,
        }
    }

    /// Codex's config as JSON, or Null when the seeder wrote nothing at all.
    fn codex_config(&self) -> Value {
        let path = self.home().join(".codex/config.toml");
        match std::fs::read_to_string(&path) {
            Ok(text) => aciddog_merge::parse_to_value(aciddog_merge::Fmt::Toml, &text)
                .expect("valid codex TOML"),
            Err(_) => Value::Null,
        }
    }

    /// The `[projects]` keys codex's config carries, sorted.
    fn codex_projects(&self) -> Vec<String> {
        let config = self.codex_config();
        let mut keys: Vec<String> = config["projects"]
            .as_object()
            .map(|projects| projects.keys().cloned().collect())
            .unwrap_or_default();
        keys.sort();
        keys
    }

    /// Launch `aciddog-run run claude` (the fake harness under claude's
    /// handler) with `cwd` as the session's working directory.
    fn spawn(&self, cwd: &Path) -> TrustSession {
        self.spawn_harness("claude", Some("trustgate"), cwd)
    }

    /// The same for codex, whose gate the fake re-enacts with codex's own
    /// exact-path rule.
    fn spawn_codex(&self, cwd: &Path) -> TrustSession {
        self.spawn_harness("codex", Some("codextrustgate"), cwd)
    }

    fn spawn_harness(&self, harness: &str, script: Option<&str>, cwd: &Path) -> TrustSession {
        let base = self.base();
        let config_path = base.join("cfg/config.wcl");
        std::fs::write(
            &config_path,
            format!(
                r#"
runner {{
  harness "{harness}" {{
    bin = "{}"
    debounce_ms = 80
  }}
}}
"#,
                env!("CARGO_BIN_EXE_aciddog-run-fake-harness")
            ),
        )
        .unwrap();

        // Whatever is already there belongs to an earlier session in this
        // workspace, so the wait below can tell *this* spawn's socket apart
        // from one a previous session left behind.
        let rt_dir = base.join("rt");
        let existing = sockets(&rt_dir);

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
        cmd.env_remove("CODEX_HOME");
        cmd.args(["--config", config_path.to_str().unwrap(), "run", harness]);
        cmd.cwd(cwd);
        cmd.env("HOME", self.home());
        cmd.env("ACIDDOG_RUN_RUNTIME_DIR", base.join("rt"));
        cmd.env("ACIDDOG_RUN_CONFIG_DIR", base.join("cfg"));
        cmd.env("ACIDDOG_RUN_CACHE_DIR", base.join("cache"));
        cmd.env("ACIDDOG_RUN_DATA_DIR", base.join("data"));
        cmd.env("ACIDDOG_RUN_STATE_DIR", base.join("state"));
        if let Some(script) = script {
            cmd.env("FAKE_SCRIPT", script);
        } else {
            cmd.env_remove("FAKE_SCRIPT");
        }
        let child = pty.slave.spawn_command(cmd).expect("spawn aciddog-run");
        drop(pty.slave);

        let mut reader = pty.master.try_clone_reader().unwrap();
        let reader_thread = std::thread::spawn(move || {
            let mut buf = Vec::new();
            let _ = reader.read_to_end(&mut buf);
            buf
        });

        let deadline = Instant::now() + Duration::from_secs(10);
        let socket = loop {
            if let Some(sock) = sockets(&rt_dir)
                .into_iter()
                .find(|sock| !existing.contains(sock))
            {
                break sock;
            }
            assert!(Instant::now() < deadline, "session socket never appeared");
            std::thread::sleep(Duration::from_millis(50));
        };

        TrustSession {
            child,
            _master: pty.master,
            _reader_thread: reader_thread,
            socket,
        }
    }
}

/// Every session socket currently in the runtime dir.
fn sockets(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("sock"))
        .collect()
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

/// Wait until the harness has drawn its first frame (any outcome), so the
/// assertion below never races the spawn.
fn first_frame(socket: &Path) -> String {
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let screen = screen_text(socket);
        if screen.contains(READY)
            || screen.contains(TRUST_PROMPT)
            || screen.contains(CODEX_TRUST_PROMPT)
        {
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

/// Acceptance 1: the same for codex, whose entry has to name the worktree
/// itself — codex inherits trust from no ancestor but its git root.
#[test]
fn a_fresh_codex_worktree_spawns_without_the_trust_prompt() {
    let ws = Workspace::new();
    let worktree = ws.worktree("t-brand-new");
    assert_eq!(ws.codex_config(), Value::Null);

    let session = ws.spawn_codex(&worktree);
    let screen = first_frame(&session.socket);

    assert!(
        !screen.contains(CODEX_TRUST_PROMPT) && !screen.contains("Yes, continue"),
        "the folder-trust gate is showing on the first frame:\n{screen}"
    );
    assert!(
        screen.contains(READY),
        "harness never became ready:\n{screen}"
    );

    // The worktree itself, not the workspace root: an ancestor entry is a
    // silent no-op for codex, which the fake harness's exact-path rule
    // reproduces.
    assert_eq!(
        ws.codex_projects(),
        vec![worktree.to_str().unwrap().to_string()],
        "expected exactly one entry, for the worktree: {}",
        ws.codex_config()
    );
    assert_eq!(
        ws.codex_config()["projects"][worktree.to_str().unwrap()]["trust_level"],
        json!("trusted")
    );
}

/// The counterpart of `a_sibling_worktree_reuses_the_workspace_entry`, and
/// deliberately the *opposite* assertion: codex does not inherit trust, so a
/// second worktree must get its own entry rather than reuse the first's.
#[test]
fn a_codex_sibling_worktree_gets_its_own_entry() {
    let ws = Workspace::new();
    let first = ws.worktree("t-one");
    let second = ws.worktree("t-two");

    let one = ws.spawn_codex(&first);
    first_frame(&one.socket);
    drop(one);

    let two = ws.spawn_codex(&second);
    let screen = first_frame(&two.socket);
    assert!(
        !screen.contains(CODEX_TRUST_PROMPT),
        "the folder-trust gate is showing for a sibling worktree:\n{screen}"
    );
    let mut expected = vec![
        first.to_str().unwrap().to_string(),
        second.to_str().unwrap().to_string(),
    ];
    expected.sort();
    assert_eq!(
        ws.codex_projects(),
        expected,
        "each codex worktree needs its own entry: {}",
        ws.codex_config()
    );
}

/// The control that proves the codex gate above is real: `$HOME` is a path the
/// seeder refuses to trust, so the session lands on the untrusted branch.
#[test]
fn a_refused_path_still_shows_the_codex_gate() {
    let ws = Workspace::new();
    let home = ws.home();

    let session = ws.spawn_codex(&home);
    let screen = first_frame(&session.socket);

    assert!(
        screen.contains(CODEX_TRUST_PROMPT),
        "expected the untrusted branch for a refused path:\n{screen}"
    );
    // Refusing means writing nothing at all — `$HOME` is never trusted.
    assert_eq!(ws.codex_config(), Value::Null);
}

/// The hook-trust gate cannot be pre-seeded (its persisted key embeds the
/// session's own hooks.json path), so the codex handler defaults the flag that
/// suppresses it. Without this, `aciddog-run integrate codex` would quietly
/// reintroduce a first-frame wedge that the folder seed does not cover.
#[test]
fn the_codex_handler_defaults_both_bypass_flags() {
    let ws = Workspace::new();
    // No FAKE_SCRIPT, so the fake harness's banner (which echoes its argv)
    // stays on screen.
    let session = ws.spawn_harness("codex", None, &ws.worktree("t-args"));

    let deadline = Instant::now() + Duration::from_secs(15);
    let screen = loop {
        let screen = screen_text(&session.socket);
        if screen.contains("ARGS:") {
            break screen;
        }
        assert!(Instant::now() < deadline, "argv never appeared:\n{screen}");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert!(
        screen.contains("--dangerously-bypass-hook-trust"),
        "the hook-trust gate is not suppressed:\n{screen}"
    );
    // Prefix only: the ARGS row runs past the 80-column test screen, so the
    // second flag is cut short on the visible frame.
    assert!(
        screen.contains("--dangerously-bypass-approvals"),
        "the pre-existing approvals bypass was displaced:\n{screen}"
    );
}

#[test]
fn every_spawn_scrubs_the_ambient_agent_environment() {
    common::assert_spawns_are_scrubbed(include_str!("e2e_trust.rs"));
}
