pub mod client;
pub mod emu;
pub mod integrate;
pub mod keys;
pub mod pty;
pub mod registry;
pub mod rpc;
pub mod script;
pub mod session;
pub mod socket;
pub mod state;
pub mod term;

use std::io::{Read, Write};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use tokio::signal::unix::{SignalKind, signal};

use crate::config::Config;
use crate::dirs::Dirs;

pub const HARNESSES: &[&str] = &["claude", "codex", "copilot", "opencode", "pi", "omp"];

pub fn run_session(harness: &str, args: &[String], config: &Config, dirs: &Dirs) -> Result<i32> {
    let overrides = config.runner.harness.get(harness);
    let bin = match overrides.and_then(|h| h.bin.clone()) {
        Some(bin) => bin,
        None if HARNESSES.contains(&harness) => harness.to_string(),
        None => anyhow::bail!(
            "unknown harness '{harness}' (expected one of {}, or a `harness \"{harness}\"` \
             config block with a `bin` override)",
            HARNESSES.join(", ")
        ),
    };

    dirs.ensure_runtime()
        .context("failed to create runtime dir")?;
    init_logging(dirs);
    let pid = std::process::id();
    let socket_path = registry::socket_path(dirs, pid);
    let _ = std::fs::remove_file(&socket_path);

    // Per-harness handler script (launch injection, hook mapping, rules,
    // optional automation).
    let adapter: Arc<dyn state::adapter::HarnessAdapter> =
        Arc::from(script::loader::adapter_for(harness, dirs)?);
    let hooks_wanted = overrides.and_then(|h| h.hooks).unwrap_or(true);
    let launch_ctx = state::adapter::LaunchCtx {
        socket_path: &socket_path,
        cache_dir: &dirs.ext_cache(),
        home: &dirs.home,
        user_args: args,
    };
    let plan = if hooks_wanted {
        adapter.prepare_launch(&launch_ctx)?
    } else {
        use state::adapter::HarnessAdapter as _;
        state::adapter::HeuristicsOnly.prepare_launch(&launch_ctx)?
    };

    // Raw mode before spawn so the child never sees a cooked terminal.
    let guard = term::RawGuard::new();
    let (rows, cols) = term::size();

    let mut envs = vec![
        ("ACIDDOG_RUN".to_string(), "1".to_string()),
        (
            "ACIDDOG_RUN_SOCKET".to_string(),
            socket_path.display().to_string(),
        ),
        ("ACIDDOG_RUN_SESSION".to_string(), pid.to_string()),
    ];
    envs.extend(plan.extra_env.iter().cloned());
    let pty_session = pty::spawn(&bin, &plan.args, pty::size(rows, cols), &envs)?;

    let master = Arc::new(Mutex::new(pty_session.master));
    let pty_writer: Arc<Mutex<Box<dyn Write + Send>>> = Arc::new(Mutex::new(pty_session.writer));
    let emu = Arc::new(Mutex::new(emu::Emulator::new(
        rows,
        cols,
        config.runner.scrollback,
    )));
    let mut child = pty_session.child;
    let child_pid = child.process_id();

    // Channels shared with the socket/state side.
    let (state_tx, state_rx) = tokio::sync::watch::channel(state::StateSnapshot::initial());
    let (events_tx, _) = tokio::sync::broadcast::channel(256);
    let (signals_tx, signals_rx) = tokio::sync::mpsc::channel(256);
    let (exited_tx, exited_rx) = tokio::sync::watch::channel(None::<i32>);
    let (activity_tx, activity_rx) = tokio::sync::watch::channel(std::time::Instant::now());

    let started_at = chrono::Utc::now().to_rfc3339();
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    let meta = Arc::new(session::SessionMeta {
        harness: harness.to_string(),
        bin: bin.clone(),
        pid,
        child_pid,
        cwd: cwd.clone(),
        started_at: started_at.clone(),
        socket: socket_path.display().to_string(),
        aciddog_run_version: env!("CARGO_PKG_VERSION").to_string(),
        interactive: guard.interactive(),
        capabilities: plan.capabilities,
    });

    let shared = session::SessionShared {
        emu: Arc::clone(&emu),
        pty_writer: Arc::clone(&pty_writer),
        meta: Arc::clone(&meta),
        state_rx: state_rx.clone(),
        events_tx: events_tx.clone(),
        signals_tx: signals_tx.clone(),
        exited_rx: exited_rx.clone(),
        adapter: Arc::clone(&adapter),
    };

    // Hand the handler script live session IO and start its automation
    // thread (if the script defines `automate()`).
    adapter.bind_session(script::host::SessionIoHost {
        emu: Arc::clone(&emu),
        pty_writer: Arc::clone(&pty_writer),
        signals_tx: signals_tx.clone(),
        state_rx: state_rx.clone(),
        exited_rx: exited_rx.clone(),
    });
    let automation = adapter.spawn_automation();

    registry::write(
        dirs,
        &registry::SessionEntry {
            pid,
            harness: harness.to_string(),
            cwd,
            socket: socket_path.display().to_string(),
            started_at,
            aciddog_run_version: env!("CARGO_PKG_VERSION").to_string(),
        },
    )?;

    // stdin -> pty. Detached: blocked on read(2) until process exit.
    {
        let pty_writer = Arc::clone(&pty_writer);
        std::thread::spawn(move || {
            let mut stdin = std::io::stdin().lock();
            let mut buf = [0u8; 4096];
            loop {
                match stdin.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut w = pty_writer.lock().unwrap();
                        if w.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        let _ = w.flush();
                    }
                }
            }
        });
    }

    // pty -> stdout, then feed the emulator. Real output first for latency.
    let pump = {
        let mut reader = pty_session.reader;
        let emu = Arc::clone(&emu);
        std::thread::spawn(move || {
            let mut stdout = std::io::stdout().lock();
            let mut buf = [0u8; 16384];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if stdout.write_all(&buf[..n]).is_err() {
                            break;
                        }
                        let _ = stdout.flush();
                        emu.lock().unwrap().feed(&buf[..n]);
                        let _ = activity_tx.send(std::time::Instant::now());
                    }
                }
            }
        })
    };

    // child wait on its own thread; result crosses into the async loop.
    let (exit_tx, exit_rx) = tokio::sync::oneshot::channel();
    std::thread::spawn(move || {
        let status = child.wait();
        let _ = exit_tx.send(status);
    });

    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .context("failed to build tokio runtime")?;

    let status = rt.block_on(async {
        let listener = tokio::net::UnixListener::bind(&socket_path)
            .with_context(|| format!("failed to bind {}", socket_path.display()))?;
        tokio::spawn(socket::serve(listener, shared.clone()));
        let engine_params = state::EngineParams {
            rules: adapter.ruleset(overrides),
            trust_blocked_from_hooks: plan.trust_blocked_from_hooks,
        };
        tokio::spawn(state::engine_loop(
            engine_params,
            Arc::clone(&emu),
            signals_rx,
            activity_rx,
            state_tx.clone(),
            events_tx.clone(),
        ));

        let mut winch = signal(SignalKind::window_change())?;
        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sighup = signal(SignalKind::hangup())?;
        tokio::pin!(exit_rx);
        let status = loop {
            tokio::select! {
                _ = winch.recv() => {
                    let (rows, cols) = term::size();
                    if let Ok(m) = master.lock() {
                        let _ = m.resize(pty::size(rows, cols));
                    }
                    emu.lock().unwrap().resize(rows, cols);
                }
                _ = sigterm.recv() => forward_sigterm(child_pid),
                _ = sighup.recv() => forward_sigterm(child_pid),
                status = &mut exit_rx => {
                    break status.context("child wait thread died")??;
                }
            }
        };

        // Tell subscribers before tearing the runtime down.
        let code = status.exit_code() as i32;
        if code != 0 {
            state::publish(
                &state_tx,
                &events_tx,
                state::AgentState::Error,
                "exit",
                Some(serde_json::json!({"exit_code": code})),
            );
        }
        let _ = exited_tx.send(Some(code));
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        anyhow::Ok(status)
    })?;

    // Drain remaining output before giving the terminal back.
    let _ = pump.join();
    if let Some(handle) = automation {
        // The automation script observes the exit through its wait loops and
        // unwinds; give it a moment, but the process is exiting anyway.
        let grace = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !handle.is_finished() && std::time::Instant::now() < grace {
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        if handle.is_finished() {
            let _ = handle.join();
        }
    }
    registry::cleanup(dirs, pid);
    drop(guard);

    Ok(status.exit_code() as i32)
}

/// Log to a file — stdout/stderr belong to the child's screen.
fn init_logging(dirs: &Dirs) {
    let _ = std::fs::create_dir_all(&dirs.state);
    let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dirs.log_file())
    else {
        return;
    };
    let filter = tracing_subscriber::EnvFilter::try_from_env("ACIDDOG_RUN_LOG")
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(file)
        .with_ansi(false)
        .try_init();
}

fn forward_sigterm(pid: Option<u32>) {
    if let Some(pid) = pid {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
}
