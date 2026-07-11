pub mod rpc;
pub mod socket;
pub mod spawn;
pub mod store;

use std::collections::HashSet;
use std::os::unix::io::AsRawFd;
use std::sync::{Arc, Mutex as StdMutex};

use anyhow::{Context, Result};
use tokio::sync::broadcast;

use crate::config::Config;
use crate::dirs::{Dirs, ensure_private_dir};
use store::{Event, Store, StoreError, Teardown};

/// Everything a handler needs, cheaply cloneable. The store mutex is a std
/// mutex and is never held across an await.
#[derive(Clone)]
pub struct Shared {
    pub store: Arc<StdMutex<Store>>,
    pub events: broadcast::Sender<Event>,
    pub dirs: Arc<Dirs>,
    pub config: Arc<Config>,
    /// Agent ids with a live state monitor (dedup on re-register).
    pub monitors: Arc<StdMutex<HashSet<String>>>,
}

impl Shared {
    pub fn read<T>(&self, f: impl FnOnce(&Store) -> T) -> T {
        let store = self.store.lock().unwrap();
        f(&store)
    }

    /// Run a mutation: on success persist, broadcast its events, and schedule
    /// any queued ephemeral teardowns; on failure discard pending events.
    /// Must be called from within the tokio runtime (teardowns are spawned).
    pub fn mutate<T>(
        &self,
        f: impl FnOnce(&mut Store) -> std::result::Result<T, StoreError>,
    ) -> std::result::Result<T, StoreError> {
        let (value, events, teardowns) = {
            let mut store = self.store.lock().unwrap();
            match f(&mut store) {
                Ok(v) => {
                    let teardowns = store.take_teardowns();
                    let events = store.commit()?;
                    (v, events, teardowns)
                }
                Err(e) => {
                    store.rollback_pending();
                    return Err(e);
                }
            }
        };
        for event in events {
            let _ = self.events.send(event);
        }
        for td in teardowns {
            let shared = self.clone();
            tokio::spawn(spawn_teardown(shared, td));
        }
        Ok(value)
    }
}

async fn spawn_teardown(shared: Shared, td: Teardown) {
    spawn::teardown(shared, td).await;
}

/// Held for the daemon's lifetime; a second daemon fails fast.
struct DaemonLock {
    _file: std::fs::File,
}

fn acquire_lock(dirs: &Dirs) -> Result<DaemonLock> {
    ensure_private_dir(&dirs.data)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dirs.lock_file())
        .with_context(|| format!("failed to open {}", dirs.lock_file().display()))?;
    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        anyhow::bail!(
            "another aciddog-task daemon is already running (lock: {})",
            dirs.lock_file().display()
        );
    }
    Ok(DaemonLock { _file: file })
}

fn init_logging(dirs: &Dirs) -> Result<()> {
    use tracing_subscriber::EnvFilter;
    ensure_private_dir(&dirs.state)?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dirs.log_file())?;
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .with_ansi(false)
        .with_writer(Arc::new(file))
        .init();
    Ok(())
}

/// Run the daemon in the foreground until SIGTERM/SIGINT.
pub fn run(config: Config, dirs: Dirs) -> Result<i32> {
    let _lock = acquire_lock(&dirs)?;
    init_logging(&dirs)?;

    let store = Store::load_or_init(&dirs.state_file())?;
    let (events_tx, _) = broadcast::channel(256);
    let shared = Shared {
        store: Arc::new(StdMutex::new(store)),
        events: events_tx,
        dirs: Arc::new(dirs),
        config: Arc::new(config),
        monitors: Arc::new(StdMutex::new(HashSet::new())),
    };

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let socket_path = shared.dirs.socket_path();
    rt.block_on(async {
        shared.dirs.ensure_runtime()?;
        if let Some(parent) = socket_path.parent() {
            ensure_private_dir(parent)?;
        }
        // The flock proves no live daemon owns this; any socket file is stale.
        if socket_path.exists() {
            std::fs::remove_file(&socket_path)?;
        }
        let listener = tokio::net::UnixListener::bind(&socket_path)
            .with_context(|| format!("failed to bind {}", socket_path.display()))?;

        spawn::recover(&shared).await;
        tokio::spawn(socket::serve(listener, shared.clone()));

        let msg = format!(
            "aciddog-task daemon listening on {} (log: {})",
            socket_path.display(),
            shared.dirs.log_file().display()
        );
        println!("{msg}");
        tracing::info!("{msg}");

        let mut sigterm =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
        let mut sigint = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?;
        tokio::select! {
            _ = sigterm.recv() => tracing::info!("SIGTERM — shutting down"),
            _ = sigint.recv() => tracing::info!("SIGINT — shutting down"),
        }
        anyhow::Ok(())
    })?;

    // Ephemeral agents keep running (own process groups); a restarted daemon
    // re-adopts them in the recovery sweep.
    let _ = std::fs::remove_file(&socket_path);
    Ok(0)
}
