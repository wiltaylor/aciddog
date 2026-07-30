//! One PTY-hosted shell per terminal pane. Output fans out to any number of
//! attached WebSocket clients through a broadcast channel, with a byte ring
//! buffer replayed on attach so a (re)connecting browser gets recent history.
//!
//! [`PtyHost`] is the seam the session store spawns through (#17). Everything
//! above it — which program, which argv, which cwd and env a pane gets — is
//! store logic and wants exercising without forking anything; everything below
//! it is the part that only a real child process can prove (the reader
//! thread's ring + broadcast under one lock, the wait thread's reaping, the
//! child's inherited env). So the store holds a host, tests substitute one,
//! and the tests that exist *for* the fork keep the real one.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use bytes::Bytes;
use portable_pty::{native_pty_system, ChildKiller, CommandBuilder, MasterPty, PtySize};
use tokio::sync::{broadcast, mpsc, watch};

pub const DEFAULT_COLS: u16 = 120;
pub const DEFAULT_ROWS: u16 = 40;
pub const MIN_COLS: u16 = 20;
pub const MAX_COLS: u16 = 500;
pub const MIN_ROWS: u16 = 5;
pub const MAX_ROWS: u16 = 200;
/// Bounded fan-out: a slow client lags (and reconnects for a clean replay)
/// rather than ever stalling the PTY reader.
const OUTPUT_CHANNEL_CAP: usize = 512;

/// Everything a pane needs spawning: the store's whole decision about what a
/// terminal pane *is*. A struct rather than ten positional arguments because
/// it is what crosses the seam — the fake host records it verbatim, so the
/// program, argv, cwd and env the store chose become assertable without a
/// fork ever happening.
pub struct PtySpawn<'a> {
    pub pane_id: String,
    pub workspace_id: &'a str,
    pub display: Option<u32>,
    pub program: &'a str,
    pub args: &'a [String],
    pub cwd: &'a Path,
    pub chat_log_dir: Option<&'a Path>,
    pub extra_env: &'a [(String, String)],
    pub scrollback: usize,
    pub exit_tx: mpsc::UnboundedSender<String>,
}

/// The seam under the PTY host (#17). `Sessions` holds one of these instead
/// of calling [`PtySession::spawn`] itself, so the store's pane paths — open,
/// close, move, exit, re-validate — can run with nothing forked.
///
/// **Two adapters, and there is deliberately no room for a third**:
/// [`SystemPtyHost`] is production, and `sessions::fakepty::FakePtyHost`
/// (test-only) records requests and hands back an inert session. The fake is
/// also what retired the *convention* that used to stand in for this type —
/// test fixtures naming `/bin/true` so a stray `agent:` pane could not
/// daemonise a real `claude` that outlives the test binary (t-baa63c101d9f).
/// That convention needed a source-text grep to police it; a seam does not,
/// because a fixture cannot forget to route through one.
pub trait PtyHost: Send + Sync {
    fn spawn(&self, req: PtySpawn<'_>) -> anyhow::Result<PtySession>;
}

/// The production adapter: one real forked child on a real PTY per pane.
pub struct SystemPtyHost;

impl PtyHost for SystemPtyHost {
    fn spawn(&self, req: PtySpawn<'_>) -> anyhow::Result<PtySession> {
        PtySession::spawn(
            req.pane_id,
            req.workspace_id,
            req.display,
            req.program,
            req.args,
            req.cwd,
            req.chat_log_dir,
            req.extra_env,
            req.scrollback,
            req.exit_tx,
        )
    }
}

pub struct PtySession {
    backend: Backend,
    /// Ring of recent output. The reader thread appends and broadcasts under
    /// this lock, and `attach` snapshots + subscribes under it — which is what
    /// makes the replay gap- and duplicate-free.
    ring: Arc<Mutex<Ring>>,
    out_tx: broadcast::Sender<Bytes>,
    /// Attached clients' reported sizes; PTY size = min across them.
    clients: Mutex<HashMap<u64, (u16, u16)>>,
    size: Mutex<(u16, u16)>,
    next_client: AtomicU64,
    exited_rx: watch::Receiver<bool>,
    /// OS pid of the spawned child (agent panes use it to locate the
    /// aciddog-run status socket, which is keyed by the runner's pid).
    child_pid: Option<u32>,
}

/// What a session's writes, kills and resizes actually reach. The fan-out
/// half above (ring, broadcast, client sizes, exit watch) is identical either
/// way, so only the child-owning half varies — and the inert half is
/// `#[cfg(test)]`, so the shipped binary contains no way to build a pane that
/// hosts no process.
enum Backend {
    Pty(RealPty),
    #[cfg(test)]
    Inert(InertPty),
}

struct RealPty {
    master: Mutex<Box<dyn MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
}

/// A pane with no child behind it: input is recorded rather than written, and
/// `kill` stands in for the wait thread by reporting the exit itself, so the
/// store's close/reap paths run exactly as they do in production.
#[cfg(test)]
struct InertPty {
    pane_id: String,
    input: Mutex<Vec<u8>>,
    exited_tx: watch::Sender<bool>,
    exit_tx: mpsc::UnboundedSender<String>,
}

struct Ring {
    buf: VecDeque<u8>,
    cap: usize,
}

impl Ring {
    fn new(cap: usize) -> Ring {
        Ring {
            buf: VecDeque::new(),
            cap: cap.max(1024),
        }
    }

