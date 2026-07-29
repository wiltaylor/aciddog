//! Shared helpers for the e2e test binaries.

use portable_pty::CommandBuilder;

/// Ambient `ACIDDOG_*` variables that must never reach a spawned test session.
///
/// Both spawn builders inherit the parent environment, so a test run from
/// inside an aciddog-run agent session would otherwise hand the child the
/// *outer* session's identity: `ACIDDOG_TASK_AGENT` makes
/// `taskbridge::activation` resolve an `env_id` and register by `id` instead of
/// `name`, and `ACIDDOG_CHAT_ID` short-circuits activation into a chat-only
/// session with no task identity at all. `ACIDDOG_TASK_SOCKET` is what makes
/// the rest reach a *live* daemon: with it inherited, a test child registers
/// over the top of the outer agent's record and subscribes to its mail.
///
/// The rest are the remaining identity, routing and hermeticity knobs
/// `aciddog-run` reads (`taskbridge.rs`, `runner/mod.rs`, `chatlog.rs`,
/// `dirs.rs`, `main.rs`, `creds.rs`). Helpers that want one of these set it
/// themselves after the scrub.
const AMBIENT_KEYS: [&str; 13] = [
    "ACIDDOG_TASK_AGENT",
    "ACIDDOG_TASK_TASK",
    "ACIDDOG_TASK_SOCKET",
    "ACIDDOG_TASK_WORKSPACE",
    "ACIDDOG_TASK_RUNTIME_DIR",
    "ACIDDOG_MAIL_WORKER",
    "ACIDDOG_CHAT_AGENT",
    "ACIDDOG_CHAT_ID",
    "ACIDDOG_CHAT_LOG_DIR",
    "ACIDDOG_PINNED_AGENT",
    "ACIDDOG_RUN_HOME_OVERRIDE",
    "ACIDDOG_RUN_LOG",
    "ACIDDOG_RUN_SUBMAN_BIN",
];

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
    for key in AMBIENT_KEYS {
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
