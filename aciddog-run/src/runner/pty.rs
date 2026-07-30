use std::io::{Read, Write};

use anyhow::{Context, Result};
use portable_pty::{Child, CommandBuilder, MasterPty, PtySize, native_pty_system};

pub struct PtySession {
    pub master: Box<dyn MasterPty + Send>,
    pub child: Box<dyn Child + Send + Sync>,
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
}

pub fn size(rows: u16, cols: u16) -> PtySize {
    PtySize {
        rows,
        cols,
        pixel_width: 0,
        pixel_height: 0,
    }
}

/// Spawn `bin args...` on a fresh PTY of the given size. The slave end is
/// dropped after spawn so the master reader sees EOF when the child exits.
///
/// `CommandBuilder` seeds the child from this process's environment, so the
/// identity of whoever spawned *us* would otherwise reach the harness and every
/// `aciddog-task` command it runs. Scrub first, then apply `envs` — the
/// harness's identity is exactly what this session owns and nothing else
/// (`env_keys`, t-4593a4d222d6).
pub fn spawn(
    bin: &str,
    args: &[String],
    pty_size: PtySize,
    envs: &[(String, String)],
) -> Result<PtySession> {
    let pty_system = native_pty_system();
    let pair = pty_system.openpty(pty_size).context("failed to open pty")?;

    let mut cmd = CommandBuilder::new(bin);
    cmd.args(args);
    if let Ok(cwd) = std::env::current_dir() {
        cmd.cwd(cwd);
    }
    for key in super::env_keys::IDENTITY_KEYS {
        cmd.env_remove(key);
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }

    let child = pair
        .slave
        .spawn_command(cmd)
        .with_context(|| format!("failed to spawn {bin}"))?;
    drop(pair.slave);

    let reader = pair
        .master
        .try_clone_reader()
        .context("failed to clone pty reader")?;
    let writer = pair
        .master
        .take_writer()
        .context("failed to take pty writer")?;

    Ok(PtySession {
        master: pair.master,
        child,
        reader,
        writer,
    })
}