    fn push(&mut self, data: &[u8]) {
        if data.len() >= self.cap {
            self.buf.clear();
            self.buf.extend(&data[data.len() - self.cap..]);
            return;
        }
        let overflow = (self.buf.len() + data.len()).saturating_sub(self.cap);
        self.buf.drain(..overflow);
        self.buf.extend(data);
    }

    fn snapshot(&self) -> Vec<u8> {
        self.buf.iter().copied().collect()
    }
}

impl PtySession {
    /// Spawn `program args…` (a shell, or `aciddog-run run <harness>` for
    /// agent panes) on a fresh PTY. The child inherits the bridge's env plus
    /// TERM, HERDR_WORKSPACE_ID and DISPLAY (`:N`, the workspace's isolated X
    /// display) — agent panes exec the harness directly, so DISPLAY must be
    /// set here; for shells the container bashrc re-exports the same value
    /// via `webui display` (which also ensures the desktop is up).
    /// `extra_env` carries workspace-scoped pairs the caller built — today
    /// the git credential env for the workspace's repos
    /// (`Sessions::workspace_git_env`), so the session's own git commands
    /// authenticate.
    #[allow(clippy::too_many_arguments)]
    pub fn spawn(
        pane_id: String,
        workspace_id: &str,
        display: Option<u32>,
        program: &str,
        args: &[String],
        cwd: &Path,
        chat_log_dir: Option<&Path>,
        extra_env: &[(String, String)],
        scrollback: usize,
        exit_tx: mpsc::UnboundedSender<String>,
    ) -> anyhow::Result<PtySession> {
        let pair = native_pty_system().openpty(PtySize {
            rows: DEFAULT_ROWS,
            cols: DEFAULT_COLS,
            pixel_width: 0,
            pixel_height: 0,
        })?;

        let mut cmd = CommandBuilder::new(program);
        cmd.args(args);
        cmd.cwd(cwd);
        cmd.env("TERM", "xterm-256color");
        cmd.env("HERDR_WORKSPACE_ID", workspace_id);
        if let Some(n) = display {
            cmd.env("DISPLAY", format!(":{n}"));
        }
        if let Some(dir) = chat_log_dir {
            cmd.env("ACIDDOG_CHAT_LOG_DIR", dir);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        // The child reads (inherited ∪ applied), and a GIT_CONFIG_COUNT naming
        // a pair that is not there costs it *every* git command — so the set is
        // checked here, where it is finally known (t-51e53d5a3f64).
        crate::gitcred::guard_pty_env(
            &mut cmd,
            &format!("pane {pane_id} (workspace {workspace_id})"),
            extra_env,
        );
        // Harness CLIs install into ~/.local/bin (the persistent volume), but
        // the bridge's own PATH under supervisord is the minimal system one.
        // Interactive shells fix PATH up in their profile; agent panes exec
        // the harness directly (aciddog-run → claude etc.), so fix it here.
        if let Ok(home) = std::env::var("HOME") {
            let local_bin = format!("{home}/.local/bin");
            let path = std::env::var("PATH").unwrap_or_default();
            if !path.split(':').any(|d| d == local_bin) {
                cmd.env("PATH", format!("{local_bin}:{path}"));
            }
        }

        let mut child = pair.slave.spawn_command(cmd)?;
        drop(pair.slave); // the parent must not hold the slave side

        let child_pid = child.process_id();
        let killer = child.clone_killer();
        let writer = pair.master.take_writer()?;
        let mut reader = pair.master.try_clone_reader()?;

        let ring = Arc::new(Mutex::new(Ring::new(scrollback)));
        let (out_tx, _) = broadcast::channel(OUTPUT_CHANNEL_CAP);
        let (exited_tx, exited_rx) = watch::channel(false);

        // Reader: blocking PTY reads on a plain thread (portable-pty readers
        // are not async). Append + broadcast under one lock (see `ring` doc).
        {
            let ring = ring.clone();
            let out_tx = out_tx.clone();
            std::thread::spawn(move || {
                let mut buf = [0u8; 8192];
                loop {
                    match reader.read(&mut buf) {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut ring = ring.lock().unwrap();
                            ring.push(&buf[..n]);
                            // No receivers is fine — the ring still records.
                            let _ = out_tx.send(Bytes::copy_from_slice(&buf[..n]));
                        }
                    }
                }
            });
        }

        // Waiter: reaps the child (no zombies) however it dies — shell exit,
        // explicit kill(), or SIGHUP from the master dropping — then reports.
        std::thread::spawn(move || {
            let _ = child.wait();
            let _ = exited_tx.send(true);
            let _ = exit_tx.send(pane_id);
        });

        Ok(PtySession {
            backend: Backend::Pty(RealPty {
                master: Mutex::new(pair.master),
                writer: Mutex::new(writer),
                killer: Mutex::new(killer),
            }),
            ring,
            out_tx,
            clients: Mutex::new(HashMap::new()),
            size: Mutex::new((DEFAULT_COLS, DEFAULT_ROWS)),
            next_client: AtomicU64::new(1),
            exited_rx,
            child_pid,
        })
    }

