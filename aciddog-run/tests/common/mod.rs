//! Shared helpers for the e2e test binaries.

use portable_pty::CommandBuilder;

/// The production scrub list, shared rather than copied: `pty::spawn` removes
/// exactly these keys from every harness command, and a test spawning
/// `aciddog-run` needs the same list one level up. Reached by path because
/// `aciddog-run` is a binary crate with nothing for a test to `use`.
#[path = "../../src/runner/env_keys.rs"]
mod env_keys;

/// Hermeticity knobs on top of [`env_keys::IDENTITY_KEYS`], which a *test*
/// child must not inherit but a legitimate harness may.
///
/// `ACIDDOG_TASK_RUNTIME_DIR` is the daemon-socket fallback, so leaving it in
/// place is what makes an otherwise-scrubbed child reach a *live* daemon; the
/// other three redirect the runner's own home, log and subman binary
/// (`dirs.rs`, `main.rs`, `creds.rs`).
const TEST_ONLY_KEYS: [&str; 4] = [
    "ACIDDOG_TASK_RUNTIME_DIR",
    "ACIDDOG_RUN_HOME_OVERRIDE",
    "ACIDDOG_RUN_LOG",
    "ACIDDOG_RUN_SUBMAN_BIN",
];

/// Every ambient `ACIDDOG_*` variable that must never reach a spawned test
/// session.
///
/// Both spawn builders inherit the parent environment, so a test run from
/// inside an aciddog-run agent session would otherwise hand the child the
/// *outer* session's identity: `ACIDDOG_CHAT_ID` short-circuits activation into
/// a chat-only session with no task identity at all, `ACIDDOG_MAIL_WORKER`
/// turns any session into a drain-then-exit worker, and with a live daemon in
/// reach the child registers over the top of the outer agent's record and
/// subscribes to its mail.
///
/// Helpers that want one of these set it themselves after the scrub.
fn ambient_keys() -> impl Iterator<Item = &'static str> {
    env_keys::IDENTITY_KEYS.into_iter().chain(TEST_ONLY_KEYS)
}

/// The `env_remove` half of a spawn builder. The e2e tests spawn through both
/// `portable_pty::CommandBuilder` (PTY sessions) and `std::process::Command`
/// (the bridge's own headless path, plus the plain CLI invocations), and both
/// need the same scrub — so the key list above stays the single source.
pub trait Spawner {
    fn remove_env(&mut self, key: &str);
}

impl Spawner for CommandBuilder {
    fn remove_env(&mut self, key: &str) {
        self.env_remove(key);
    }
}

impl Spawner for std::process::Command {
    fn remove_env(&mut self, key: &str) {
        self.env_remove(key);
    }
}

/// Give `cmd` an explicit aciddog environment: drop every inherited
/// `ACIDDOG_*` the runner reads, so a test process only ever sees the
/// variables the test itself sets afterwards.
///
/// Must be called *before* the `env(...)` calls, or it clears them again.
/// Deliberately not `env_clear()`: the child still needs `PATH`, `HOME` and
/// `TERM` from the ambient environment.
pub fn scrub_ambient_env(cmd: &mut impl Spawner) {
    for key in ambient_keys() {
        cmd.remove_env(key);
    }
}

/// Assert every `aciddog-run` spawn in an e2e source scrubs before it runs.
///
/// A source-level check because the leak is per-*call-site*, and most of them
/// are built inline in the test bodies: there is no seam to plant a fake
/// ambient environment on ten of them, and a spawn that forgets the scrub does
/// not fail any assertion — it quietly talks to whatever real daemon the
/// inherited `ACIDDOG_TASK_SOCKET` points at. That the scrub *works* is proved
/// behaviourally by `e2e_taskbridge::ambient_agent_environment_never_reaches_the_session`;
/// this proves it is applied everywhere.
///
/// A site counts as scrubbed when `scrub_ambient_env` appears between the
/// builder and the call that runs it.
pub fn assert_spawns_are_scrubbed(source: &str) {
    const SPAWN: &str = "Command::new(env!(\"CARGO_BIN_EXE_aciddog-run\"))";
    const RUNS: [&str; 4] = ["spawn_command(", ".output()", ".spawn()", ".status()"];
    let lines: Vec<&str> = source.lines().collect();
    let unscrubbed: Vec<String> = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.contains(SPAWN))
        .filter(|(index, _)| {
            !lines[index + 1..]
                .iter()
                .take_while(|line| {
                    !line.contains(SPAWN) && !RUNS.iter().any(|run| line.contains(run))
                })
                .any(|line| line.contains("scrub_ambient_env("))
        })
        .map(|(index, line)| format!("  line {}: {}", index + 1, line.trim()))
        .collect();
    assert!(
        unscrubbed.is_empty(),
        "these spawns inherit the ambient agent environment — call \
         scrub_ambient_env(&mut cmd) before running them:\n{}",
        unscrubbed.join("\n")
    );
}
