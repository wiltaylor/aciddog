//! The seam's test adapter (#17): a [`PtyHost`] that records what the store
//! asked for and hands back an inert session, forking nothing.
//!
//! Two things follow from that, and both are the point of the ticket:
//!
//! - **A store test cannot leak a process.** Every `Sessions` test used to
//!   fork a real PTY, and one `agent:` pane pointed at a bare `aciddog-run`
//!   daemonised a real `claude` that outlived the test binary and was reaped
//!   by nothing (t-baa63c101d9f). The mitigation was a naming convention in
//!   the fixtures, policed by a test in `config.rs` that grepped this
//!   module's neighbour's source text. With the fake there is no fork to
//!   point anywhere, so the fixtures can name the real binaries and the grep
//!   is gone.
//! - **What the store decided becomes assertable.** The program, argv, cwd,
//!   DISPLAY and git-credential env a pane gets are store logic, and before
//!   the seam the only observable was the `Pane` struct that came back — a
//!   test could not tell a pane that spawned `aciddog-run run claude` from
//!   one that spawned nothing at all.
//!
//! Test-only on purpose: the shipped binary has no way to build a pane with
//! no process behind it.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Mutex;

use super::pty::{PtyHost, PtySession, PtySpawn};

/// Synthetic child pids start here and only ever increase. They key nothing
/// but the agent monitor's socket path, and nothing signals them.
const FIRST_FAKE_PID: u32 = 900_001;

/// One recorded spawn request, owned: [`PtySpawn`] borrows the caller's
/// buffers, which are gone by the time a test asserts on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpawnRecord {
    pub pane_id: String,
    pub workspace_id: String,
    pub display: Option<u32>,
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    pub chat_log_dir: Option<PathBuf>,
    pub env: Vec<(String, String)>,
    pub scrollback: usize,
}

impl SpawnRecord {
    /// The spawned command as `program` + argv, the shape assertions read
    /// most naturally.
    pub fn command(&self) -> Vec<&str> {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect()
    }
}

#[derive(Default)]
pub struct FakePtyHost {
    spawns: Mutex<Vec<SpawnRecord>>,
    /// Arms one refusal. The store's spawn-failure path (a workspace whose
    /// seed terminal dies, an `open_pane` that reports `SessionError::Spawn`)
    /// is otherwise reachable only by breaking the real host on purpose.
    fail_next: Mutex<Option<String>>,
    next_pid: AtomicU32,
}

impl FakePtyHost {
    /// Every spawn the store has asked for, in order.
    pub fn spawns(&self) -> Vec<SpawnRecord> {
        self.spawns.lock().unwrap().clone()
    }

    /// The most recent spawn — what the call under test just did.
    pub fn last(&self) -> SpawnRecord {
        self.spawns
            .lock()
            .unwrap()
            .last()
            .cloned()
            .expect("the store spawned nothing")
    }

    /// Make the next spawn fail. Recorded like any other request: what the
    /// store *tried* to run is exactly what a refusal test wants to see.
    pub fn fail_next(&self, reason: &str) {
        *self.fail_next.lock().unwrap() = Some(reason.to_string());
    }
}

impl PtyHost for FakePtyHost {
    fn spawn(&self, req: PtySpawn<'_>) -> anyhow::Result<PtySession> {
        let pane_id = req.pane_id.clone();
        self.spawns.lock().unwrap().push(SpawnRecord {
            pane_id: req.pane_id,
            workspace_id: req.workspace_id.to_string(),
            display: req.display,
            program: req.program.to_string(),
            args: req.args.to_vec(),
            cwd: req.cwd.to_path_buf(),
            chat_log_dir: req.chat_log_dir.map(Path::to_path_buf),
            env: req.extra_env.to_vec(),
            scrollback: req.scrollback,
        });
        if let Some(reason) = self.fail_next.lock().unwrap().take() {
            anyhow::bail!("{reason}");
        }
        let pid = FIRST_FAKE_PID
            + self
                .next_pid
                .fetch_add(1, Ordering::Relaxed)
                .min(u32::MAX - FIRST_FAKE_PID);
        Ok(PtySession::inert(
            pane_id,
            req.scrollback,
            Some(pid),
            req.exit_tx,
        ))
    }
}