    /// A session with no child process, for the seam's fake host. Same
    /// fan-out machinery (so `attach`, `detach` and `client_resize` behave),
    /// no fork: `write_input` records, `kill` reports the exit the wait
    /// thread would have. `child_pid` is synthetic — the store only ever
    /// passes it to the agent monitor as a socket-path key, and nothing
    /// signals it.
    #[cfg(test)]
    pub fn inert(
        pane_id: String,
        scrollback: usize,
        child_pid: Option<u32>,
        exit_tx: mpsc::UnboundedSender<String>,
    ) -> PtySession {
        let (out_tx, _) = broadcast::channel(OUTPUT_CHANNEL_CAP);
        let (exited_tx, exited_rx) = watch::channel(false);
        PtySession {
            backend: Backend::Inert(InertPty {
                pane_id,
                input: Mutex::new(Vec::new()),
                exited_tx,
                exit_tx,
            }),
            ring: Arc::new(Mutex::new(Ring::new(scrollback))),
            out_tx,
            clients: Mutex::new(HashMap::new()),
            size: Mutex::new((DEFAULT_COLS, DEFAULT_ROWS)),
            next_client: AtomicU64::new(1),
            exited_rx,
            child_pid,
        }
    }

    /// Everything written to an inert session, in order (the fake host's
    /// half of `write_to_pane`). Panics on a real PTY rather than answering
    /// "nothing was written", which would read as a passing assertion.
    #[cfg(test)]
    pub fn recorded_input(&self) -> Vec<u8> {
        match &self.backend {
            Backend::Pty(_) => panic!("this pane hosts a real PTY; its input went to the child"),
            Backend::Inert(inert) => inert.input.lock().unwrap().clone(),
        }
    }

    /// OS pid of the spawned child, when the platform reports one.
    pub fn child_pid(&self) -> Option<u32> {
        self.child_pid
    }

    /// Atomically snapshot the scrollback and subscribe to live output, and
    /// register the client for size negotiation (it reports a size with its
    /// first resize control frame).
    pub fn attach(&self) -> (Vec<u8>, broadcast::Receiver<Bytes>, u64) {
        let client_id = self.next_client.fetch_add(1, Ordering::Relaxed);
        let ring = self.ring.lock().unwrap();
        let rx = self.out_tx.subscribe();
        let snapshot = ring.snapshot();
        drop(ring);
        (snapshot, rx, client_id)
    }

