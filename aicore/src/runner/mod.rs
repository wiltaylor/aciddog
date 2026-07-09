pub mod client;
pub mod integrate;
pub mod pty;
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

    dirs.ensure_runtime().context("failed to create runtime dir")?;

    // Raw mode before spawn so the child never sees a cooked terminal.
    let guard = term::RawGuard::new();
    let (rows, cols) = term::size();

    let envs = vec![("AICORE".to_string(), "1".to_string())];
    let session = pty::spawn(&bin, args, pty::size(rows, cols), &envs)?;

    let master = Arc::new(Mutex::new(session.master));
    let pty_writer = Arc::new(Mutex::new(session.writer));
    let mut child = session.child;
    let child_pid = child.process_id();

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

    // pty -> stdout. Real output first (latency), then the emulator feed
    // (added with the screen model).
    let pump = {
        let mut reader = session.reader;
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

    let status = rt.block_on(async move {
        let mut winch = signal(SignalKind::window_change())?;
        let mut sigterm = signal(SignalKind::terminate())?;
        let mut sighup = signal(SignalKind::hangup())?;
        tokio::pin!(exit_rx);
        loop {
            tokio::select! {
                _ = winch.recv() => {
                    let (rows, cols) = term::size();
                    if let Ok(m) = master.lock() {
                        let _ = m.resize(pty::size(rows, cols));
                    }
                }
                _ = sigterm.recv() => forward_sigterm(child_pid),
                _ = sighup.recv() => forward_sigterm(child_pid),
                status = &mut exit_rx => {
                    return anyhow::Ok(status.context("child wait thread died")??);
                }
            }
        }
    })?;

    // Drain remaining output before giving the terminal back.
    let _ = pump.join();
    drop(guard);

    Ok(status.exit_code() as i32)
}

fn forward_sigterm(pid: Option<u32>) {
    if let Some(pid) = pid {
        unsafe {
            libc::kill(pid as libc::pid_t, libc::SIGTERM);
        }
    }
}