    pub fn detach(&self, client_id: u64) {
        self.clients.lock().unwrap().remove(&client_id);
        self.apply_size();
    }

    pub fn client_resize(&self, client_id: u64, cols: u16, rows: u16) {
        if !(MIN_COLS..=MAX_COLS).contains(&cols) || !(MIN_ROWS..=MAX_ROWS).contains(&rows) {
            return;
        }
        self.clients.lock().unwrap().insert(client_id, (cols, rows));
        self.apply_size();
    }

    /// PTY size = min cols × min rows across attached clients (every client's
    /// grid cell must fit the whole terminal). No sized clients → keep the
    /// last size, so output doesn't reflow when the last browser detaches.
    fn apply_size(&self) {
        let clients = self.clients.lock().unwrap();
        let Some(cols) = clients.values().map(|s| s.0).min() else {
            return;
        };
        let rows = clients.values().map(|s| s.1).min().unwrap_or(DEFAULT_ROWS);
        drop(clients);

        let mut cur = self.size.lock().unwrap();
        if *cur == (cols, rows) {
            return;
        }
        *cur = (cols, rows);
        drop(cur);

        match &self.backend {
            Backend::Pty(real) => {
                if let Ok(master) = real.master.lock() {
                    let _ = master.resize(PtySize {
                        rows,
                        cols,
                        pixel_width: 0,
                        pixel_height: 0,
                    });
                }
            }
            // No tty to retune; the negotiated size above is still recorded.
            #[cfg(test)]
            Backend::Inert(_) => {}
        }
    }

    pub fn write_input(&self, data: &[u8]) -> std::io::Result<()> {
        match &self.backend {
            Backend::Pty(real) => {
                let mut w = real.writer.lock().unwrap();
                w.write_all(data)?;
                w.flush()
            }
            #[cfg(test)]
            Backend::Inert(inert) => {
                inert.input.lock().unwrap().extend_from_slice(data);
                Ok(())
            }
        }
    }

    /// Terminate the child. The wait thread reaps it and reports the exit.
    pub fn kill(&self) {
        match &self.backend {
            Backend::Pty(real) => {
                let _ = real.killer.lock().unwrap().kill();
            }
            // Nothing to signal, so this *is* the wait thread: flip the watch
            // and report the exit once, so the reaper path is the same one
            // production takes (a second kill must not report twice —
            // `handle_pane_exit` tolerates it, the exit channel needn't).
            #[cfg(test)]
            Backend::Inert(inert) => {
                if !*inert.exited_tx.borrow() {
                    let _ = inert.exited_tx.send(true);
                    let _ = inert.exit_tx.send(inert.pane_id.clone());
                }
            }
        }
    }

    /// Watch that flips to true when the child has exited.
    pub fn exited(&self) -> watch::Receiver<bool> {
        self.exited_rx.clone()
    }
}

#[cfg(test)]
mod tests {
    use aciddog_common::gitconfig;

    use super::*;

    #[test]
    fn ring_trims_from_the_front() {
        let mut r = Ring::new(1024);
        r.push(&[1u8; 1000]);
        r.push(&[2u8; 100]);
        let snap = r.snapshot();
        assert_eq!(snap.len(), 1024);
        assert_eq!(&snap[snap.len() - 100..], &[2u8; 100]);
        assert_eq!(snap[0], 1);
    }

    #[test]
    fn ring_handles_oversized_chunks() {
        let mut r = Ring::new(1024);
        let big: Vec<u8> = (0..4000u32).map(|i| (i % 251) as u8).collect();
        r.push(&big);
        assert_eq!(r.snapshot(), &big[4000 - 1024..]);
    }

    #[tokio::test]
    async fn pty_streams_output_and_reports_exit() {
        let (exit_tx, mut exit_rx) = mpsc::unbounded_channel();
        let session = PtySession::spawn(
            "p-test".into(),
            "ws-test",
            None,
            "/bin/sh",
            &[],
            Path::new("/"),
            None,
            &[],
            64 * 1024,
            exit_tx,
        )
        .expect("spawn sh");
        assert!(session.child_pid().is_some());

        let (_snap, mut rx, client) = session.attach();
        session
            .write_input(b"printf aciddog_marker; exit\n")
            .unwrap();

        let mut seen = Vec::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while !String::from_utf8_lossy(&seen).contains("aciddog_marker") {
            let chunk = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("timed out waiting for output");
            match chunk {
                Ok(b) => seen.extend_from_slice(&b),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
        assert!(String::from_utf8_lossy(&seen).contains("aciddog_marker"));

        let exited = tokio::time::timeout(std::time::Duration::from_secs(10), exit_rx.recv())
            .await
            .expect("timed out waiting for exit");
        assert_eq!(exited.as_deref(), Some("p-test"));

        // Late attach still sees the output via the ring snapshot.
        let (snap, _rx, _c) = session.attach();
        assert!(String::from_utf8_lossy(&snap).contains("aciddog_marker"));
        session.detach(client);
    }

    /// A pane whose effective env would carry a `GIT_CONFIG_COUNT` naming
    /// pairs that are not there gets the repaired set instead — the reported
    /// session could run no git command at all, not even `git status`
    /// (t-51e53d5a3f64). The child writes what it actually got to disk, and the
    /// assertion is the invariant rather than a number: the contiguous prefix
    /// depends on the env this test itself runs under.
    #[tokio::test]
    async fn pty_repairs_a_truncated_git_config_set() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().display().to_string();
        let (exit_tx, mut exit_rx) = mpsc::unbounded_channel();
        // Over-count with no pairs of its own: fatal to git as it stands.
        let git_env = [("GIT_CONFIG_COUNT".to_string(), "20".to_string())];
        let session = PtySession::spawn(
            "p-git".into(),
            "ws-git",
            None,
            "/bin/sh",
            &[
                "-c".to_string(),
                format!(
                    "cd '{root}'; env | grep '^GIT_CONFIG_' > env.txt; git init -q repo; git -C repo rev-parse --git-dir > git.txt 2>&1"
                ),
            ],
            Path::new("/"),
            None,
            &git_env,
            64 * 1024,
            exit_tx,
        )
        .expect("spawn sh");

        let exited = tokio::time::timeout(std::time::Duration::from_secs(20), exit_rx.recv())
            .await
            .expect("timed out waiting for exit");
        assert_eq!(exited.as_deref(), Some("p-git"));
        drop(session);

        let dumped = std::fs::read_to_string(dir.path().join("env.txt")).unwrap_or_default();
        let effective = gitconfig::protocol_vars(
            dumped
                .lines()
                .filter_map(|line| line.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string())),
        );
        assert_ne!(
            effective.get(gitconfig::COUNT).map(String::as_str),
            Some("20"),
            "the declared count survived: {effective:?}"
        );
        assert_eq!(
            gitconfig::inspect(&effective),
            None,
            "the pane's set still needs repairing: {effective:?}"
        );
        let out = std::fs::read_to_string(dir.path().join("git.txt")).unwrap_or_default();
        assert!(out.contains(".git"), "git failed in the pane: {out}");
    }

    #[tokio::test]
    async fn pty_exports_the_workspace_display() {
        let (exit_tx, _exit_rx) = mpsc::unbounded_channel();
        let session = PtySession::spawn(
            "p-disp".into(),
            "ws-disp",
            Some(7),
            "/bin/sh",
            &[],
            Path::new("/"),
            None,
            &[],
            64 * 1024,
            exit_tx,
        )
        .expect("spawn sh");

        let (_snap, mut rx, _client) = session.attach();
        session
            .write_input(b"printf 'disp=[%s]' \"$DISPLAY\"; exit\n")
            .unwrap();

        let mut seen = Vec::new();
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        // Match on the expanded value, not "disp=[" — the PTY echoes the
        // input line (which contains the unexpanded format string) first.
        while !String::from_utf8_lossy(&seen).contains("disp=[:7]") {
            let chunk = tokio::time::timeout_at(deadline, rx.recv())
                .await
                .expect("timed out waiting for output");
            match chunk {
                Ok(b) => seen.extend_from_slice(&b),
                Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => break,
            }
        }
        assert!(String::from_utf8_lossy(&seen).contains("disp=[:7]"));
    }
}
